//! Read-only VAAPI surface export. FFmpeg owns the DMA-BUF fds.

use std::fmt;
use std::os::fd::BorrowedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use ffmpeg_next::{ffi, format, frame};
use kinora_core::{DmaBufFrame, DmaBufPlane, PixelFormat, Plane};

use super::planes;

const DRM_FORMAT_MOD_INVALID: u64 = (1 << 56) - 1;

struct Surface {
    decoded: frame::Video,
    exported: frame::Video,
    format: format::Pixel,
    readback: OnceLock<Vec<Plane>>,
    enabled: Arc<AtomicBool>,
}

impl fmt::Debug for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DmaBufSurface")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl DmaBufFrame for Surface {
    fn drm_planes(&self) -> Option<[DmaBufPlane<'_>; 2]> {
        drm_planes(&self.exported, self.format)
    }

    fn cpu_planes(&self) -> &[Plane] {
        self.readback.get_or_init(|| {
            let mut dest = frame::Video::empty();
            dest.set_format(self.format);
            // SAFETY: dest is a fresh frame with the requested software format. decoded
            // owns the VAAPI surface and its hardware context.
            let rc = unsafe {
                ffi::av_hwframe_transfer_data(dest.as_mut_ptr(), self.decoded.as_ptr(), 0)
            };
            let result = if rc < 0 {
                Err(super::ff(ffmpeg_next::Error::from(rc)))
            } else {
                planes::take(&mut dest)
            };
            result.unwrap_or_else(|error| {
                tracing::warn!(%error, "could not transfer VAAPI surface to CPU");
                Vec::new()
            })
        })
    }

    fn disable_import(&self) {
        self.enabled.store(false, Ordering::Relaxed);
    }
}

pub(super) fn export(
    decoded: &mut frame::Video,
    enabled: Arc<AtomicBool>,
) -> Option<(PixelFormat, Arc<dyn DmaBufFrame>)> {
    if decoded.format() != format::Pixel::VAAPI {
        return None;
    }
    // SAFETY: decoded is a VAAPI frame from the decoder. Its hardware frame context and
    // software format remain valid for the lifetime of the frame.
    let format = unsafe {
        let raw = &*decoded.as_ptr();
        if raw.crop_left != 0 || raw.crop_top != 0 || raw.hw_frames_ctx.is_null() {
            return None;
        }
        let ctx = (*raw.hw_frames_ctx).data.cast::<ffi::AVHWFramesContext>();
        format::Pixel::from((*ctx).sw_format)
    };
    let layout = match format {
        format::Pixel::NV12 => PixelFormat::Nv12,
        format::Pixel::P010LE => PixelFormat::P010,
        _ => return None,
    };

    let mut exported = frame::Video::empty();
    exported.set_format(format::Pixel::DRM_PRIME);
    // SAFETY: exported is an empty AVFrame. decoded holds the valid VAAPI surface.
    // The VAAPI separate-layer export synchronizes READ mappings before publishing them.
    let rc = unsafe {
        ffi::av_hwframe_map(
            exported.as_mut_ptr(),
            decoded.as_ptr(),
            ffi::AV_HWFRAME_MAP_READ as i32 | ffi::AV_HWFRAME_MAP_DIRECT as i32,
        )
    };
    if rc < 0 || drm_planes(&exported, format).is_none() {
        enabled.store(false, Ordering::Relaxed);
        tracing::debug!(rc, "VAAPI surface export unavailable; using CPU transfer");
        return None;
    }

    let decoded = std::mem::replace(decoded, frame::Video::empty());
    Some((
        layout,
        Arc::new(Surface {
            decoded,
            exported,
            format,
            readback: OnceLock::new(),
            enabled,
        }),
    ))
}

fn drm_planes(exported: &frame::Video, format: format::Pixel) -> Option<[DmaBufPlane<'_>; 2]> {
    // SAFETY: this function accepts only the successful result of a DRM_PRIME map.
    let desc = unsafe {
        (*exported.as_ptr()).data[0]
            .cast::<ffi::AVDRMFrameDescriptor>()
            .as_ref()?
    };
    if desc.nb_layers != 2 {
        return None;
    }
    let objects = desc.objects.get(..usize::try_from(desc.nb_objects).ok()?)?;
    let [y, uv] = match format {
        format::Pixel::NV12 => [*b"R8  ", *b"GR88"],
        format::Pixel::P010LE => [*b"R16 ", *b"GR32"],
        _ => return None,
    };
    let plane = |layer: &ffi::AVDRMLayerDescriptor, fourcc| {
        if layer.nb_planes != 1 || layer.format != u32::from_le_bytes(fourcc) {
            return None;
        }
        let plane = &layer.planes[0];
        let object = objects.get(usize::try_from(plane.object_index).ok()?)?;
        // Reject the legacy image-buffer export: it lacks a modifier and may be tiled.
        if object.fd < 0 || object.format_modifier == DRM_FORMAT_MOD_INVALID {
            return None;
        }
        // SAFETY: exported owns the fd and outlives every returned DmaBufPlane.
        let fd = unsafe { BorrowedFd::borrow_raw(object.fd) };
        Some(DmaBufPlane {
            fd,
            offset: u32::try_from(plane.offset).ok()?,
            stride: u32::try_from(plane.pitch).ok()?,
            modifier: object.format_modifier,
            fourcc: layer.format,
        })
    };
    Some([plane(&desc.layers[0], y)?, plane(&desc.layers[1], uv)?])
}
