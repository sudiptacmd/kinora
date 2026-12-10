//! Watch Together room model: who is in the room, chat, reactions and the rules that turn host
//! updates into player commands. Pure data and logic, no network and no UI, so it is unit tested.

use std::time::{Duration, Instant};

use kinora_core::{Command, Micros};
use kinora_together::SyncAction;

/// Longest chat message the composer accepts, in characters.
pub const CHAT_MAX: usize = 500;
/// Chat history kept in memory (nothing is written to disk).
const CHAT_KEEP: usize = 200;
/// How long a reaction floats over the video.
pub const REACTION_LIFE: Duration = Duration::from_millis(3600);
/// The reaction palette offered by the panel.
pub const REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "😮", "👏", "🔥"];
/// Host: a position this far from the extrapolated one counts as a seek.
const JUMP: Micros = 750_000;
/// Guest: ignore host updates this long after a hard seek so a slow seek is not repeated.
pub const SEEK_COOLDOWN: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    /// Binding the endpoint and fingerprinting the file.
    Starting,
    Hosting,
    /// Connected to the host's ticket, waiting for approval.
    Joining,
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Guest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub id: String,
    pub label: String,
    pub role: Role,
    pub you: bool,
    pub sync_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinPrompt {
    pub id: String,
    pub short: String,
    /// The name this guest will have in the room ("Guest 2"). Never the raw network id.
    pub label: String,
    /// The guest already has the file.
    pub sync_only: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatLine {
    pub who: String,
    pub you: bool,
    pub text: String,
    pub at: Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Floating {
    pub emoji: String,
    pub born: Instant,
    /// Horizontal lane, 0.0 to 1.0.
    pub lane: f32,
}

/// Connection health shown to a guest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quality {
    pub direct: Option<bool>,
    /// Direct, or through which relay.
    pub path: kinora_core::rt::LinkPath,
    pub rtt_ms: Option<u32>,
    pub buffered_bytes: u64,
    /// Current upload and download speed and recent packet loss of the connection.
    pub link: kinora_core::rt::LinkRates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatError {
    Empty,
    TooLong,
}

/// The host's short room code, shown next to the full ticket.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum CodeView {
    /// No code service: only the full ticket exists.
    #[default]
    Off,
    /// Being published.
    Pending,
    /// Ready to share, in the display form `ABCD-1234`.
    Ready(String),
    /// The service could not be reached.
    Failed,
}

#[derive(Debug, Default)]
pub struct Room {
    pub phase: Phase,
    /// Host only: the share code. Never logged in release builds.
    pub ticket: Option<String>,
    /// Host only: the 8-digit room code, when a code service is configured.
    pub code: CodeView,
    pub file_name: String,
    /// Remote participants (guests, for the host; the host, for a guest).
    pub people: Vec<Person>,
    pub prompts: Vec<JoinPrompt>,
    pub chat: Vec<ChatLine>,
    pub reactions: Vec<Floating>,
    /// Guest only: playing a local copy and only exchanging playback state.
    pub sync_only: bool,
    pub quality: Option<Quality>,
    /// A warning about bandwidth, if any.
    pub warning: Option<String>,
    /// Guest only: playback currently matches the host.
    pub in_sync: bool,
    /// Guest only: the connection dropped and is being re-established.
    pub reconnecting: bool,
    /// Guest only: fetching ahead was cut short because the disk is nearly full.
    pub disk_limited: bool,
    /// Host only: the network mode and relay now in force (`None` on loopback, where they are fixed).
    pub net: Option<(kinora_together::NetworkMode, kinora_together::RelayChoice)>,
    /// Host only: a network switch is being applied.
    pub net_busy: bool,
    seq: u32,
    /// Stable "Guest N" numbers by peer id for this session.
    ordinals: std::collections::HashMap<String, u32>,
}

/// The first `CHAT_MAX` characters of `text`.
pub fn cap_chat(text: &str) -> String {
    text.chars().take(CHAT_MAX).collect()
}

/// Two-letter avatar text for a name.
pub fn initials(name: &str) -> String {
    let letters: String = name
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    if letters.is_empty() {
        "?".into()
    } else {
        letters
    }
}

/// Short label for a remote peer.
pub fn guest_label(n: u32) -> String {
    format!("Guest {n}")
}

/// Elapsed time as "now", "3m", "2h".
pub fn ago(at: Instant, now: Instant) -> String {
    let secs = now.saturating_duration_since(at).as_secs();
    match secs {
        0..=9 => "now".into(),
        10..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h", secs / 3600),
    }
}

impl Room {
    pub fn active(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn hosting(&self) -> bool {
        self.phase == Phase::Hosting
    }

    pub fn guest(&self) -> bool {
        self.phase == Phase::Guest
    }

    /// Guests follow the host: their own transport controls are disabled.
    pub fn view_only(&self) -> bool {
        self.phase == Phase::Guest
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn begin_start(&mut self) {
        self.reset();
        self.phase = Phase::Starting;
    }

    pub fn begin_join(&mut self) {
        self.reset();
        self.phase = Phase::Joining;
    }

    pub fn started(&mut self, ticket: String, file_name: String) {
        self.phase = Phase::Hosting;
        self.ticket = Some(ticket);
        self.file_name = file_name;
    }

    pub fn joined(&mut self, file_name: String, sync_only: bool, host_id: String) {
        self.phase = Phase::Guest;
        self.file_name = file_name;
        self.sync_only = sync_only;
        self.in_sync = false;
        self.people = vec![Person {
            id: host_id,
            label: "Host".into(),
            role: Role::Host,
            you: false,
            sync_only: false,
        }];
    }

    /// A guest asks to join. A repeated request from the same peer replaces the old prompt.
    pub fn request(&mut self, id: String, short: String, sync_only: bool) {
        self.prompts.retain(|p| p.id != id);
        let label = guest_label(self.ordinal(&id));
        self.prompts.push(JoinPrompt {
            id,
            short,
            label,
            sync_only,
        });
    }

    /// "Guest N" number for a peer: assigned in order of first contact, kept for the session.
    fn ordinal(&mut self, id: &str) -> u32 {
        let next = self.ordinals.len() as u32 + 1;
        *self.ordinals.entry(id.to_owned()).or_insert(next)
    }

    /// Dismiss a prompt (answered, or the guest went away). Returns it if it existed.
    pub fn take_prompt(&mut self, id: &str) -> Option<JoinPrompt> {
        let at = self.prompts.iter().position(|p| p.id == id)?;
        Some(self.prompts.remove(at))
    }

    pub fn guest_in(&mut self, id: String, _short: &str, sync_only: bool) {
        self.take_prompt(&id);
        self.people.retain(|p| p.id != id);
        let label = guest_label(self.ordinal(&id));
        self.people.push(Person {
            label,
            id,
            role: Role::Guest,
            you: false,
            sync_only,
        });
    }

    /// Returns the label of the guest that left.
    pub fn guest_out(&mut self, id: &str) -> Option<String> {
        self.take_prompt(id);
        let at = self.people.iter().position(|p| p.id == id)?;
        Some(self.people.remove(at).label)
    }

    pub fn label_of(&self, id: &str, _short: &str) -> String {
        self.people.iter().find(|p| p.id == id).map_or_else(
            || {
                self.ordinals
                    .get(id)
                    .map_or_else(|| "Guest".to_owned(), |n| guest_label(*n))
            },
            |p| p.label.clone(),
        )
    }

    /// Validate outgoing chat text. Returns the trimmed text to send.
    pub fn compose(text: &str) -> Result<String, ChatError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ChatError::Empty);
        }
        if text.chars().count() > CHAT_MAX {
            return Err(ChatError::TooLong);
        }
        Ok(text.to_owned())
    }

    pub fn push_chat(&mut self, who: impl Into<String>, you: bool, text: String, now: Instant) {
        self.chat.push(ChatLine {
            who: who.into(),
            you,
            text,
            at: now,
        });
        let extra = self.chat.len().saturating_sub(CHAT_KEEP);
        if extra > 0 {
            self.chat.drain(..extra);
        }
    }

    pub fn add_reaction(&mut self, emoji: String, now: Instant) {
        self.seq = self.seq.wrapping_add(1);
        // A cheap deterministic spread across the video width.
        let lane = f32::from(u8::try_from(self.seq.wrapping_mul(97) % 100).unwrap_or(0)) / 100.0;
        self.reactions.push(Floating {
            emoji,
            born: now,
            lane,
        });
        let extra = self.reactions.len().saturating_sub(24);
        if extra > 0 {
            self.reactions.drain(..extra);
        }
    }

    /// Drop expired reactions. True if any are still floating (the UI keeps animating).
    pub fn prune(&mut self, now: Instant) -> bool {
        self.reactions
            .retain(|r| now.saturating_duration_since(r.born) < REACTION_LIFE);
        !self.reactions.is_empty()
    }
}

/// What a batch of sync actions means for the local player.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Translation {
    pub commands: Vec<Command>,
    /// Position of a hard seek, if one was requested.
    pub seek_to: Option<Micros>,
    /// The playback rate the player now runs at (including temporary nudges).
    pub rate: f64,
    /// The host's real rate if the actions restored or changed it.
    pub host_rate: Option<f64>,
}

/// Turn the controller's corrections into engine commands, in order.
pub fn translate(actions: &[SyncAction], current_rate: f64) -> Translation {
    let mut out = Translation {
        rate: current_rate,
        ..Translation::default()
    };
    for action in actions {
        match *action {
            SyncAction::HardSeek(to) => {
                out.seek_to = Some(to);
                out.commands.push(Command::Seek { to, exact: true });
            }
            SyncAction::NudgeRate(rate) => {
                out.rate = rate;
                out.commands.push(Command::SetRate(rate));
            }
            SyncAction::SetRate(rate) => {
                out.rate = rate;
                out.host_rate = Some(rate);
                out.commands.push(Command::SetRate(rate));
            }
            SyncAction::MirrorPlayback { playing } => {
                out.commands.push(if playing {
                    Command::Play
                } else {
                    Command::Pause
                });
            }
        }
    }
    out
}

/// Decides when the host publishes its state: on play/pause/rate changes and seeks (detected as a
/// position that does not match the extrapolated one); the one-second heartbeat is separate.
#[derive(Debug, Default)]
pub struct HostSync {
    last: Option<Sent>,
}

#[derive(Debug, Clone, Copy)]
struct Sent {
    pos: Micros,
    at: Instant,
    playing: bool,
    rate: f64,
}

impl HostSync {
    pub fn reset(&mut self) {
        self.last = None;
    }

    pub fn record(&mut self, pos: Micros, playing: bool, rate: f64, now: Instant) {
        self.last = Some(Sent {
            pos,
            at: now,
            playing,
            rate,
        });
    }

    pub fn changed(&self, pos: Micros, playing: bool, rate: f64, now: Instant) -> bool {
        let Some(last) = self.last else { return true };
        if last.playing != playing || (last.rate - rate).abs() > 1e-6 {
            return true;
        }
        let elapsed = now.saturating_duration_since(last.at).as_micros() as f64;
        let expected = last.pos
            + if playing {
                (elapsed * rate) as Micros
            } else {
                0
            };
        (pos - expected).abs() > JUMP
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64, base: Instant) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn host_lifecycle() {
        let mut room = Room::default();
        assert!(!room.active());
        room.begin_start();
        assert_eq!(room.phase, Phase::Starting);
        assert!(room.active() && !room.hosting());
        room.started("kinora1-abc".into(), "movie.mkv".into());
        assert!(room.hosting() && !room.view_only());
        assert_eq!(room.ticket.as_deref(), Some("kinora1-abc"));
        assert_eq!(room.code, CodeView::Off);

        room.request("peer-a".into(), "aaaaa11111".into(), false);
        room.request("peer-a".into(), "aaaaa11111".into(), true);
        assert_eq!(
            room.prompts.len(),
            1,
            "a repeated request replaces the prompt"
        );
        assert!(room.prompts[0].sync_only);

        room.guest_in("peer-a".into(), "aaaaa11111", true);
        assert!(room.prompts.is_empty());
        assert_eq!(room.people.len(), 1);
        assert_eq!(room.people[0].label, "Guest 1");

        // Cancelled prompts disappear, unknown ones are ignored.
        room.request("peer-b".into(), "bbbbb".into(), false);
        assert!(room.take_prompt("peer-b").is_some());
        assert!(room.take_prompt("peer-b").is_none());

        assert_eq!(room.guest_out("peer-a").as_deref(), Some("Guest 1"));
        assert!(room.people.is_empty());
        room.reset();
        assert_eq!(room.phase, Phase::Idle);
        assert!(room.ticket.is_none());
    }

    #[test]
    fn guest_lifecycle() {
        let mut room = Room::default();
        room.begin_join();
        assert_eq!(room.phase, Phase::Joining);
        assert!(!room.view_only());
        room.joined("movie.mkv".into(), false, "host".into());
        assert!(room.guest() && room.view_only());
        assert_eq!(room.people[0].role, Role::Host);
        room.reset();
        assert!(!room.view_only());
    }

    #[test]
    fn chat_is_capped_at_500_characters() {
        let long: String = "é".repeat(CHAT_MAX + 40);
        assert_eq!(cap_chat(&long).chars().count(), CHAT_MAX);
        assert_eq!(
            Room::compose(&"a".repeat(CHAT_MAX)).map(|t| t.len()),
            Ok(CHAT_MAX)
        );
        assert_eq!(
            Room::compose(&"a".repeat(CHAT_MAX + 1)),
            Err(ChatError::TooLong)
        );
        assert_eq!(Room::compose("   \n "), Err(ChatError::Empty));
        assert_eq!(Room::compose("  hi  "), Ok("hi".into()));
    }

    #[test]
    fn chat_history_is_bounded() {
        let mut room = Room::default();
        let now = Instant::now();
        for i in 0..(CHAT_KEEP + 25) {
            room.push_chat("x", false, i.to_string(), now);
        }
        assert_eq!(room.chat.len(), CHAT_KEEP);
        assert_eq!(room.chat[0].text, "25");
    }

    #[test]
    fn reactions_expire() {
        let mut room = Room::default();
        let now = Instant::now();
        room.add_reaction("🔥".into(), now);
        room.add_reaction("👍".into(), at(2, now));
        assert!(room.prune(at(3, now)));
        assert_eq!(room.reactions.len(), 2);
        assert!(room.prune(at(4, now)));
        assert_eq!(
            room.reactions.len(),
            1,
            "the first one is older than its lifetime"
        );
        assert!(!room.prune(at(10, now)));
        assert!(room.reactions.iter().all(|r| (0.0..=1.0).contains(&r.lane)));
    }

    #[test]
    fn sync_actions_become_commands_in_order() {
        let actions = [
            SyncAction::HardSeek(42_000_000),
            SyncAction::SetRate(1.5),
            SyncAction::MirrorPlayback { playing: true },
        ];
        let t = translate(&actions, 1.0);
        assert_eq!(
            t.commands,
            vec![
                Command::Seek {
                    to: 42_000_000,
                    exact: true
                },
                Command::SetRate(1.5),
                Command::Play
            ]
        );
        assert_eq!(t.seek_to, Some(42_000_000));
        assert_eq!(t.rate, 1.5);
        assert_eq!(t.host_rate, Some(1.5));

        let t = translate(&[SyncAction::NudgeRate(1.03)], 1.0);
        assert_eq!(t.commands, vec![Command::SetRate(1.03)]);
        assert_eq!((t.rate, t.host_rate, t.seek_to), (1.03, None, None));

        let t = translate(&[SyncAction::MirrorPlayback { playing: false }], 2.0);
        assert_eq!(t.commands, vec![Command::Pause]);
        assert_eq!(t.rate, 2.0);

        assert!(translate(&[], 1.0).commands.is_empty());
    }

    #[test]
    fn host_publishes_on_changes_only() {
        let base = Instant::now();
        let mut sync = HostSync::default();
        assert!(
            sync.changed(0, true, 1.0, base),
            "the first state is always published"
        );
        sync.record(0, true, 1.0, base);
        // Steady playback matches the extrapolated position.
        assert!(!sync.changed(2_000_000, true, 1.0, at(2, base)));
        // Pause, resume and rate changes publish immediately.
        assert!(sync.changed(2_000_000, false, 1.0, at(2, base)));
        assert!(sync.changed(2_000_000, true, 1.25, at(2, base)));
        // A seek is a jump away from the extrapolated position.
        assert!(sync.changed(60_000_000, true, 1.0, at(2, base)));
        assert!(sync.changed(0, true, 1.0, at(5, base)));
        // While paused the position must stay put.
        sync.record(5_000_000, false, 1.0, base);
        assert!(!sync.changed(5_000_000, false, 1.0, at(30, base)));
        assert!(sync.changed(9_000_000, false, 1.0, at(30, base)));
        sync.reset();
        assert!(sync.changed(0, false, 1.0, base));
    }

    #[test]
    fn small_helpers() {
        assert_eq!(initials("Guest 1"), "GU");
        assert_eq!(initials("  "), "?");
        let now = Instant::now();
        assert_eq!(ago(now, now), "now");
        assert_eq!(ago(now, at(90, now)), "1m");
        assert_eq!(ago(now, at(7300, now)), "2h");
    }
}
