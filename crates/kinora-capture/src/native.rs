//! Real cameras through `nokhwa` (Windows Media Foundation, macOS AVFoundation, Linux V4L2).
//!
//! Backend camera objects are not `Send` on every platform, so the device is opened *inside* the
//! capture thread; `open` waits for that thread to report success or the error.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded};
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType,
    Resolution,
};
use nokhwa::{Camera, NokhwaError};

use crate::frame::{RawFormat, RawFrame};
use crate::source::{
    CameraDevice, CameraError, CameraSource, CameraStream, CaptureEvent, OpenRequest,
};

const CAPTURE_FORMATS: &[FrameFormat] = &[
    FrameFormat::MJPEG,
    FrameFormat::YUYV,
    FrameFormat::NV12,
    FrameFormat::RAWRGB,
    FrameFormat::RAWBGR,
    FrameFormat::GRAY,
];

/// Real camera backend. Cheap to construct; touches no hardware until `devices`/`open`.
#[derive(Debug, Default)]
pub struct NokhwaCamera {
    _private: (),
}

impl NokhwaCamera {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Map a backend error string to our error kinds. The backends report permission problems as
/// free text (MSMF `0x80070005` "Access is denied", AVFoundation authorisation status, V4L2
/// `EACCES`).
fn classify(msg: &str) -> CameraError {
    let l = msg.to_lowercase();
    if l.contains("denied")
        || l.contains("permission")
        || l.contains("not authorized")
        || l.contains("not authorised")
        || l.contains("0x80070005")
        || l.contains("os error 13")
    {
        CameraError::PermissionDenied
    } else if l.contains("busy")
        || l.contains("in use")
        || l.contains("os error 16")
        || l.contains("being used")
    {
        CameraError::Busy(msg.to_string())
    } else if l.contains("no such")
        || l.contains("not found")
        || l.contains("os error 2")
        || l.contains("no camera")
    {
        CameraError::NoDevice(msg.to_string())
    } else {
        CameraError::Other(msg.to_string())
    }
}

#[cfg(target_os = "macos")]
fn ensure_authorised() -> Result<(), CameraError> {
    if nokhwa::nokhwa_check() {
        return Ok(());
    }
    // Triggers the system prompt; the callback runs once the user answers.
    nokhwa::nokhwa_initialize(|_| {});
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if nokhwa::nokhwa_check() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(CameraError::PermissionDenied)
}

#[cfg(not(target_os = "macos"))]
fn ensure_authorised() -> Result<(), CameraError> {
    Ok(())
}

impl CameraSource for NokhwaCamera {
    fn devices(&self) -> Result<Vec<CameraDevice>, CameraError> {
        ensure_authorised()?;
        let list =
            nokhwa::query(ApiBackend::Auto).map_err(|e| CameraError::Unavailable(e.to_string()))?;
        Ok(list
            .into_iter()
            .enumerate()
            .map(|(i, info)| CameraDevice {
                id: info.index().as_string(),
                name: info.human_name(),
                is_default: i == 0,
            })
            .collect())
    }

    fn open(
        &self,
        device: Option<&str>,
        request: OpenRequest,
    ) -> Result<CameraStream, CameraError> {
        ensure_authorised()?;
        let index = match device {
            None => CameraIndex::Index(0),
            Some(id) => match id.parse::<u32>() {
                Ok(i) => CameraIndex::Index(i),
                Err(_) => CameraIndex::String(id.to_string()),
            },
        };
        let (tx, rx) = bounded(2);
        let (ready_tx, ready_rx) = bounded::<Result<OpenRequest, CameraError>>(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("camera-capture".into())
            .spawn(move || capture_thread(index, request, tx, ready_tx, stop2))
            .map_err(|e| CameraError::Other(e.to_string()))?;
        match ready_rx.recv_timeout(Duration::from_secs(90)) {
            Ok(Ok(mode)) => Ok(CameraStream::new(rx, stop, thread, mode)),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                Err(CameraError::Other("camera did not open in time".into()))
            }
        }
    }
}

fn preferred_format(request: OpenRequest) -> RequestedFormat<'static> {
    let mode = CameraFormat::new(
        Resolution::new(request.width, request.height),
        FrameFormat::MJPEG,
        request.fps,
    );
    RequestedFormat::with_formats(RequestedFormatType::Closest(mode), CAPTURE_FORMATS)
}

fn fallback_format(error: &NokhwaError) -> Option<RequestedFormat<'static>> {
    // Nokhwa's Closest request requires the requested pixel format and can fail when the
    // requested resolution is absent. Let Media Foundation pick an advertised mode we decode.
    match error {
        NokhwaError::InitializeError {
            backend: ApiBackend::MediaFoundation,
            error,
        } if error == "Failed to fulfill requested format" => Some(RequestedFormat::with_formats(
            RequestedFormatType::None,
            CAPTURE_FORMATS,
        )),
        _ => None,
    }
}

fn capture_thread(
    index: CameraIndex,
    request: OpenRequest,
    tx: Sender<CaptureEvent>,
    ready: Sender<Result<OpenRequest, CameraError>>,
    stop: Arc<AtomicBool>,
) {
    let camera = Camera::new(index.clone(), preferred_format(request)).or_else(|error| {
        let Some(format) = fallback_format(&error) else {
            return Err(error);
        };
        tracing::debug!(%error, "retrying camera with an advertised capture mode");
        Camera::new(index, format)
    });
    let mut cam = match camera {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(classify(&e.to_string())));
            return;
        }
    };
    if let Err(e) = cam.open_stream() {
        let _ = ready.send(Err(classify(&e.to_string())));
        return;
    }
    let fmt = cam.camera_format();
    let _ = ready.send(Ok(OpenRequest {
        width: fmt.width(),
        height: fmt.height(),
        fps: fmt.frame_rate(),
    }));
    let mut errors = 0u32;
    while !stop.load(Ordering::Acquire) {
        match cam.frame() {
            Ok(buf) => {
                errors = 0;
                let res = buf.resolution();
                let format = match buf.source_frame_format() {
                    FrameFormat::MJPEG => RawFormat::Mjpeg,
                    FrameFormat::YUYV => RawFormat::Yuyv,
                    FrameFormat::NV12 => RawFormat::Nv12,
                    FrameFormat::GRAY => RawFormat::Gray,
                    FrameFormat::RAWRGB => RawFormat::Rgb,
                    FrameFormat::RAWBGR => RawFormat::Bgr,
                };
                let raw = RawFrame {
                    width: res.width(),
                    height: res.height(),
                    format,
                    data: buf.buffer().to_vec(),
                    captured: Instant::now(),
                };
                // Consumer lagging: drop this frame rather than queue.
                let _ = tx.try_send(CaptureEvent::Frame(raw));
            }
            Err(e) => {
                errors += 1;
                tracing::debug!("camera read error: {e}");
                if errors >= 20 {
                    let _ =
                        tx.send_timeout(CaptureEvent::Lost(e.to_string()), Duration::from_secs(1));
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    let _ = cam.stop_stream();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_falls_back_to_the_cameras_supported_format() {
        let error = NokhwaError::InitializeError {
            backend: ApiBackend::MediaFoundation,
            error: "Failed to fulfill requested format".into(),
        };
        for mode in [
            CameraFormat::new_from(1280, 720, FrameFormat::NV12, 30),
            CameraFormat::new_from(640, 480, FrameFormat::MJPEG, 30),
        ] {
            assert!(
                preferred_format(OpenRequest::default())
                    .fulfill(&[mode])
                    .is_none()
            );
            assert_eq!(
                fallback_format(&error).unwrap().fulfill(&[mode]),
                Some(mode)
            );
        }
    }

    #[test]
    fn windows_permission_errors_do_not_retry_capture() {
        let error = NokhwaError::InitializeError {
            backend: ApiBackend::MediaFoundation,
            error: "0x80070005: Access is denied".into(),
        };
        assert!(fallback_format(&error).is_none());
        assert_eq!(classify(&error.to_string()), CameraError::PermissionDenied);
    }
}
