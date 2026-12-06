//! Draws decoded frames onto an Android `Surface` through `ANativeWindow`.
//!
//! The window's buffer is set to the video's own size and the system compositor scales it to the view, so the
//! app does no scaling work. Frames above `MAX_WIDTH` are decimated first to bound CPU and memory.

use kinora_core::VideoFrame;
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;

/// Software-decoded frames are shown at most this wide (the compositor scales them up).
const MAX_WIDTH: u32 = 1280;

/// Which frame is on screen, so an unchanged one is not drawn twice.
#[derive(Debug, Default)]
pub struct Presented {
    serial: u64,
    size: (i32, i32),
}

/// Draw `frame` (identified by `serial`) onto `window` if it is not already there.
pub fn present(window: &NativeWindow, serial: u64, frame: &VideoFrame, presented: &mut Presented) {
    if presented.serial == serial && presented.size != (0, 0) {
        return;
    }
    let image = kinora_media::frame_to_rgba_width(frame, MAX_WIDTH);
    let (w, h) = (image.width as i32, image.height as i32);
    if w == 0 || h == 0 {
        return;
    }
    if presented.size != (w, h) {
        if window
            .set_buffers_geometry(w, h, Some(HardwareBufferFormat::R8G8B8A8_UNORM))
            .is_err()
        {
            return;
        }
        presented.size = (w, h);
    }
    let Ok(mut guard) = window.lock(None) else {
        return;
    };
    let (gw, stride) = (guard.width(), guard.stride());
    let Some(lines) = guard.lines() else {
        return;
    };
    let row_bytes = w as usize * 4;
    let _ = (gw, stride);
    for (dst, src) in lines.zip(image.data.chunks_exact(row_bytes)) {
        let n = dst.len().min(src.len());
        // SAFETY: `MaybeUninit<u8>` has the same layout as `u8`; both slices are at least `n` long and distinct.
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr().cast::<u8>(), n);
        }
    }
    presented.serial = serial;
}
