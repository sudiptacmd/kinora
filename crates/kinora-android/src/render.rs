//! Draws decoded frames onto an Android `Surface` through `ANativeWindow`.
//!
//! The window buffer is set to the video's own size (capped) and swscale converts and scales straight into the
//! locked buffer, so a frame costs one NEON pass and no intermediate image. The system compositor then scales
//! the buffer to the view in hardware.

use kinora_core::VideoFrame;
use kinora_media::ffmpeg::rgba::RgbaConverter;
use ndk::hardware_buffer_format::HardwareBufferFormat;
use ndk::native_window::NativeWindow;

/// Frames wider than this are scaled down while converting (the compositor scales them back up).
const MAX_WIDTH: u32 = 1920;

/// Which frame is on screen, so an unchanged one is not drawn twice.
#[derive(Debug, Default)]
pub struct Presented {
    serial: u64,
    size: (i32, i32),
    converter: RgbaConverter,
}

/// Draw `frame` (identified by `serial`) onto `window` if it is not already there.
pub fn present(window: &NativeWindow, serial: u64, frame: &VideoFrame, presented: &mut Presented) {
    if presented.serial == serial && presented.size != (0, 0) {
        return;
    }
    let width = frame.width.min(MAX_WIDTH);
    let height = if width < frame.width {
        (u64::from(frame.height) * u64::from(width) / u64::from(frame.width)).max(1) as u32
    } else {
        frame.height
    };
    let (w, h) = (width as i32, height as i32);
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
    let stride = guard.stride() * 4;
    let rows = guard.height();
    if guard.width() < width as usize || rows < height as usize {
        return;
    }
    let bits = guard.bits().cast::<u8>();
    // SAFETY: `bits` points at the locked buffer of `stride * rows` bytes, which stays valid and exclusively ours
    // until `guard` drops (that unlocks and posts it).
    let buffer = unsafe { std::slice::from_raw_parts_mut(bits, stride * rows) };
    if presented
        .converter
        .convert(frame, buffer, stride, width, height)
    {
        presented.serial = serial;
    }
}
