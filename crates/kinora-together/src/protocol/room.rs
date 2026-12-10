//! Version 2 room, roster and participant messages.

use kinora_core::Micros;
use kinora_core::rt::consts::{MAX_NAME_CHARS, MAX_PARTICIPANTS};
use kinora_core::rt::{
    CamBudget, CamLimit, LinkStats, MediaState, ParticipantId, PeerPolicy, RoomPolicy, Tier,
};
use serde::{Deserialize, Serialize};

use super::{FileIdentity, ProtocolError, SocialMessage};

/// Public information a participant supplies when joining.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// Plain-text display name, sanitized on admission.
    pub name: String,
    /// RGB accent color.
    pub color: [u8; 3],
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            name: String::new(),
            color: [0x82, 0x8d, 0xd6],
        }
    }
}

impl Profile {
    pub(crate) fn sanitize(&mut self, fallback: &str) {
        let name: String = self
            .name
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_NAME_CHARS)
            .collect();
        self.name = name.trim().to_owned();
        if self.name.is_empty() {
            self.name = fallback.to_owned();
        }
    }
}

/// Version 2 join details. Unknown capability bits are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequestV2 {
    /// Guest's local copy, if any.
    pub local_file: Option<FileIdentity>,
    /// Guest's display profile.
    pub profile: Profile,
    /// Application release.
    pub client_version: String,
    /// Capability bitset.
    pub features: u64,
}

/// Why the host refused a join.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum JoinRejectReason {
    /// Host declined or did not answer the request.
    #[error("the host declined the join request")]
    Declined,
    /// Only recently admitted peers can rejoin.
    #[error("the room is locked")]
    Locked,
    /// The room has reached its participant limit.
    #[error("the room is full")]
    Full,
    /// The host removed this peer from the room.
    #[error("the host removed you from the room")]
    Kicked,
    /// The client cannot participate with its advertised capabilities.
    #[error("incompatible client")]
    Incompatible,
}

/// Why an established room connection closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClosedReason {
    /// Host ended the room.
    Ended,
    /// Host removed this peer.
    Kicked,
}

impl ClosedReason {
    pub(crate) fn code(self) -> u32 {
        match self {
            Self::Kicked => 2,
            Self::Ended => 3,
        }
    }
}

/// Movie delivery mode announced by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MovieStream {
    /// Original file ranges.
    Original,
    /// Host-encoded movie with the announced limits.
    Capped {
        /// Maximum output height.
        max_height: u16,
        /// Maximum output bitrate.
        max_kbps: u32,
    },
}

/// Directional camera ceilings, sent separately from the V2 roster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CameraLimits {
    /// Participant whose link is described.
    pub id: ParticipantId,
    /// Ceiling on the cameras received by this participant.
    pub download: CamLimit,
    /// Ceiling on the camera sent by this participant.
    pub upload: CamLimit,
}

pub(crate) const CAMERA_BUDGET_FEATURE: u64 = 1 << 1;
/// The guest can send [`PlaybackAction`] requests. The host's side of the negotiation is
/// `RoomState::anyone_controls`, which no older host ever sets.
pub(crate) const PLAYBACK_CONTROL_FEATURE: u64 = 1 << 2;

/// The guest can send [`Message::PrefetchLead`] and the host answers with
/// [`Message::HostCaps`] carrying this bit when it honours it.
pub(crate) const PREFETCH_FEATURE: u64 = 1 << 3;

/// The guest accepts [`Message::HostTicket`] pushes and the host answers with
/// [`Message::HostCaps`] carrying this bit. A host never pushes a ticket to a guest that did not
/// advertise it, so older guests never see the message.
pub(crate) const TICKET_FEATURE: u64 = 1 << 4;

/// QUIC close code a host uses when it moves to a new endpoint (same node id) and wants guests to
/// reconnect at once. The close reason bytes carry the new ticket. Guests that predate the
/// reconnect feature see an unknown code and treat it as a plain disconnect.
pub(crate) const MOVED_CLOSE_CODE: u32 = 7;

/// Longest ticket a host may push (guests also decode it, which bounds it further).
pub(crate) const MAX_PUSHED_TICKET: usize = 2048;

/// Longest prefetch lead a guest may request (one week); longer means unlimited.
pub const MAX_PREFETCH_LEAD_SECS: u32 = 7 * 24 * 3600;

/// Longest relative skip a guest may request (one hour either way).
pub const MAX_SKIP_US: Micros = 3_600_000_000;

/// A playback change a guest asks the host to make while the room allows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackAction {
    /// Resume playback.
    Play,
    /// Pause playback.
    Pause,
    /// Jump to an absolute media position (the seek bar).
    Seek(Micros),
    /// Move the host's own position by this many microseconds (skip buttons and keys). It is
    /// relative to the host so quick presses and several guests add up.
    Skip(Micros),
}

impl PlaybackAction {
    pub(crate) fn validate(&self) -> Result<(), ProtocolError> {
        match *self {
            Self::Play | Self::Pause => Ok(()),
            Self::Seek(pos) if pos >= 0 => Ok(()),
            Self::Skip(delta) if (-MAX_SKIP_US..=MAX_SKIP_US).contains(&delta) => Ok(()),
            Self::Seek(_) => Err(ProtocolError::Invalid("seek position")),
            Self::Skip(_) => Err(ProtocolError::Invalid("skip distance")),
        }
    }
}

/// Host room policy and its monotonic revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomState {
    /// Increases for each room-policy change.
    pub epoch: u64,
    /// Policy for guests.
    pub policy: RoomPolicy,
    /// Effective camera budget for guests before individual overrides.
    pub cam_budget: CamBudget,
    /// Current movie delivery mode.
    pub movie_stream: MovieStream,
    /// Whether guests may control playback.
    pub anyone_controls: bool,
}

/// A viewer's requested quality and the effective host ceiling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewerQuality {
    /// Viewer preference.
    pub choice: Tier,
    /// Lowest applicable host ceiling, using Original for uncapped.
    pub cap: Tier,
}

impl ViewerQuality {
    /// The selection given to the movie layer. Auto still observes the cap.
    pub fn selection(self) -> Tier {
        match self.choice {
            Tier::Auto => Tier::Auto,
            choice => choice.min(self.cap),
        }
    }
}

/// Current participant state for the roster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Participant {
    /// Host-assigned ID. Zero identifies the host.
    pub id: ParticipantId,
    /// Sanitized display profile.
    pub profile: Profile,
    /// Media status after policy has been applied.
    pub media: MediaState,
    /// Connection health reported by the host.
    pub route_quality: LinkStats,
    /// Older Kinora release with movie, sync and chat only.
    pub legacy: bool,
    /// Movie choice and effective ceiling.
    pub quality: ViewerQuality,
    /// Effective per-participant override, if set.
    pub policy: Option<PeerPolicy>,
}

/// Initial room state sent during the v2 handshake.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    /// The guest's assigned ID.
    pub participant_id: ParticipantId,
    /// Current room state.
    pub room: RoomState,
    /// Initial roster, including the guest and host.
    pub roster: Vec<Participant>,
}

/// Incremental roster changes over the reliable control stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RosterDelta {
    /// A participant joined.
    Joined(Participant),
    /// A participant disconnected.
    Left(ParticipantId),
    /// Participant state changed.
    Updated(Participant),
}

/// Chat or reaction with the room-local author assigned by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthoredSocial {
    /// The authenticated sender's participant ID.
    pub author: ParticipantId,
    /// The message.
    pub message: SocialMessage,
}

impl Participant {
    pub(super) fn validate(&self) -> Result<(), ProtocolError> {
        let mut sanitized = self.profile.clone();
        sanitized.sanitize("Guest");
        if self.profile != sanitized || self.policy.is_some_and(|policy| policy.id != self.id) {
            return Err(ProtocolError::Invalid("participant profile or policy"));
        }
        if !(0.0..=1.0).contains(&self.route_quality.loss) {
            return Err(ProtocolError::Invalid("route loss"));
        }
        Ok(())
    }
}

impl Welcome {
    pub(super) fn validate(&self) -> Result<(), ProtocolError> {
        if self.participant_id.is_host() || self.roster.len() > MAX_PARTICIPANTS {
            return Err(ProtocolError::Invalid("initial roster"));
        }
        let mut ids = [false; 256];
        for p in &self.roster {
            p.validate()?;
            if std::mem::replace(&mut ids[usize::from(p.id.0)], true) {
                return Err(ProtocolError::Invalid("duplicate participant"));
            }
        }
        if !ids[0] || !ids[usize::from(self.participant_id.0)] {
            return Err(ProtocolError::Invalid("missing participant"));
        }
        Ok(())
    }
}
