//! VAAPI's encoder requires a hardware frames pool. Other candidates accept software NV12.

use std::ptr;

use ffmpeg_next::{self as ffmpeg, codec, ffi, format, frame};

use crate::{MediaError, Result};

pub(super) fn configure(name: &str, encoder: &mut codec::encoder::video::Video) -> Result<()> {
    if name != "h264_vaapi" {
        return Ok(());
    }
    if !crate::ffmpeg::hw::vaapi_available() {
        return Err(MediaError::Ffmpeg(
            "VAAPI is unavailable (libva-drm.so.2 not found)".into(),
        ));
    }
    let mut device = ptr::null_mut();
    // SAFETY: libavutil initializes device through the output pointer. Once the
    // pool has been allocated it holds its own reference to the device.
    unsafe {
        let result = ffi::av_hwdevice_ctx_create(
            &mut device,
            ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI,
            ptr::null(),
            ptr::null_mut(),
            0,
        );
        status(result)?;
        let mut pool = ffi::av_hwframe_ctx_alloc(device);
        ffi::av_buffer_unref(&mut device);
        if pool.is_null() {
            return Err(MediaError::Ffmpeg("Could not allocate VAAPI frames".into()));
        }
        let ctx = (*pool).data.cast::<ffi::AVHWFramesContext>();
        (*ctx).format = ffi::AVPixelFormat::AV_PIX_FMT_VAAPI;
        (*ctx).sw_format = ffi::AVPixelFormat::AV_PIX_FMT_NV12;
        (*ctx).width = encoder.width() as i32;
        (*ctx).height = encoder.height() as i32;
        (*ctx).initial_pool_size = 16;
        let result = ffi::av_hwframe_ctx_init(pool);
        if result < 0 {
            ffi::av_buffer_unref(&mut pool);
            return status(result);
        }
        (*encoder.as_mut_ptr()).hw_frames_ctx = pool;
    }
    encoder.set_format(format::Pixel::VAAPI);
    Ok(())
}

pub(super) fn upload(
    encoder: &codec::encoder::video::Encoder,
    frame: &frame::Video,
) -> Result<Option<frame::Video>> {
    if encoder.format() != format::Pixel::VAAPI {
        return Ok(None);
    }
    let mut surface = frame::Video::empty();
    // SAFETY: the opened VAAPI encoder retains the pool and both AVFrames live for the
    // call. The new surface holds its own reference to the frame pool.
    unsafe {
        status(ffi::av_hwframe_get_buffer(
            (*encoder.as_ptr()).hw_frames_ctx,
            surface.as_mut_ptr(),
            0,
        ))?;
        status(ffi::av_hwframe_transfer_data(
            surface.as_mut_ptr(),
            frame.as_ptr(),
            0,
        ))?;
        status(ffi::av_frame_copy_props(
            surface.as_mut_ptr(),
            frame.as_ptr(),
        ))?;
    }
    surface.set_kind(frame.kind());
    Ok(Some(surface))
}

fn status(result: i32) -> Result<()> {
    if result < 0 {
        Err(super::ff(ffmpeg::Error::from(result)))
    } else {
        Ok(())
    }
}
