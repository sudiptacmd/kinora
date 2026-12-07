//! Fast YUV -> RGBA conversion and scaling with swscale (NEON/SSE paths), straight into a caller-provided buffer.
//!
//! Used by the Android renderer: the destination is the locked `ANativeWindow` buffer, so a frame is converted and
//! scaled in one pass with no intermediate image.

use std::ptr;

use ffmpeg_next::ffi;
use kinora_core::{ColorRange, ColorSpace, PixelFormat, VideoFrame};

/// Reusable converter; keeps its swscale context while the source/destination geometry stays the same.
#[derive(Debug, Default)]
pub struct RgbaConverter {
    ctx: Option<Ctx>,
}

#[derive(Debug)]
struct Ctx {
    sws: *mut ffi::SwsContext,
    key: (PixelFormat, ColorSpace, ColorRange, u32, u32, u32, u32),
}

// SAFETY: an SwsContext has no thread affinity and is exclusively owned by this converter.
unsafe impl Send for RgbaConverter {}

impl Drop for Ctx {
    fn drop(&mut self) {
        // SAFETY: `sws` came from `sws_getContext` and is freed exactly once.
        unsafe { ffi::sws_freeContext(self.sws) };
    }
}

fn src_format(format: PixelFormat) -> ffi::AVPixelFormat {
    match format {
        PixelFormat::Nv12 => ffi::AVPixelFormat::AV_PIX_FMT_NV12,
        PixelFormat::I420 => ffi::AVPixelFormat::AV_PIX_FMT_YUV420P,
        PixelFormat::P010 => ffi::AVPixelFormat::AV_PIX_FMT_P010LE,
        PixelFormat::I010 => ffi::AVPixelFormat::AV_PIX_FMT_YUV420P10LE,
        PixelFormat::Rgba8 => ffi::AVPixelFormat::AV_PIX_FMT_RGBA,
    }
}

impl RgbaConverter {
    /// Convert `frame` to RGBA scaled to `dst_w` x `dst_h`, writing rows of `dst_stride` bytes into `dst`.
    /// Returns false if the frame is malformed or the buffer too small.
    pub fn convert(
        &mut self,
        frame: &VideoFrame,
        dst: &mut [u8],
        dst_stride: usize,
        dst_w: u32,
        dst_h: u32,
    ) -> bool {
        let planes = frame.cpu_planes();
        let needed = match frame.format {
            PixelFormat::I420 | PixelFormat::I010 => 3,
            PixelFormat::Nv12 | PixelFormat::P010 => 2,
            PixelFormat::Rgba8 => 1,
        };
        if planes.len() < needed
            || frame.width == 0
            || frame.height == 0
            || dst_w == 0
            || dst_h == 0
            || dst_stride < dst_w as usize * 4
            || dst.len() < dst_stride * (dst_h as usize - 1) + dst_w as usize * 4
        {
            return false;
        }
        // Make sure every plane is big enough for what swscale will read.
        let rows = |plane: usize| -> usize {
            match (frame.format, plane) {
                (_, 0) => frame.height as usize,
                _ => (frame.height as usize).div_ceil(2),
            }
        };
        if (0..needed).any(|i| planes[i].data.len() < planes[i].stride as usize * rows(i)) {
            return false;
        }
        let key = (
            frame.format,
            frame.color_space,
            frame.color_range,
            frame.width,
            frame.height,
            dst_w,
            dst_h,
        );
        if self.ctx.as_ref().is_none_or(|c| c.key != key) {
            self.ctx = None;
            // swscale flag values (stable across releases): SWS_FAST_BILINEAR = 1, SWS_POINT = 0x10.
            let flags = if (dst_w, dst_h) == (frame.width, frame.height) {
                0x10
            } else {
                1
            };
            // SAFETY: plain swscale setup with valid dimensions/formats; null filters and params are allowed.
            let sws = unsafe {
                ffi::sws_getContext(
                    frame.width as i32,
                    frame.height as i32,
                    src_format(frame.format),
                    dst_w as i32,
                    dst_h as i32,
                    ffi::AVPixelFormat::AV_PIX_FMT_RGBA,
                    flags,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null(),
                )
            };
            if sws.is_null() {
                return false;
            }
            if frame.format != PixelFormat::Rgba8 {
                let colorspace = match frame.color_space {
                    ColorSpace::Bt709 => ffi::SWS_CS_ITU709,
                    ColorSpace::Bt601 => ffi::SWS_CS_ITU601,
                    ColorSpace::Bt2020 => ffi::SWS_CS_BT2020,
                };
                let src_range = i32::from(frame.color_range == ColorRange::Full);
                // SAFETY: `sws` is valid; the coefficient tables are static data owned by swscale.
                unsafe {
                    let table = ffi::sws_getCoefficients(colorspace);
                    ffi::sws_setColorspaceDetails(
                        sws,
                        table,
                        src_range,
                        ffi::sws_getCoefficients(ffi::SWS_CS_DEFAULT),
                        1,
                        0,
                        1 << 16,
                        1 << 16,
                    );
                }
            }
            self.ctx = Some(Ctx { sws, key });
        }
        let Some(ctx) = &self.ctx else {
            return false;
        };
        let mut src_ptrs = [ptr::null::<u8>(); 4];
        let mut src_strides = [0i32; 4];
        for (i, plane) in planes.iter().take(needed).enumerate() {
            src_ptrs[i] = plane.data.as_ptr();
            src_strides[i] = plane.stride as i32;
        }
        let dst_ptrs = [
            dst.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ];
        let dst_strides = [dst_stride as i32, 0, 0, 0];
        // SAFETY: the source planes were length-checked above against the frame geometry the context was built
        // for, and the destination holds `dst_h` rows of `dst_stride` bytes (checked above).
        let written = unsafe {
            ffi::sws_scale(
                ctx.sws,
                src_ptrs.as_ptr(),
                src_strides.as_ptr(),
                0,
                frame.height as i32,
                dst_ptrs.as_ptr(),
                dst_strides.as_ptr(),
            )
        };
        written > 0
    }
}
