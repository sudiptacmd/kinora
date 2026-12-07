//! Real-time A/V contract for Watch Together v2 (`docs/TOGETHER_V2.md`, wave W0).
//!
//! Pure types, constants and traits; no I/O and no behaviour beyond small helpers. The four
//! parallel waves build against this module:
//!
//! * W1 (`kinora-together`) implements [`MediaTransport`] and [`RoomControl`].
//! * W2 (`kinora-voice`) implements [`VoiceEngine`].
//! * W3 (`kinora-capture` / `kinora-media`) implements [`CameraEngine`].
//! * W4 (UI) codes against the traits and runs on fakes.
//!
//! Traits are plain synchronous traits (`&self`, `Send + Sync`) that hand out crossbeam
//! [`Receiver`]s, matching the style of `kinora-together`'s `TogetherService`.
//!
//! [`sim::SimLink`] (behind `cfg(test)` or the `sim` feature) is a deterministic network
//! simulator for loopback tests.

use std::fmt;

use bytes::Bytes;
pub use crossbeam_channel::Receiver;
use serde::{Deserialize, Serialize};

use crate::Micros;

pub mod consts;
pub mod movie;
mod tier;
pub use tier::{CamBudget, CamTier, Tier};

#[cfg(any(test, feature = "sim"))]
pub mod sim;

/// Room-local participant id. Assigned by the host (`JoinAccept.participant_id`); the host is 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ParticipantId(pub u8);

impl ParticipantId {
    pub const HOST: ParticipantId = ParticipantId(0);

    pub fn is_host(self) -> bool {
        self == Self::HOST
    }
}

impl fmt::Display for ParticipantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// What a stream carries; used in subscriptions and policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MediaKind {
    Voice,
    Camera,
    Movie,
}

/// Microphone state (`docs/TOGETHER_V2.md` 5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MicState {
    /// Device closed.
    #[default]
    Off,
    /// Device open (instant unmute, AEC warm-up) but frames are discarded before the network.
    Muted,
    /// Frames are gated by [`MicMode`] and sent.
    Live,
}

/// How a `Live` microphone is gated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MicMode {
    /// Always transmit.
    OpenMic,
    /// Transmit while the VAD says speech (hang 400 ms).
    #[default]
    VoiceActivation,
    /// Transmit only while the PTT key is held (80 ms release tail).
    PushToTalk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CamState {
    #[default]
    Off,
    On,
}

/// A participant's own A/V state (`MyMedia` plus the speaking indicator).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct MediaState {
    pub mic: MicState,
    pub cam: CamState,
    /// Smoothed speaking indicator (not authoritative on the wire; receivers derive it too).
    pub speaking: bool,
}

/// Room-wide A/V and quality policy. Applies to guests only (decision D9); the host is exempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomPolicy {
    /// New joins are rejected with `JoinReject::Locked`.
    pub locked: bool,
    pub allow_mic: bool,
    pub allow_cam: bool,
    /// Highest movie tier any guest may use. `Tier::Original` means uncapped; `Tier::Auto` is
    /// treated as uncapped too.
    pub max_guest_quality: Tier,
    /// Webcam tier cap for guests. `None` = automatic by room size ([`CamTier::auto_for_room_size`]).
    pub guest_cam_cap: Option<CamTier>,
}

impl Default for RoomPolicy {
    fn default() -> Self {
        Self {
            locked: false,
            allow_mic: true,
            allow_cam: true,
            max_guest_quality: Tier::Original,
            guest_cam_cap: None,
        }
    }
}

impl RoomPolicy {
    /// The movie tier a viewer actually gets for their choice: clamps to `max_guest_quality`.
    /// `Auto` stays `Auto` (the ABR itself honours the cap).
    pub fn clamp_viewer_choice(&self, choice: Tier) -> Tier {
        let cap = match self.max_guest_quality {
            Tier::Auto => Tier::Original,
            t => t,
        };
        match choice {
            Tier::Auto => Tier::Auto,
            t => t.min(cap),
        }
    }
}

/// Per-participant override (`PeerPolicy` message), applied by the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPolicy {
    pub id: ParticipantId,
    pub allow_mic: bool,
    pub allow_cam: bool,
    pub cam_cap: Option<CamTier>,
}

/// One Opus packet (20 ms) plus routing metadata. The host stamps `sender`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPacket {
    pub sender: ParticipantId,
    pub seq: u16,
    /// Host-time timestamp in units of 20 ms ([`consts::OPUS_FRAME_MS`]).
    pub ts_20ms: u32,
    pub flags: AudioFlags,
    /// Opus payload, <= [`consts::MAX_AUDIO_DATAGRAM`] bytes.
    pub opus: Vec<u8>,
}

impl AudioPacket {
    /// Host-time timestamp in microseconds.
    pub fn timestamp_us(&self) -> Micros {
        i64::from(self.ts_20ms) * consts::OPUS_FRAME_MS as i64 * 1000
    }

    /// Convert host-time microseconds to the 20 ms wire unit (wraps like the wire field).
    pub fn ts_from_micros(us: Micros) -> u32 {
        (us.div_euclid(consts::OPUS_FRAME_MS as i64 * 1000)) as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AudioFlags {
    /// Sender-side voice-activity decision.
    pub vad: bool,
    /// Packet is a DTX comfort-noise update.
    pub dtx: bool,
    /// Packet carries in-band FEC for the previous frame.
    pub fec: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VideoCodec {
    Vp8,
    Vp9,
    H264,
    Av1,
}

/// Header of one webcam frame (one unidirectional stream per frame).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFrameHeader {
    pub sender: ParticipantId,
    pub seq: u32,
    /// Capture time on the host clock, microseconds.
    pub timestamp_us: Micros,
    pub keyframe: bool,
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub tier: CamTier,
}

/// An encoded webcam frame: header plus codec payload (<= [`consts::MAX_VIDEO_PAYLOAD`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncodedVideoFrame {
    pub header: VideoFrameHeader,
    pub payload: Bytes,
}

/// Receiver asks the sender (via the host) for a keyframe; rate-limited to
/// [`consts::KEYFRAME_REQUEST_MIN_INTERVAL_MS`] per stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyframeRequest {
    /// Whose camera stream needs the keyframe.
    pub participant: ParticipantId,
}

/// Receiver subscription item: `wanted == false` stops forwarding that stream to me.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Subscription {
    pub participant: ParticipantId,
    pub kind: MediaKind,
    pub wanted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceKind {
    Input,
    Output,
    Camera,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Stable id where the platform provides one, else the name.
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub is_default: bool,
}

/// Send priority classes on the A/V connection (`docs/TOGETHER_V2.md` 3.3). Higher is sent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PriorityClass {
    /// Control, policy, sync, chat.
    Control,
    /// Voice datagrams (emitted before any stream data).
    Voice,
    /// Movie ranges while the guest buffer is low.
    MovieUrgent,
    CamKeyframe,
    CamDelta,
    /// Movie prefetch with a healthy buffer.
    MoviePrefetch,
}

impl PriorityClass {
    /// Numeric stream priority. Voice is a datagram; its value only fixes the ordering.
    pub fn value(self) -> i32 {
        match self {
            PriorityClass::Control => 100,
            PriorityClass::Voice => 110,
            PriorityClass::MovieUrgent => 20,
            PriorityClass::CamKeyframe => 15,
            PriorityClass::CamDelta => 10,
            PriorityClass::MoviePrefetch => 0,
        }
    }

    pub fn for_video(header: &VideoFrameHeader) -> Self {
        if header.keyframe {
            PriorityClass::CamKeyframe
        } else {
            PriorityClass::CamDelta
        }
    }
}

/// Short relay name (`aps1`, `use1`) stored inline so [`LinkStats`] stays `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RelayRegion {
    len: u8,
    bytes: [u8; Self::MAX],
}

impl RelayRegion {
    const MAX: usize = 7;

    /// Keeps the first seven ASCII letters, digits and dashes of `name`.
    pub fn new(name: &str) -> Self {
        let mut out = Self::default();
        for b in name
            .bytes()
            .filter(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            if usize::from(out.len) == Self::MAX {
                break;
            }
            out.bytes[usize::from(out.len)] = b.to_ascii_lowercase();
            out.len += 1;
        }
        out
    }

    pub fn as_str(&self) -> &str {
        // Only ASCII bytes are ever stored.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or("")
    }
}

/// Route a connection currently sends on (local only; see `kinora_together::PathKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkPath {
    #[default]
    Unknown,
    Direct,
    Relay(RelayRegion),
}

/// Connection quality sample used by the host governor and guest ABR.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LinkStats {
    /// Route of the connection (local only, never sent).
    #[serde(skip)]
    pub path: LinkPath,
    pub goodput_bps: u64,
    pub rtt_ms: u32,
    pub loss: f32,
    pub relayed: bool,
    /// How far the host holds back the cameras it sends to this person so the movie and voice
    /// keep their share of the link (the host sets it; the person's tiles show it).
    #[serde(skip)]
    pub cam_limit: CamLimit,
    /// Bandwidth ceiling on this participant's outgoing camera.
    #[serde(skip)]
    pub cam_send_limit: CamLimit,
    /// Cumulative UDP bytes this end has sent and received on the connection (local only).
    #[serde(skip)]
    pub tx_bytes: u64,
    #[serde(skip)]
    pub rx_bytes: u64,
    /// Cumulative QUIC packets sent and declared lost (local only). Differences over a window
    /// give the recent loss, which the lifetime ratio in `loss` cannot show.
    #[serde(skip)]
    pub sent_packets: u64,
    #[serde(skip)]
    pub lost_packets: u64,
}

/// Recent rates and loss derived from the cumulative counters of [`LinkStats`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LinkRates {
    /// Current upload and download throughput of the connection in bits per second.
    pub up_bps: u64,
    pub down_bps: u64,
    /// Packet loss over the last few seconds, 0.0 to 1.0.
    pub loss: f32,
}

/// Turns the cumulative counters of [`LinkStats`] into smoothed throughput and recent loss.
#[derive(Debug, Default)]
pub struct LinkMeter {
    last: Option<(std::time::Instant, LinkStats)>,
    rates: LinkRates,
}

impl LinkMeter {
    const MIN_WINDOW: std::time::Duration = std::time::Duration::from_millis(900);
    /// Weight of the newest window; older windows fade by the rest.
    const NEW: f64 = 0.5;

    /// Feed a fresh sample. Returns the smoothed rates; calls closer than a second apart
    /// return the previous result.
    pub fn observe(&mut self, now: std::time::Instant, stats: &LinkStats) -> LinkRates {
        let Some((at, prev)) = self.last else {
            self.last = Some((now, *stats));
            return self.rates;
        };
        let dt = now.saturating_duration_since(at);
        if dt < Self::MIN_WINDOW {
            return self.rates;
        }
        self.last = Some((now, *stats));
        if stats.tx_bytes < prev.tx_bytes || stats.sent_packets < prev.sent_packets {
            // A new connection: start over.
            self.rates = LinkRates::default();
            return self.rates;
        }
        let secs = dt.as_secs_f64();
        let mix = |old: u64, bytes: u64| {
            let now_bps = bytes as f64 * 8.0 / secs;
            (old as f64 * (1.0 - Self::NEW) + now_bps * Self::NEW) as u64
        };
        self.rates.up_bps = mix(self.rates.up_bps, stats.tx_bytes - prev.tx_bytes);
        self.rates.down_bps = mix(
            self.rates.down_bps,
            stats.rx_bytes.saturating_sub(prev.rx_bytes),
        );
        let sent = stats.sent_packets - prev.sent_packets;
        let lost = stats.lost_packets.saturating_sub(prev.lost_packets);
        let window_loss = if sent >= 10 {
            (lost as f64 / sent as f64).min(1.0)
        } else {
            // Too little traffic to judge: let the old figure fade.
            f64::from(self.rates.loss) * 0.5
        };
        self.rates.loss =
            (f64::from(self.rates.loss) * (1.0 - Self::NEW) + window_loss * Self::NEW) as f32;
        self.rates
    }
}

/// Cameras sent to one person, as limited by their link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub enum CamLimit {
    /// No room for camera traffic.
    Paused,
    /// At most this tier.
    Tier(CamTier),
    /// Whatever the camera would otherwise produce.
    #[default]
    Full,
}

impl CamLimit {
    pub fn allows(self, tier: CamTier) -> bool {
        self >= Self::Tier(tier)
    }
}

/// Errors from the engine traits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RtError {
    /// Feature unavailable (older peer, policy, missing codec).
    Unsupported(String),
    /// Blocked by room policy or lock.
    Denied(String),
    /// OS permission denied (camera/microphone).
    PermissionDenied,
    /// Device missing or unplugged.
    NoDevice(String),
    /// Transport closed.
    Closed,
    Other(String),
}

impl fmt::Display for RtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RtError::Unsupported(s) => write!(f, "unsupported: {s}"),
            RtError::Denied(s) => write!(f, "denied: {s}"),
            RtError::PermissionDenied => write!(f, "permission denied"),
            RtError::NoDevice(s) => write!(f, "no such device: {s}"),
            RtError::Closed => write!(f, "closed"),
            RtError::Other(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for RtError {}

pub type RtResult<T> = Result<T, RtError>;

/// Moves audio packets and video frames between participants (W1 implements).
///
/// Sends are non-blocking and best-effort (drop on congestion). Receivers deliver packets from
/// all remote participants; demultiplex by `sender`.
pub trait MediaTransport: Send + Sync {
    /// Send one voice packet (datagram class [`PriorityClass::Voice`]).
    fn send_audio(&self, packet: AudioPacket) -> RtResult<()>;
    /// Send one webcam frame; class from [`PriorityClass::for_video`].
    fn send_video(&self, frame: EncodedVideoFrame) -> RtResult<()>;
    fn audio_rx(&self) -> Receiver<AudioPacket>;
    fn video_rx(&self) -> Receiver<EncodedVideoFrame>;
    /// Replace the full subscription set.
    fn set_subscriptions(&self, items: Vec<Subscription>) -> RtResult<()>;
    /// Ask for a keyframe of `req.participant`'s camera.
    fn request_keyframe(&self, req: KeyframeRequest) -> RtResult<()>;
    /// Keyframe requests addressed to *my* camera encoder.
    fn keyframe_requests(&self) -> Receiver<KeyframeRequest>;
    fn stats(&self) -> LinkStats;
}

/// Events from a [`VoiceEngine`].
#[derive(Debug, Clone, PartialEq)]
pub enum VoiceEvent {
    /// Smoothed speaking change (local or remote).
    Speaking {
        participant: ParticipantId,
        speaking: bool,
    },
    /// Input level for meters, 0.0..=1.0 (local mic only).
    InputLevel(f32),
    /// The selected device disappeared; the engine fell back to the system default.
    DeviceLost {
        kind: DeviceKind,
    },
    Error(String),
}

/// Capture, encode, decode and mix voice (W2 implements).
pub trait VoiceEngine: Send + Sync {
    /// Open the microphone and start encoding (state `Muted` until [`set_mic_state`](Self::set_mic_state)).
    fn start_capture(&self) -> RtResult<()>;
    fn stop_capture(&self);
    fn set_mic_state(&self, state: MicState);
    fn set_mic_mode(&self, mode: MicMode);
    /// Push-to-talk key state.
    fn set_ptt_held(&self, held: bool);
    /// Per-participant gain, clamped to `0.0..=2.0` (0-200 %).
    fn set_participant_gain(&self, participant: ParticipantId, gain: f32);
    /// Deafen = mute all remote voices.
    fn set_deafened(&self, deafened: bool);
    fn events(&self) -> Receiver<VoiceEvent>;
    /// `Input` and `Output` devices.
    fn list_devices(&self, kind: DeviceKind) -> RtResult<Vec<DeviceInfo>>;
    /// Select a device by id; `None` = follow the system default. Hot-swaps while running.
    fn select_device(&self, kind: DeviceKind, id: Option<String>) -> RtResult<()>;
}

/// Events from a [`CameraEngine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraEvent {
    Started,
    Stopped,
    PermissionDenied,
    DeviceLost,
    Error(String),
}

/// Webcam capture and encode (W3 implements).
pub trait CameraEngine: Send + Sync {
    fn enumerate(&self) -> RtResult<Vec<DeviceInfo>>;
    /// Start capture + encode; `None` = default camera.
    fn start(&self, device_id: Option<String>) -> RtResult<()>;
    fn stop(&self);
    /// Restart the encoder at a new tier (produces a keyframe).
    fn set_tier(&self, tier: CamTier) -> RtResult<()>;
    /// Force the next frame to be a keyframe.
    fn request_keyframe(&self);
    /// Encoded frames ready for [`MediaTransport::send_video`].
    fn frames(&self) -> Receiver<EncodedVideoFrame>;
    fn events(&self) -> Receiver<CameraEvent>;
}

/// Host-side room administration plus the viewer's own quality choice (W1 implements).
pub trait RoomControl: Send + Sync {
    fn policy(&self) -> RoomPolicy;
    /// Host only. Replaces the room policy and broadcasts `RoomState`.
    fn set_policy(&self, policy: RoomPolicy) -> RtResult<()>;
    /// Host only. Lock or unlock the room.
    fn set_locked(&self, locked: bool) -> RtResult<()>;
    /// Host only. Per-participant override.
    fn set_peer_policy(&self, policy: PeerPolicy) -> RtResult<()>;
    /// Host only.
    fn kick(&self, participant: ParticipantId) -> RtResult<()>;
    /// Host only. Cap one viewer's movie tier (below the room max).
    fn set_viewer_quality_cap(&self, participant: ParticipantId, cap: Tier) -> RtResult<()>;
    /// Viewer: my movie quality choice (clamped by policy).
    fn set_my_quality(&self, choice: Tier) -> RtResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt<T>(v: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + fmt::Debug,
    {
        let bytes = postcard::to_stdvec(v).unwrap();
        let back: T = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(&back, v);
        back
    }

    #[test]
    fn serde_round_trip_wire_types() {
        rt(&ParticipantId(7));
        for k in [MediaKind::Voice, MediaKind::Camera, MediaKind::Movie] {
            rt(&k);
        }
        for m in [MicState::Off, MicState::Muted, MicState::Live] {
            rt(&m);
        }
        for m in [
            MicMode::OpenMic,
            MicMode::VoiceActivation,
            MicMode::PushToTalk,
        ] {
            rt(&m);
        }
        rt(&MediaState {
            mic: MicState::Live,
            cam: CamState::On,
            speaking: true,
        });
        rt(&RoomPolicy {
            locked: true,
            allow_mic: false,
            allow_cam: true,
            max_guest_quality: Tier::P720,
            guest_cam_cap: Some(CamTier::Low),
        });
        rt(&RoomPolicy::default());
        rt(&PeerPolicy {
            id: ParticipantId(3),
            allow_mic: true,
            allow_cam: false,
            cam_cap: None,
        });
        rt(&AudioPacket {
            sender: ParticipantId(2),
            seq: 65535,
            ts_20ms: 123_456,
            flags: AudioFlags {
                vad: true,
                dtx: false,
                fec: true,
            },
            opus: vec![1, 2, 3, 4],
        });
        let header = VideoFrameHeader {
            sender: ParticipantId(1),
            seq: 99,
            timestamp_us: -5,
            keyframe: true,
            codec: VideoCodec::Vp8,
            width: 640,
            height: 360,
            tier: CamTier::Standard,
        };
        rt(&header);
        rt(&EncodedVideoFrame {
            header,
            payload: Bytes::from_static(&[9, 8, 7]),
        });
        rt(&KeyframeRequest {
            participant: ParticipantId(4),
        });
        rt(&Subscription {
            participant: ParticipantId(4),
            kind: MediaKind::Camera,
            wanted: false,
        });
        rt(&DeviceInfo {
            id: "hw:1".into(),
            name: "Mic".into(),
            kind: DeviceKind::Input,
            is_default: true,
        });
        rt(&LinkStats {
            goodput_bps: 1_000_000,
            rtt_ms: 40,
            loss: 0.01,
            relayed: true,
            ..LinkStats::default()
        });
        for t in Tier::ALL {
            rt(&t);
        }
        for t in CamTier::ALL {
            rt(&t);
        }
        for c in [VideoCodec::Vp9, VideoCodec::H264, VideoCodec::Av1] {
            rt(&c);
        }
    }

    #[test]
    fn audio_timestamp_units() {
        let p = AudioPacket {
            sender: ParticipantId::HOST,
            seq: 0,
            ts_20ms: 50,
            flags: AudioFlags::default(),
            opus: vec![],
        };
        assert_eq!(p.timestamp_us(), 1_000_000);
        assert_eq!(AudioPacket::ts_from_micros(1_000_000), 50);
    }

    #[test]
    fn priority_ordering() {
        use PriorityClass::*;
        let order = [
            Voice,
            Control,
            MovieUrgent,
            CamKeyframe,
            CamDelta,
            MoviePrefetch,
        ];
        assert!(order.windows(2).all(|w| w[0].value() > w[1].value()));
    }

    #[test]
    fn policy_clamps_viewer_choice() {
        let p = RoomPolicy {
            max_guest_quality: Tier::P720,
            ..RoomPolicy::default()
        };
        assert_eq!(p.clamp_viewer_choice(Tier::Original), Tier::P720);
        assert_eq!(p.clamp_viewer_choice(Tier::P1080), Tier::P720);
        assert_eq!(p.clamp_viewer_choice(Tier::P480), Tier::P480);
        assert_eq!(p.clamp_viewer_choice(Tier::Auto), Tier::Auto);
        assert_eq!(
            RoomPolicy::default().clamp_viewer_choice(Tier::Original),
            Tier::Original
        );
    }
}

#[cfg(test)]
mod link_meter_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn at(base: Instant, s: u64) -> Instant {
        base + Duration::from_secs(s)
    }

    #[test]
    fn rates_follow_the_counters_and_loss_recovers() {
        let t0 = Instant::now();
        let mut meter = LinkMeter::default();
        let mut stats = LinkStats::default();
        meter.observe(t0, &stats);
        let mut last = LinkRates::default();
        for s in 1..=6 {
            // 1 Mbit/s up, 2 Mbit/s down, 10% loss.
            stats.tx_bytes += 125_000;
            stats.rx_bytes += 250_000;
            stats.sent_packets += 100;
            stats.lost_packets += 10;
            last = meter.observe(at(t0, s), &stats);
        }
        assert!((900_000..=1_000_000).contains(&last.up_bps), "{last:?}");
        assert!((1_800_000..=2_000_000).contains(&last.down_bps), "{last:?}");
        assert!(last.loss > 0.08 && last.loss <= 0.1, "{last:?}");
        for s in 7..=14 {
            stats.sent_packets += 100;
            last = meter.observe(at(t0, s), &stats);
        }
        assert!(
            last.loss < 0.01,
            "loss must fade once the link is clean: {last:?}"
        );
        assert!(last.up_bps < 10_000);
    }
}

#[cfg(test)]
mod relay_region_tests {
    use super::*;

    #[test]
    fn region_keeps_short_ascii_names() {
        assert_eq!(RelayRegion::new("aps1").as_str(), "aps1");
        assert_eq!(RelayRegion::new("USE1").as_str(), "use1");
        assert_eq!(RelayRegion::new("a.b c").as_str(), "abc");
        assert_eq!(RelayRegion::new("averyverylongname").as_str().len(), 7);
        assert_eq!(RelayRegion::default().as_str(), "");
    }
}
