//! Real-time webcam video for Watch Together v2 (`docs/TOGETHER_V2.md` section 6).
//!
//! * [`encoder`]: VP8 (libvpx through FFmpeg) webcam encoder with the Low / Standard / High tiers,
//!   probing of the encoders the linked FFmpeg exposes and a graceful fallback chain.
//! * [`decoder`]: the receive side. [`CamDecoderBackend`] is the seam where the sandboxed RT
//!   decode worker plugs in. The default is `remote::SandboxedBackend` (the `--decoderd-rt`
//!   worker); [`InProcessBackend`] decodes in this process (what `KINORA_NO_SANDBOX=1` keeps). [`CamDecoderClient`] holds the per-sender state: validation,
//!   gap detection and rate-limited keyframe requests.
//! * [`engine`]: [`CameraEngineImpl`], the `kinora_core::rt::CameraEngine` implementation
//!   (capture thread -> I420 -> tier scaling -> encode -> `frames()`).

pub mod decoder;
pub mod encoder;
pub mod engine;
mod keyframe;

pub use decoder::{
    CamDecoderBackend, CamDecoderClient, ClientOutput, DecodeError, DecodedCamFrame, DecoderStats,
    InProcessBackend,
};
pub use encoder::{CamEncoder, EncodedChunk, EncoderInfo, probe_encoders, select_encoder};
pub use engine::{CameraEngineImpl, ClockFn, EngineStats};
pub use keyframe::KeyframeGate;
