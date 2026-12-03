use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crossbeam_channel::Receiver;

use crate::frame::RawFrame;

/// A camera the user can pick.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CameraDevice {
    /// Stable id where the platform provides one (V4L2 path, MF symbolic link), else the index.
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Requested capture mode. Backends pick the closest mode the camera offers; the pipeline
/// downsizes afterwards, so this is a hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenRequest {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Default for OpenRequest {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CameraError {
    /// The OS refused camera access (macOS/Windows privacy settings, missing `video` group...).
    #[error("camera permission denied")]
    PermissionDenied,
    #[error("no such camera: {0}")]
    NoDevice(String),
    /// Another application holds the camera exclusively.
    #[error("camera is busy: {0}")]
    Busy(String),
    #[error("camera backend unavailable: {0}")]
    Unavailable(String),
    #[error("{0}")]
    Other(String),
}

/// What a running capture delivers.
#[derive(Debug)]
pub enum CaptureEvent {
    Frame(RawFrame),
    /// The device went away (unplugged, taken over); the stream is finished.
    Lost(String),
}

/// A running capture. Dropping it stops the capture thread and closes the device.
#[derive(Debug)]
pub struct CameraStream {
    rx: Receiver<CaptureEvent>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Mode the camera actually delivers (informational).
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl CameraStream {
    pub fn new(
        rx: Receiver<CaptureEvent>,
        stop: Arc<AtomicBool>,
        thread: JoinHandle<()>,
        mode: OpenRequest,
    ) -> Self {
        Self {
            rx,
            stop,
            thread: Some(thread),
            width: mode.width,
            height: mode.height,
            fps: mode.fps,
        }
    }

    pub fn events(&self) -> &Receiver<CaptureEvent> {
        &self.rx
    }

    /// Stop capturing and wait for the device to close. Idempotent.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CameraStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A source of cameras.
pub trait CameraSource: Send + Sync + std::fmt::Debug {
    /// List cameras. Must not open any of them.
    fn devices(&self) -> Result<Vec<CameraDevice>, CameraError>;
    /// Open `device` (`None` = default) and start delivering frames. The capture thread never
    /// queues more than a couple of frames: when the consumer lags, frames are dropped.
    fn open(&self, device: Option<&str>, request: OpenRequest)
    -> Result<CameraStream, CameraError>;
}

/// The camera source for this process: the fake camera when `KINORA_FAKE_CAMERA` is set,
/// otherwise the real one (`native` feature) or an always-empty source.
pub fn default_source() -> Arc<dyn CameraSource> {
    if let Some(fake) = crate::fake::fake_from_env() {
        return Arc::new(fake);
    }
    #[cfg(feature = "native")]
    {
        Arc::new(crate::native::NokhwaCamera::new())
    }
    #[cfg(not(feature = "native"))]
    {
        Arc::new(crate::fake::FakeCamera::with_behavior(
            crate::fake::FakeBehavior::NoDevices,
        ))
    }
}
