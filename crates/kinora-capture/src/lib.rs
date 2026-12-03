//! Webcam capture for Watch Together v2 (`docs/TOGETHER_V2.md` section 6.1).
//!
//! * [`CameraSource`] is the small trait the rest of Kinora codes against. Implementations:
//!   [`FakeCamera`] (deterministic test pattern, also selectable at run time with the
//!   `KINORA_FAKE_CAMERA` environment variable) and, behind the `native` feature, `NokhwaCamera`
//!   (Windows Media Foundation, macOS AVFoundation, Linux V4L2 through `nokhwa`).
//! * Raw frames ([`RawFrame`]: MJPEG, YUYV, NV12, I420, RGB, BGR, gray) are converted to
//!   [`I420Frame`] with [`to_i420`] and scaled to a webcam tier with [`scale_cover`]
//!   (cover-crop to the target aspect ratio, box filter).
//!
//! Nothing here opens a device until [`CameraSource::open`] is called, and dropping the returned
//! [`CameraStream`] closes it again. The crate is `forbid(unsafe_code)`.
#![forbid(unsafe_code)]

mod convert;
mod fake;
mod frame;
#[cfg(feature = "native")]
mod native;
mod source;

pub use convert::{scale_cover, to_i420};
pub use fake::{
    FakeBehavior, FakeCamera, FakePattern, FakeSpec, MARKER_BLOCKS, decode_markers, fake_from_env,
};
pub use frame::{I420Frame, RawFormat, RawFrame};
#[cfg(feature = "native")]
pub use native::NokhwaCamera;
pub use source::{
    CameraDevice, CameraError, CameraSource, CameraStream, CaptureEvent, OpenRequest,
    default_source,
};
