//! Constants from `docs/TOGETHER_V2.md`, in one place.

// --- Audio (section 5) ---
pub const OPUS_SAMPLE_RATE: u32 = 48_000;
/// Opus frame duration.
pub const OPUS_FRAME_MS: u32 = 20;
/// Samples per channel in one Opus frame at 48 kHz.
pub const OPUS_FRAME_SAMPLES: usize = (OPUS_SAMPLE_RATE / 1000 * OPUS_FRAME_MS) as usize;
/// Default voice bitrate (mono VOIP).
pub const VOICE_BITRATE_BPS: u32 = 24_000;
/// Host cap range for the voice bitrate.
pub const VOICE_BITRATE_MIN_BPS: u32 = 16_000;
pub const VOICE_BITRATE_MAX_BPS: u32 = 32_000;
/// Upper bound of one audio datagram payload.
pub const MAX_AUDIO_DATAGRAM: usize = 200;
/// Jitter buffer target-delay bounds (adaptive).
pub const JITTER_MIN_MS: u32 = 40;
pub const JITTER_MAX_MS: u32 = 200;
/// Packets the jitter buffer waits for before declaring loss.
pub const JITTER_REORDER_WINDOW: usize = 5;
/// Speaking indicator smoothing.
pub const SPEAKING_ATTACK_MS: u32 = 120;
pub const SPEAKING_RELEASE_MS: u32 = 300;
/// Voice-activation hang time and PTT release tail.
pub const VAD_HANG_MS: u32 = 400;
pub const PTT_RELEASE_TAIL_MS: u32 = 80;
/// Per-participant gain range (0-200 %).
pub const MAX_PARTICIPANT_GAIN: f32 = 2.0;

// --- Video (sections 3 and 6) ---
/// Largest webcam frame payload.
pub const MAX_VIDEO_PAYLOAD: usize = 256 * 1024;
pub const MAX_VIDEO_WIDTH: u16 = 1280;
pub const MAX_VIDEO_HEIGHT: u16 = 720;
/// Webcam keyframe interval in frames (`-g 75`, 5 s at 15 fps); `KeyframeRequest` covers the rest.
pub const CAM_GOP_FRAMES: u32 = 75;
pub const KEYFRAME_REQUEST_MIN_INTERVAL_MS: u32 = 1000;
/// A delta frame not sent within this deadline is reset.
pub const VIDEO_DELTA_DEADLINE_MS: u32 = 250;
/// Wire overhead factor (QUIC/UDP/IP) applied to payload bitrates.
pub const WIRE_OVERHEAD: f64 = 1.07;
/// Host drops camera streams above this multiple of the tier cap.
pub const CAM_CAP_ENFORCE_FACTOR: f64 = 1.5;

// --- Room ---
pub const MAX_PARTICIPANTS: usize = 8;
pub const MAX_NAME_CHARS: usize = 32;

// --- Movie quality ladder (section 8.2) ---
/// GOP of transcoded movie tiers, in seconds. Tier switches happen at keyframes.
pub const MOVIE_GOP_SECS: u32 = 2;
/// Concurrent transcode sessions (one per tier in use).
pub const MAX_CONCURRENT_TRANSCODE_TIERS: usize = 2;
/// Movie audio in transcoded tiers: Opus stereo.
pub const MOVIE_AUDIO_KBPS: u32 = 128;
/// Auto ABR: pick the highest tier whose bitrate is below this fraction of goodput.
pub const ABR_GOODPUT_FRACTION: f64 = 0.7;
/// Auto ABR: step down after the buffer stays below `ABR_LOW_BUFFER_SECS` for this long.
pub const ABR_DOWN_AFTER_SECS: u32 = 2;
pub const ABR_LOW_BUFFER_SECS: u32 = 3;
/// Auto ABR: step up one tier after this long with a healthy buffer.
pub const ABR_UP_AFTER_SECS: u32 = 20;
