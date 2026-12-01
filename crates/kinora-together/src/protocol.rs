//! Version 1 wire types and bounded postcard framing.

use std::io;

use kinora_core::{Micros, PlaybackState};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ALPN: &[u8] = b"kinora/together/1";
pub const VERSION: u8 = 1;
/// Maximum encoded payload size, excluding the four-byte prefix.
pub const MAX_FRAME_SIZE: usize = 64 * 1024;
pub const MAX_RANGE_LEN: u32 = 4 * 1024 * 1024;
pub const MAX_FILE_NAME_BYTES: usize = 1024;
const MAX_CHAT_BYTES: usize = 4096;
const MAX_REACTION_BYTES: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid frame length")]
    FrameSize,
    #[error("unsupported protocol version {0}")]
    Version(u8),
    #[error("invalid postcard payload")]
    Encoding,
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("unexpected {0}")]
    Unexpected(&'static str),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub size: u64,
    pub fingerprint: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
    pub duration_us: Micros,
    pub fingerprint: [u8; 32],
}

impl FileMeta {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoinMode {
    Stream,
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

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sync {
    #[serde(with = "WirePlaybackState")]
    pub state: PlaybackState,
    pub pos_us: Micros,
    pub rate: f64,
    pub host_time_us: Micros,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SocialMessage {
    Chat(String),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub offset: u64,
    pub len: u32,
}

impl Range {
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
    Hello {
        file_meta: FileMeta,
    },
    JoinRequest {
        local_file: Option<FileIdentity>,
    },
    JoinAccept {
        mode: JoinMode,
    },
    JoinReject,
    Sync(Sync),
    Ping {
        guest_send_us: Micros,
    },
    Pong {
        guest_send_us: Micros,
        host_recv_us: Micros,
        host_send_us: Micros,
    },
    Chat(String),
    Reaction(String),
    Bye,
    Range(Range),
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
            Self::Range(range) => range.end().map(|_| ()),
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

/// Encode a frame, including its big-endian length prefix.
pub fn encode_frame(message: &Message) -> Result<Vec<u8>, ProtocolError> {
    message.validate()?;
    let payload = postcard::to_stdvec(message).map_err(|_| ProtocolError::Encoding)?;
    let len = 1 + payload.len();
    check_len(len)?;
    let mut frame = Vec::with_capacity(4 + len);
    frame.extend_from_slice(&(len as u32).to_be_bytes());
    frame.push(VERSION);
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decode exactly one frame, rejecting trailing bytes and noncanonical encodings.
pub fn decode_frame(frame: &[u8]) -> Result<Message, ProtocolError> {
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
    if version != VERSION {
        return Err(ProtocolError::Version(version));
    }
    let message = postcard::from_bytes(&frame[5..]).map_err(|_| ProtocolError::Encoding)?;
    if encode_frame(&message)? != frame {
        return Err(ProtocolError::Encoding);
    }
    Ok(message)
}

fn check_len(len: usize) -> Result<(), ProtocolError> {
    if !(2..=MAX_FRAME_SIZE).contains(&len) {
        return Err(ProtocolError::FrameSize);
    }
    Ok(())
}

/// Read one complete frame. If interrupted after reading starts, discard the stream.
pub async fn read_frame(stream: &mut (impl AsyncRead + Unpin)) -> Result<Message, ProtocolError> {
    let mut prefix = [0; 4];
    stream.read_exact(&mut prefix).await?;
    let len = u32::from_be_bytes(prefix) as usize;
    check_len(len)?;
    let mut frame = vec![0; 4 + len];
    frame[..4].copy_from_slice(&prefix);
    stream.read_exact(&mut frame[4..]).await?;
    decode_frame(&frame)
}

/// Write one complete frame. If interrupted after writing starts, discard the stream.
pub async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    message: &Message,
) -> Result<(), ProtocolError> {
    stream.write_all(&encode_frame(message)?).await?;
    Ok(())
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
