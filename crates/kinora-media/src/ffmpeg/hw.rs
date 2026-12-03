//! Hardware decode helpers (D3D11VA on Windows, VideoToolbox on macOS, VAAPI on Linux).
//!
//! ffmpeg-next has no safe API for hwaccel, so this uses `ffmpeg_sys_next` (re-exported as
//! `ffmpeg_next::ffi`). Decoded surfaces are downloaded to system memory (NV12/P010) with
//! `av_hwframe_transfer_data`; true zero-copy import into wgpu is a later milestone.

use std::ffi::c_void;
use std::ptr;

use ffmpeg_next::{self as ffmpeg, codec, ffi, frame};

/// The hardware device type preferred on this platform, if any.
pub fn preferred_device_type() -> Option<ffi::AVHWDeviceType> {
    if cfg!(target_os = "windows") {
        Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA)
    } else if cfg!(target_os = "macos") {
        Some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VIDEOTOOLBOX)
    } else if cfg!(target_os = "linux") {
        vaapi_available().then_some(ffi::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI)
    } else {
        None
    }
}

/// Whether VAAPI can be used at all. FFmpeg builds that load libva at runtime (such as the
/// bundled BtbN builds) abort the whole process inside `av_hwdevice_ctx_create` when
/// `libva-drm.so.2` is missing, so check for the library ourselves first. Cached.
pub fn vaapi_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *AVAILABLE.get_or_init(|| {
            // SAFETY: dlopen/dlclose with a valid NUL-terminated name; the handle is only
            // used to close it again, and libva-drm has no load-time side effects we rely on.
            let ok = unsafe {
                let handle = libc::dlopen(
                    c"libva-drm.so.2".as_ptr(),
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                );
                if handle.is_null() {
                    false
                } else {
                    libc::dlclose(handle);
                    true
                }
            };
            if !ok {
                tracing::info!("libva-drm.so.2 not found; VAAPI hardware video disabled");
            }
            ok
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Find the pixel format a decoder uses for `device_type` via the HW_DEVICE_CTX method.
fn find_hw_pix_fmt(
    codec: *const ffi::AVCodec,
    device_type: ffi::AVHWDeviceType,
) -> Option<ffi::AVPixelFormat> {
    let mut i = 0;
    loop {
        // SAFETY: `codec` is a valid AVCodec pointer from `Codec::as_ptr`; the function returns
        // null once `i` runs past the last configuration.
        let cfg = unsafe { ffi::avcodec_get_hw_config(codec, i) };
        if cfg.is_null() {
            return None;
        }
        // SAFETY: `cfg` is non-null and points to static codec configuration data.
        let (methods, dev, fmt) = unsafe { ((*cfg).methods, (*cfg).device_type, (*cfg).pix_fmt) };
        if methods & (ffi::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32) != 0
            && dev == device_type
        {
            return Some(fmt);
        }
        i += 1;
    }
}

/// `get_format` callback: pick the hardware pixel format stored in `opaque`.
unsafe extern "C" fn get_hw_format(
    ctx: *mut ffi::AVCodecContext,
    fmts: *const ffi::AVPixelFormat,
) -> ffi::AVPixelFormat {
    // SAFETY: FFmpeg passes the context we configured in `attach`; `opaque` holds the wanted
    // pixel format as an integer.
    let wanted = unsafe { (*ctx).opaque } as usize as i32;
    let mut p = fmts as *const i32;
    loop {
        // SAFETY: `fmts` is an AV_PIX_FMT_NONE (-1) terminated array. Entries are read as plain
        // integers so unknown values cannot create an invalid enum.
        let f = unsafe { *p };
        if f == -1 {
            break;
        }
        if f == wanted {
            // SAFETY: `p` points at an entry of the array, a valid AVPixelFormat.
            return unsafe { *(p as *const ffi::AVPixelFormat) };
        }
        // SAFETY: we have not reached the terminator yet, so the next element exists.
        p = unsafe { p.add(1) };
    }
    tracing::warn!("hardware pixel format not offered by decoder; hardware decode will fail");
    ffi::AVPixelFormat::AV_PIX_FMT_NONE
}

/// Try to enable hardware decoding on `ctx` (before it is opened). On success returns the
/// hardware pixel format (as the raw integer) that decoded frames will carry.
pub fn attach(ctx: &mut codec::Context, id: codec::Id) -> Option<i32> {
    let device_type = preferred_device_type()?;
    let codec = ffmpeg::decoder::find(id)?;
    // SAFETY: `codec` is a valid decoder handle.
    let hw_fmt = find_hw_pix_fmt(unsafe { codec.as_ptr() }, device_type)?;

    let mut device: *mut ffi::AVBufferRef = ptr::null_mut();
    // SAFETY: `device` is a valid out-pointer; null device name/options select defaults.
    let rc = unsafe {
        ffi::av_hwdevice_ctx_create(&mut device, device_type, ptr::null(), ptr::null_mut(), 0)
    };
    if rc < 0 || device.is_null() {
        tracing::debug!("hardware device creation failed ({rc}); using software decode");
        return None;
    }

    // SAFETY: `ctx` is a valid, not yet opened codec context; we own `device` and give the
    // codec context its own reference, then release ours. `get_format`/`opaque` are only read by
    // FFmpeg on the decoding thread that owns the context.
    unsafe {
        let raw = ctx.as_mut_ptr();
        (*raw).hw_device_ctx = ffi::av_buffer_ref(device);
        (*raw).get_format = Some(get_hw_format);
        (*raw).opaque = hw_fmt as i32 as usize as *mut c_void;
        ffi::av_buffer_unref(&mut device);
        if (*raw).hw_device_ctx.is_null() {
            return None;
        }
    }
    Some(hw_fmt as i32)
}

/// Copy a hardware surface into `dst` (system memory, usually NV12 or P010) including timestamps.
pub fn download(src: &frame::Video, dst: &mut frame::Video) -> Result<(), ffmpeg::Error> {
    // SAFETY: both pointers are valid AVFrames owned by the wrappers; `dst` is unreferenced first
    // so the transfer allocates a fresh software buffer of the right format.
    unsafe {
        ffi::av_frame_unref(dst.as_mut_ptr());
        let rc = ffi::av_hwframe_transfer_data(dst.as_mut_ptr(), src.as_ptr(), 0);
        if rc < 0 {
            return Err(ffmpeg::Error::from(rc));
        }
        let rc = ffi::av_frame_copy_props(dst.as_mut_ptr(), src.as_ptr());
        if rc < 0 {
            return Err(ffmpeg::Error::from(rc));
        }
    }
    Ok(())
}
