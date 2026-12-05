//! Hand decoded video planes to the renderer without copying their pixels.

use std::slice;
use std::sync::Arc;

use bytes::Bytes;
use ffmpeg_next::{ffi, frame};
use kinora_core::Plane;

use crate::error::{MediaError, Result};

struct DecodedPlane {
    frame: Arc<frame::Video>,
    index: usize,
    len: usize,
}

impl AsRef<[u8]> for DecodedPlane {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: take() checked this range against the frame's backing buffer. The frame
        // is immutable and its AVBufferRefs keep the pixels alive (and prevent FFmpeg from
        // reusing the buffers for a write) until the last retained plane is dropped.
        unsafe { slice::from_raw_parts((*self.frame.as_ptr()).data[self.index], self.len) }
    }
}

pub(super) fn take(decoded: &mut frame::Video) -> Result<Vec<Plane>> {
    let frame = Arc::new(std::mem::replace(decoded, frame::Video::empty()));
    (0..frame.planes())
        .map(|index| {
            let (stride, row_bytes, rows) = plane_layout(&frame, index)
                .ok_or_else(|| MediaError::Decode("invalid decoded video plane".into()))?;
            let len = row_bytes * rows;
            let data = if stride == row_bytes {
                Bytes::from_owner(DecodedPlane {
                    frame: Arc::clone(&frame),
                    index,
                    len,
                })
            } else {
                // Decoder/transfer padding need not be initialized. Pack only visible
                // bytes when the source is strided.
                let mut packed = Vec::with_capacity(len);
                for row in 0..rows {
                    // SAFETY: plane_layout verified the byte range through the final
                    // visible row. We read each initialized row and skip all padding.
                    let data = unsafe {
                        let start = (*frame.as_ptr()).data[index].add(row * stride);
                        slice::from_raw_parts(start, row_bytes)
                    };
                    packed.extend_from_slice(data);
                }
                Bytes::from(packed)
            };
            Ok(Plane {
                data,
                stride: row_bytes as u32,
            })
        })
        .collect()
}

fn plane_layout(frame: &frame::Video, index: usize) -> Option<(usize, usize, usize)> {
    let rows = frame.plane_height(index) as usize;
    // SAFETY: raw points to a live AVFrame; index is a plane in this video frame.
    let (stride, data, buffer) = unsafe {
        let raw = frame.as_ptr();
        (
            usize::try_from((*raw).linesize[index]).ok()?,
            (*raw).data[index],
            ffi::av_frame_get_plane_buffer(raw, index as i32),
        )
    };
    if data.is_null() || buffer.is_null() {
        return None;
    }
    // SAFETY: av_frame_get_plane_buffer returned a reference owned by this live frame.
    let (start, size) = unsafe { ((*buffer).data, (*buffer).size) };
    let offset = (data as usize).checked_sub(start as usize)?;
    let available = size.checked_sub(offset)?;
    // SAFETY: the pixel format, width and plane index are copied from this decoded frame.
    let visible = usize::try_from(unsafe {
        ffi::av_image_get_linesize(frame.format().into(), frame.width() as i32, index as i32)
    })
    .ok()?;
    let visible_len = stride
        .checked_mul(rows.checked_sub(1)?)?
        .checked_add(visible)?;
    (visible > 0
        && visible <= stride
        && visible_len <= available
        && visible_len <= isize::MAX as usize)
        .then_some((stride, visible, rows))
}
