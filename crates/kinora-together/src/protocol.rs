//! Watch Together wire types and bounded postcard framing.

use std::io;

use kinora_core::rt::{
    KeyframeRequest, MediaState, PeerPolicy, Subscription, Tier, consts::MAX_PARTICIPANTS,
};
use kinora_core::{Micros, PlaybackState};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub mod media;
mod room;
use crate::rt::movie::{MovieCatalog, MovieEnd, MovieRequest, MovieStart, MovieSubtitle};
pub use room::*;

/// ALPN identifier for protocol 2.
pub const ALPN: &[u8] = b"kinora/together/2";
/// ALPN identifier for protocol 1.
pub const LEGACY_ALPN: &[u8] = b"kinora/together/1";
/// Version byte for protocol 2 frames.
pub const VERSION: u8 = 2;

/// The wire dialect fixed by the connection's negotiated ALPN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// Legacy movie, sync and chat.
    Legacy,
    /// Movie, sync, chat, room controls and real-time media.
    V2,
}

impl Dialect {
    pub(crate) fn from_alpn(alpn: &[u8]) -> Self {
        match alpn {
            ALPN => Self::V2,
            _ => Self::Legacy,
        }
    }

    fn version(self) -> u8 {
        match self {
            Self::Legacy => 1,
            Self::V2 => VERSION,
        }
    }

    fn validate(self, message: &Message) -> Result<(), ProtocolError> {
        if self == Self::Legacy
            && !matches!(
                message,
                Message::Hello { .. }
                    | Message::JoinRequest { .. }
                    | Message::JoinAccept { .. }
                    | Message::JoinReject
                    | Message::Sync(_)
                    | Message::Ping { .. }
                    | Message::Pong { .. }
                    | Message::Chat(_)
                    | Message::Reaction(_)
                    | Message::Bye
                    | Message::Range(_)
            )
        {
            return Err(ProtocolError::Unexpected(
                "version 2 message on legacy connection",
            ));
        }
        message.validate()
    }

    /// Read one frame using this dialect. If interrupted, discard the stream.
    pub async fn read(
        self,
        stream: &mut (impl AsyncRead + Unpin),
    ) -> Result<Message, ProtocolError> {
        let mut prefix = [0; 4];
        stream.read_exact(&mut prefix).await?;
        let len = u32::from_be_bytes(prefix) as usize;
        check_len(len)?;
        let mut frame = vec![0; 4 + len];
        frame[..4].copy_from_slice(&prefix);
        stream.read_exact(&mut frame[4..]).await?;
        self.decode(&frame)
    }

    /// Write one frame using this dialect. If interrupted, discard the stream.
    pub async fn write(
        self,
        stream: &mut (impl AsyncWrite + Unpin),
        message: &Message,
    ) -> Result<(), ProtocolError> {
        stream.write_all(&self.encode(message)?).await?;
        Ok(())
    }
}
/// Maximum encoded payload size, excluding the four-byte prefix.
pub const MAX_FRAME_SIZE: usize = 64 * 1024;
/// Largest byte range a guest may request in one stream (4 MiB).
pub const MAX_RANGE_LEN: u32 = 4 * 1024 * 1024;
/// Longest accepted shared file name in bytes.
pub const MAX_FILE_NAME_BYTES: usize = 1024;
const MAX_CHAT_BYTES: usize = 4096;
const MAX_REACTION_BYTES: usize = 64;

/// A malformed, oversized, unsupported or unexpected wire message.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// The frame length is zero, too small or above 64 KiB.
    #[error("invalid frame length")]
    FrameSize,
    /// The frame carries a version this build does not speak.
    #[error("unsupported protocol version {0}")]
    Version(u8),
    /// The payload is not canonical postcard for any message.
    #[error("invalid postcard payload")]
    Encoding,
    /// A field failed validation.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// A valid message arrived at the wrong time.
    #[error("unexpected {0}")]
    Unexpected(&'static str),
    /// The stream failed.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Size and sampled BLAKE3 digest identifying a file without hashing all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    /// File size in bytes.
    pub size: u64,
    /// BLAKE3 of the size and first/middle/last 1 MiB.
    pub fingerprint: [u8; 32],
}

/// What the host tells a guest about the shared file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    /// Bare file name (no directories).
    pub name: String,
    /// File size in bytes.
    pub size: u64,
    /// Media duration in microseconds.
    pub duration_us: Micros,
    /// See [`FileIdentity::fingerprint`].
    pub fingerprint: [u8; 32],
}

impl FileMeta {
    /// The size and fingerprint as a comparable identity.
    pub fn identity(&self) -> FileIdentity {
        FileIdentity {
            size: self.size,
            fingerprint: self.fingerprint,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        validate_text(&self.name, MAX_FILE_NAME_BYTES, "file name")?;
        if self.name.contains(['/', '\\']) || matches!(self.name.as_str(), "." | "..") {
            return Err(ProtocolError::Invalid("file name"));
        }
        nonnegative(self.duration_us, "media duration")
    }
}

/// How an approved guest gets the media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoinMode {
    /// Fetch byte ranges from the host on demand.
    Stream,
    /// The guest has an identical file; only playback state is exchanged.
    SyncOnly,
}

// Keep the wire representation under this crate's versioning instead of requiring
// serde derives on the shared player contract.
#[derive(Serialize, Deserialize)]
#[serde(remote = "PlaybackState")]
enum WirePlaybackState {
    Idle,
    Loading,
    Playing,
    Paused,
    Buffering,
    Ended,
    Error,
}

/// Host-authoritative playback state.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sync {
    /// Playing, paused, buffering, ...
    #[serde(with = "WirePlaybackState")]
    pub state: PlaybackState,
    /// Media position at `host_time_us`.
    pub pos_us: Micros,
    /// Playback rate, 0.25 to 4.0.
    pub rate: f64,
    /// Host clock when `pos_us` was sampled ([`crate::local_time_us`] on the host).
    pub host_time_us: Micros,
    /// Increases with every update from the host.
    pub seq: u64,
}

impl Sync {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        nonnegative(self.pos_us, "media position")?;
        nonnegative(self.host_time_us, "host time")?;
        if !(0.25..=4.0).contains(&self.rate) {
            return Err(ProtocolError::Invalid("playback rate"));
        }
        Ok(())
    }
}

/// Chat and reactions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocialMessage {
    /// A chat line (at most 4 KiB, no control characters).
    Chat(String),
    /// An emoji reaction (at most 64 bytes).
    Reaction(String),
}

impl SocialMessage {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Chat(text) => validate_text(text, MAX_CHAT_BYTES, "chat message"),
            Self::Reaction(text) => validate_text(text, MAX_REACTION_BYTES, "reaction"),
        }
    }

    pub(crate) fn into_wire(self) -> Message {
        match self {
            Self::Chat(text) => Message::Chat(text),
            Self::Reaction(text) => Message::Reaction(text),
        }
    }
}

/// A request for bytes of the one shared file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    /// First byte requested.
    pub offset: u64,
    /// Number of bytes, 1 to [`MAX_RANGE_LEN`].
    pub len: u32,
}

impl Range {
    /// Exclusive end offset; errors when the length is zero or too large.
    pub fn end(self) -> Result<u64, ProtocolError> {
        if self.len == 0 || self.len > MAX_RANGE_LEN {
            return Err(ProtocolError::Invalid("range length"));
        }
        self.offset
            .checked_add(u64::from(self.len))
            .ok_or(ProtocolError::Invalid("range end"))
    }
}

/// A frame body. All bodies, including Hello and Range, carry the version byte.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// Host to guest: description of the shared file.
    Hello {
        /// The file being shared.
        file_meta: FileMeta,
    },
    /// Guest to host: ask to join, optionally offering a local copy.
    JoinRequest {
        /// Identity of a local file the guest might already own.
        local_file: Option<FileIdentity>,
    },
    /// Host to guest: the join was approved.
    JoinAccept {
        /// Chosen delivery mode.
        mode: JoinMode,
    },
    /// Host to guest: the join was refused.
    JoinReject,
    /// Host to guest: playback state.
    Sync(Sync),
    /// Guest to host: clock probe.
    Ping {
        /// Guest clock when sent.
        guest_send_us: Micros,
    },
    /// Host to guest: clock probe reply.
    Pong {
        /// Echo of the ping timestamp.
        guest_send_us: Micros,
        /// Host clock when the ping arrived.
        host_recv_us: Micros,
        /// Host clock when this reply was sent.
        host_send_us: Micros,
    },
    /// Chat line.
    Chat(String),
    /// Emoji reaction.
    Reaction(String),
    /// Orderly goodbye.
    Bye,
    /// Guest to host on a range stream: request bytes.
    Range(Range),
    // Append new variants; protocol 1 discriminants above are frozen.
    /// Guest to host: extended join request.
    JoinRequestV2(JoinRequestV2),
    /// Host to guest: delivery mode and initial room state.
    JoinAcceptV2(JoinMode, Welcome),
    /// Host to guest: structured rejection.
    JoinRejectV2(JoinRejectReason),
    /// Host to guest: room settings changed.
    RoomState(RoomState),
    /// Host to guest: participant joined, left, or changed state.
    RosterDelta(RosterDelta),
    /// Guest to host: sender's current microphone and camera state.
    MyMedia(MediaState),
    /// Host to guest: individual publishing restrictions.
    PeerPolicy(PeerPolicy),
    /// Guest to host: replace subscriptions.
    Subscribe(Vec<Subscription>),
    /// Receiver to host to source: request a camera keyframe.
    KeyframeRequest(KeyframeRequest),
    /// Host to guest: structured removal.
    Closed(ClosedReason),
    /// Host to guest: chat or reaction with an authenticated author.
    AuthoredSocial(AuthoredSocial),
    /// Guest to host: original-file range with the current playback urgency.
    RangeV2(Range, bool),
    /// Guest to host: movie choice.
    ViewerChoice(Tier),
    /// Guest-to-host estimated downlink goodput in bits per second.
    LinkReport(u64),
    /// Host to guest: available movie tiers and the current epoch.
    MovieCatalog(MovieCatalog),
    /// Guest to host: open a reader at a tier's keyframe boundary.
    MovieOpen(MovieRequest),
    /// Host to guest: the assigned tier and starting boundary.
    MovieStart(MovieStart),
    /// Guest to host: request the next fragment, with its playback urgency.
    MovieNext(bool),
    /// Host to guest: terminal status for this tier reader.
    MovieEnd(MovieEnd),
    /// Guest to host: the tier that is now playing.
    MoviePlaying(Tier),
    /// Host to guest: subtitle text on the movie timeline.
    MovieSubtitle(MovieSubtitle),
    /// Host to guest: the current participant camera ceilings.
    CameraLimits(Vec<CameraLimits>),
    /// Guest to host: measured bandwidth of a camera probe.
    CameraProbeReport(u64),
    /// Guest to host: ask to play, pause or seek. Only sent while the room's
    /// `anyone_controls` is on; the host stays the clock and answers with a normal `Sync`.
    PlaybackRequest(PlaybackAction),
    /// Host to guest: capability bits the host supports, sent once after joining to a guest
    /// that advertised [`PREFETCH_FEATURE`]. A guest never sends the messages of a capability the
    /// host has not announced, so older hosts never see them.
    HostCaps(u64),
    /// Guest to host: how far ahead of the host's playhead this guest wants movie data, in
    /// seconds (`None` = all the way to the end). Only sent after `HostCaps` announced
    /// [`PREFETCH_FEATURE`].
    PrefetchLead(Option<u32>),
    /// Host to guest: the host's current ticket, pushed whenever it changes (the relay or network
    /// mode was switched). A guest that loses its connection dials this ticket. Only sent after
    /// [`TICKET_FEATURE`] was negotiated.
    HostTicket(String),
}

impl Message {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Hello { file_meta } => file_meta.validate(),
            Self::Sync(sync) => sync.validate(),
            Self::Ping { guest_send_us } => nonnegative(*guest_send_us, "ping timestamp"),
            Self::Pong {
                guest_send_us,
                host_recv_us,
                host_send_us,
            } => {
                nonnegative(*guest_send_us, "ping timestamp")?;
                nonnegative(*host_recv_us, "pong timestamp")?;
                if host_recv_us > host_send_us {
                    return Err(ProtocolError::Invalid("pong timestamps"));
                }
                Ok(())
            }
            Self::Chat(text) => validate_text(text, MAX_CHAT_BYTES, "chat message"),
            Self::Reaction(text) => validate_text(text, MAX_REACTION_BYTES, "reaction"),
            Self::Range(range) | Self::RangeV2(range, _) => range.end().map(|_| ()),
            Self::JoinRequestV2(request) => {
                validate_text(&request.client_version, 64, "client version")?;
                if request.profile.name.len() > 512 {
                    return Err(ProtocolError::Invalid("profile name"));
                }
                Ok(())
            }
            Self::JoinAcceptV2(_, welcome) => welcome.validate(),
            Self::MovieCatalog(catalog) => catalog.validate(),
            Self::MovieOpen(request) => request.validate(),
            Self::MovieStart(start) => start.validate(),
            Self::MovieSubtitle(cue) => cue.validate(),
            Self::CameraLimits(limits) if limits.len() > MAX_PARTICIPANTS => {
                Err(ProtocolError::Invalid("camera limits"))
            }
            Self::MoviePlaying(Tier::Auto) => Err(ProtocolError::Invalid("playing tier")),
            Self::Subscribe(items) if items.len() > MAX_PARTICIPANTS * 3 => {
                Err(ProtocolError::Invalid("subscriptions"))
            }
            Self::RosterDelta(RosterDelta::Joined(p) | RosterDelta::Updated(p)) => p.validate(),
            Self::AuthoredSocial(social) => social.message.validate(),
            Self::PlaybackRequest(action) => action.validate(),
            Self::PrefetchLead(Some(0)) => Err(ProtocolError::Invalid("prefetch lead")),
            Self::PrefetchLead(Some(secs)) if *secs > MAX_PREFETCH_LEAD_SECS => {
                Err(ProtocolError::Invalid("prefetch lead"))
            }
            Self::HostTicket(ticket)
                if ticket.is_empty()
                    || ticket.len() > MAX_PUSHED_TICKET
                    || ticket.chars().any(char::is_control) =>
            {
                Err(ProtocolError::Invalid("host ticket"))
            }
            Self::PrefetchLead(_) | Self::HostCaps(_) | Self::HostTicket(_) => Ok(()),
            Self::JoinRejectV2(_)
            | Self::RoomState(_)
            | Self::RosterDelta(RosterDelta::Left(_))
            | Self::MyMedia(_)
            | Self::PeerPolicy(_)
            | Self::Subscribe(_)
            | Self::KeyframeRequest(_)
            | Self::Closed(_)
            | Self::ViewerChoice(_)
            | Self::LinkReport(_)
            | Self::CameraLimits(_)
            | Self::CameraProbeReport(_)
            | Self::MovieNext(_)
            | Self::MovieEnd(_)
            | Self::MoviePlaying(_) => Ok(()),
            Self::JoinRequest { .. } | Self::JoinAccept { .. } | Self::JoinReject | Self::Bye => {
                Ok(())
            }
        }
    }
}

fn validate_text(text: &str, max: usize, what: &'static str) -> Result<(), ProtocolError> {
    if text.len() > max || text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(ProtocolError::Invalid(what));
    }
    Ok(())
}

fn nonnegative(value: Micros, what: &'static str) -> Result<(), ProtocolError> {
    if value < 0 {
        return Err(ProtocolError::Invalid(what));
    }
    Ok(())
}

/// Encode a protocol 2 frame, including its big-endian length prefix.
pub fn encode_frame(message: &Message) -> Result<Vec<u8>, ProtocolError> {
    Dialect::V2.encode(message)
}

/// Decode exactly one protocol 2 frame.
pub fn decode_frame(frame: &[u8]) -> Result<Message, ProtocolError> {
    Dialect::V2.decode(frame)
}

impl Dialect {
    /// Encode a frame, including its big-endian length prefix.
    pub fn encode(self, message: &Message) -> Result<Vec<u8>, ProtocolError> {
        self.validate(message)?;
        let payload = postcard::to_stdvec(message).map_err(|_| ProtocolError::Encoding)?;
        let len = 1 + payload.len();
        check_len(len)?;
        let mut frame = Vec::with_capacity(4 + len);
        frame.extend_from_slice(&(len as u32).to_be_bytes());
        frame.push(self.version());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    /// Decode exactly one frame, rejecting trailing bytes and noncanonical encodings.
    pub fn decode(self, frame: &[u8]) -> Result<Message, ProtocolError> {
        let prefix: [u8; 4] = frame
            .get(..4)
            .ok_or(ProtocolError::FrameSize)?
            .try_into()
            .map_err(|_| ProtocolError::FrameSize)?;
        let len = u32::from_be_bytes(prefix) as usize;
        check_len(len)?;
        if len != frame.len() - 4 {
            return Err(ProtocolError::FrameSize);
        }
        let version = frame[4];
        if version != self.version() {
            return Err(ProtocolError::Version(version));
        }
        let message = postcard::from_bytes(&frame[5..]).map_err(|_| ProtocolError::Encoding)?;
        if self.encode(&message)? != frame {
            return Err(ProtocolError::Encoding);
        }
        Ok(message)
    }
}

fn check_len(len: usize) -> Result<(), ProtocolError> {
    if !(2..=MAX_FRAME_SIZE).contains(&len) {
        return Err(ProtocolError::FrameSize);
    }
    Ok(())
}

/// Read one complete frame. If interrupted after reading starts, discard the stream.
pub async fn read_frame(stream: &mut (impl AsyncRead + Unpin)) -> Result<Message, ProtocolError> {
    Dialect::V2.read(stream).await
}

/// Write one protocol 2 frame. If interrupted, discard the stream.
pub async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    message: &Message,
) -> Result<(), ProtocolError> {
    Dialect::V2.write(stream, message).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_message() {
        let file_meta = FileMeta {
            name: "film.mkv".into(),
            size: 400,
            duration_us: 2_000_000,
            fingerprint: [42; 32],
        };
        let messages = [
            Message::JoinRequest {
                local_file: Some(file_meta.identity()),
            },
            Message::Hello { file_meta },
            Message::JoinAccept {
                mode: JoinMode::SyncOnly,
            },
            Message::JoinReject,
            Message::Sync(Sync {
                state: PlaybackState::Playing,
                pos_us: 100,
                rate: 1.25,
                host_time_us: 200,
                seq: 99,
            }),
            Message::Ping { guest_send_us: 200 },
            Message::Pong {
                guest_send_us: 200,
                host_recv_us: 300,
                host_send_us: 305,
            },
            Message::Chat("hello".into()),
            Message::Reaction("🧡".into()),
            Message::Bye,
            Message::Range(Range {
                offset: 17,
                len: MAX_RANGE_LEN,
            }),
        ];
        for message in messages {
            let frame = encode_frame(&message).unwrap();
            assert_eq!(decode_frame(&frame).unwrap(), message);
            for split in 0..frame.len() {
                assert!(decode_frame(&frame[..split]).is_err());
            }
        }
    }

    #[test]
    fn protocol_one_golden_bytes() {
        let examples: &[(Message, &[u8])] = &[
            (
                Message::Hello {
                    file_meta: FileMeta {
                        name: "f".into(),
                        size: 1,
                        duration_us: 1,
                        fingerprint: [0; 32],
                    },
                },
                &[
                    0, 0, 0, 38, 1, 0, 1, b'f', 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                ],
            ),
            (
                Message::JoinRequest { local_file: None },
                &[0, 0, 0, 3, 1, 1, 0],
            ),
            (
                Message::JoinAccept {
                    mode: JoinMode::SyncOnly,
                },
                &[0, 0, 0, 3, 1, 2, 1],
            ),
            (Message::JoinReject, &[0, 0, 0, 2, 1, 3]),
            (
                Message::Sync(Sync {
                    state: PlaybackState::Playing,
                    pos_us: 0,
                    rate: 1.0,
                    host_time_us: 0,
                    seq: 0,
                }),
                &[0, 0, 0, 14, 1, 4, 2, 0, 0, 0, 0, 0, 0, 0, 240, 63, 0, 0],
            ),
            (Message::Ping { guest_send_us: 1 }, &[0, 0, 0, 3, 1, 5, 2]),
            (
                Message::Pong {
                    guest_send_us: 1,
                    host_recv_us: 2,
                    host_send_us: 3,
                },
                &[0, 0, 0, 5, 1, 6, 2, 4, 6],
            ),
            (Message::Chat("a".into()), &[0, 0, 0, 4, 1, 7, 1, b'a']),
            (Message::Reaction("b".into()), &[0, 0, 0, 4, 1, 8, 1, b'b']),
            (Message::Bye, &[0, 0, 0, 2, 1, 9]),
            (
                Message::Range(Range { offset: 2, len: 3 }),
                &[0, 0, 0, 4, 1, 10, 2, 3],
            ),
        ];
        for (message, bytes) in examples {
            assert_eq!(&Dialect::Legacy.encode(message).unwrap(), bytes);
            assert_eq!(Dialect::Legacy.decode(bytes).unwrap(), *message);
            assert!(matches!(
                Dialect::V2.decode(bytes),
                Err(ProtocolError::Version(1))
            ));
        }
    }

    #[test]
    fn round_trips_appended_variants_and_rejects_them_on_v1() {
        use kinora_core::rt::{CamTier, LinkStats, MediaKind, ParticipantId, RoomPolicy};

        let id = ParticipantId(1);
        let profile = Profile {
            name: "Viewer".into(),
            color: [9, 5, 7],
        };
        let room = RoomState {
            epoch: 9,
            policy: RoomPolicy::default(),
            cam_budget: CamTier::auto_for_room_size(2),
            movie_stream: MovieStream::Original,
            anyone_controls: false,
        };
        let peer_policy = PeerPolicy {
            id,
            allow_mic: false,
            allow_cam: true,
            cam_cap: Some(CamTier::Low),
        };
        let participant = Participant {
            id,
            profile: profile.clone(),
            media: MediaState::default(),
            route_quality: LinkStats::default(),
            legacy: false,
            quality: ViewerQuality {
                choice: Tier::Auto,
                cap: Tier::P720,
            },
            policy: Some(peer_policy),
        };
        let host = Participant {
            id: ParticipantId::HOST,
            policy: None,
            ..participant.clone()
        };
        let examples = [
            Message::JoinRequestV2(JoinRequestV2 {
                local_file: None,
                profile,
                client_version: "0.2".into(),
                features: u64::MAX,
            }),
            Message::JoinAcceptV2(
                JoinMode::Stream,
                Welcome {
                    participant_id: id,
                    room,
                    roster: vec![host, participant.clone()],
                },
            ),
            Message::JoinRejectV2(JoinRejectReason::Locked),
            Message::RoomState(room),
            Message::RosterDelta(RosterDelta::Updated(participant)),
            Message::MyMedia(MediaState::default()),
            Message::PeerPolicy(peer_policy),
            Message::Subscribe(vec![Subscription {
                participant: id,
                kind: MediaKind::Camera,
                wanted: false,
            }]),
            Message::KeyframeRequest(KeyframeRequest { participant: id }),
            Message::Closed(ClosedReason::Kicked),
            Message::AuthoredSocial(AuthoredSocial {
                author: id,
                message: SocialMessage::Chat("hello".into()),
            }),
            Message::RangeV2(Range { offset: 3, len: 2 }, true),
            Message::ViewerChoice(Tier::P480),
            Message::LinkReport(3_000_000),
            Message::MovieCatalog(MovieCatalog {
                epoch: 1,
                origin_us: 0,
                source_height: 1080,
                failed: false,
                tiers: vec![kinora_core::rt::movie::MovieTier {
                    tier: Tier::P360,
                    bitrate_bps: Ok(578_000),
                }],
            }),
            Message::MovieOpen(MovieRequest {
                epoch: 1,
                tier: Tier::P360,
                start_us: 0,
                urgent: true,
                stream: 2,
            }),
            Message::MovieStart(MovieStart {
                epoch: 1,
                tier: Tier::P360,
                start_us: 0,
            }),
            Message::MovieNext(true),
            Message::MovieEnd(MovieEnd::EncoderFailed),
            Message::MoviePlaying(Tier::P360),
            Message::MovieSubtitle(MovieSubtitle {
                epoch: 1,
                start_us: 100_000,
                end_us: 3_000_000,
                text: "A subtitle".into(),
                is_ass: false,
            }),
            Message::CameraLimits(vec![CameraLimits {
                id: ParticipantId::HOST,
                download: kinora_core::rt::CamLimit::Full,
                upload: kinora_core::rt::CamLimit::Paused,
            }]),
            Message::CameraProbeReport(350_000),
            Message::PlaybackRequest(PlaybackAction::Skip(-10_000_000)),
            Message::HostCaps(PREFETCH_FEATURE),
            Message::PrefetchLead(Some(600)),
            Message::HostTicket("kinora1-abcdefg".into()),
        ];
        for (offset, message) in examples.into_iter().enumerate() {
            let mut bytes = Dialect::V2.encode(&message).unwrap();
            assert_eq!(bytes[5] as usize, 11 + offset);
            assert_eq!(Dialect::V2.decode(&bytes).unwrap(), message);
            bytes[4] = 1;
            assert!(Dialect::Legacy.decode(&bytes).is_err());
        }
    }

    #[test]
    fn prefetch_lead_round_trips_and_rejects_nonsense() {
        for lead in [None, Some(60), Some(MAX_PREFETCH_LEAD_SECS)] {
            let message = Message::PrefetchLead(lead);
            assert_eq!(
                decode_frame(&encode_frame(&message).unwrap()).unwrap(),
                message
            );
        }
        assert!(encode_frame(&Message::PrefetchLead(Some(0))).is_err());
        assert!(encode_frame(&Message::PrefetchLead(Some(MAX_PREFETCH_LEAD_SECS + 1))).is_err());
        assert!(Dialect::Legacy.encode(&Message::HostCaps(1)).is_err());
        assert!(
            Dialect::Legacy
                .encode(&Message::HostTicket("kinora1-x".into()))
                .is_err()
        );
        for bad in ["", "kinora1-\nx", &"k".repeat(MAX_PUSHED_TICKET + 1)] {
            assert!(
                encode_frame(&Message::HostTicket(bad.into())).is_err(),
                "{bad:.20}"
            );
        }
        let ok = Message::HostTicket("kinora1-abc".into());
        assert_eq!(decode_frame(&encode_frame(&ok).unwrap()).unwrap(), ok);
    }

    #[test]
    fn round_trips_every_playback_action() {
        for action in [
            PlaybackAction::Play,
            PlaybackAction::Pause,
            PlaybackAction::Seek(754_000_000),
            PlaybackAction::Skip(10_000_000),
        ] {
            let message = Message::PlaybackRequest(action);
            let frame = encode_frame(&message).unwrap();
            assert_eq!(decode_frame(&frame).unwrap(), message);
            assert!(Dialect::Legacy.encode(&message).is_err());
        }
    }

    #[test]
    fn rejects_malformed_frames() {
        let malformed: &[&[u8]] = &[
            &[0, 1, 0, 1],                                         // over the cap
            &[0, 0, 0, 2, 99, 10],                                 // unknown version
            &[0, 0, 0, 2, VERSION, 127],                           // unknown message
            &[0, 0, 0, 3, VERSION, 10, 0],                         // trailing data after Bye
            &[0, 0, 0, 4, VERSION, 8, 1, 255],                     // invalid UTF-8 in Chat
            &[0, 0, 0, 3, VERSION, 0x8a, 0],                       // noncanonical discriminant
            &[0, 0, 0, 8, VERSION, 8, 255, 255, 255, 255, 127, 0], // bogus string length
        ];
        for frame in malformed {
            assert!(decode_frame(frame).is_err(), "{frame:?}");
        }
        for range in [
            Range { offset: 0, len: 0 },
            Range {
                offset: 0,
                len: MAX_RANGE_LEN + 1,
            },
            Range {
                offset: u64::MAX,
                len: 1,
            },
        ] {
            assert!(encode_frame(&Message::Range(range)).is_err());
        }
        for action in [
            PlaybackAction::Seek(-1),
            PlaybackAction::Skip(MAX_SKIP_US + 1),
            PlaybackAction::Skip(-MAX_SKIP_US - 1),
        ] {
            assert!(encode_frame(&Message::PlaybackRequest(action)).is_err());
        }
        assert!(encode_frame(&Message::Chat("a".repeat(MAX_CHAT_BYTES + 1))).is_err());
        assert!(
            encode_frame(&Message::Sync(Sync {
                state: PlaybackState::Playing,
                pos_us: 0,
                rate: f64::NAN,
                host_time_us: 0,
                seq: 0,
            }))
            .is_err()
        );
    }

    #[test]
    fn random_payloads_only_decode_as_canonical_frames() {
        let mut seed = 493_247_u32;
        for len in (2..=256_u32).cycle().take(4096) {
            let mut frame = len.to_be_bytes().to_vec();
            frame.push(VERSION);
            for _ in 1..len {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                frame.push((seed >> 24) as u8);
            }
            if let Ok(message) = decode_frame(&frame) {
                assert_eq!(encode_frame(&message).unwrap(), frame);
            }
        }
    }
}
