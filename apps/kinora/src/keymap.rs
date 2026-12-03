//! Keyboard shortcuts as data: every action, its default bindings, user overrides and lookup.
//!
//! Bindings are stored as [`Combo`]s and written to `config.toml` as human-readable strings
//! (`"Primary+Shift+S"`, `"PageUp"`, `"["`). `Primary` is Cmd on macOS and Ctrl elsewhere, the
//! same modifier iced reports as `Modifiers::command()`.
//!
//! Actions live in a [`Scope`]: the same key may mean different things in the player and in the
//! photo viewer, but two actions whose scopes overlap (equal, or either is global) cannot share a
//! binding.

use std::collections::BTreeMap;

use iced::keyboard::{Key, Modifiers, key::Named};

/// Where an action is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    /// Home, player and photo viewer.
    Global,
    Player,
    Photo,
    /// Only ever the active view, never an action's scope: Home has just the global actions.
    Home,
}

impl Scope {
    pub fn overlaps(self, other: Scope) -> bool {
        self == other || self == Scope::Global || other == Scope::Global
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Playback,
    Audio,
    Subtitles,
    Navigation,
    Window,
    Photos,
    WatchTogether,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Playback,
        Category::Audio,
        Category::Subtitles,
        Category::Navigation,
        Category::Window,
        Category::Photos,
        Category::WatchTogether,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Playback => "Playback",
            Category::Audio => "Audio",
            Category::Subtitles => "Subtitles",
            Category::Navigation => "Navigation",
            Category::Window => "Window",
            Category::Photos => "Photos",
            Category::WatchTogether => "Watch Together",
        }
    }
}

macro_rules! actions {
    ($( $variant:ident, $id:literal, $label:literal, $cat:ident, $scope:ident, [$($default:literal),*]; )*) => {
        /// Everything a shortcut can do. The declaration order is the order shown in Settings.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Action { $($variant),* }

        impl Action {
            pub const ALL: &'static [Action] = &[$(Action::$variant),*];

            /// Stable id used in `config.toml`.
            pub fn id(self) -> &'static str {
                match self { $(Action::$variant => $id),* }
            }

            pub fn label(self) -> &'static str {
                match self { $(Action::$variant => $label),* }
            }

            pub fn category(self) -> Category {
                match self { $(Action::$variant => Category::$cat),* }
            }

            pub fn scope(self) -> Scope {
                match self { $(Action::$variant => Scope::$scope),* }
            }

            /// Default bindings in canonical text form.
            pub fn defaults(self) -> &'static [&'static str] {
                match self { $(Action::$variant => &[$($default),*]),* }
            }
        }
    };
}

actions! {
    // Playback
    PlayPause, "player.play_pause", "Play or pause", Playback, Player, ["Space"];
    SeekBack, "player.seek_back", "Seek back 5 seconds", Playback, Player, ["Left"];
    SeekForward, "player.seek_forward", "Seek forward 5 seconds", Playback, Player, ["Right"];
    SeekBackLarge, "player.seek_back_large", "Seek back 60 seconds", Playback, Player, ["Shift+Left"];
    SeekForwardLarge, "player.seek_forward_large", "Seek forward 60 seconds", Playback, Player, ["Shift+Right"];
    FrameBack, "player.frame_back", "Step one frame back", Playback, Player, [","];
    FrameForward, "player.frame_forward", "Step one frame forward", Playback, Player, ["."];
    SpeedDown, "player.speed_down", "Slower by 0.1x", Playback, Player, ["["];
    SpeedUp, "player.speed_up", "Faster by 0.1x", Playback, Player, ["]"];
    SpeedReset, "player.speed_reset", "Reset speed to 1x", Playback, Player, ["\\"];
    AbLoop, "player.ab_loop", "A-B loop: set start, set end, clear", Playback, Player, ["L"];
    Screenshot, "player.screenshot", "Save a screenshot", Playback, Player, ["S"];
    // Audio
    VolumeUp, "global.volume_up", "Volume up", Audio, Global, ["Up"];
    VolumeDown, "global.volume_down", "Volume down", Audio, Global, ["Down"];
    Mute, "global.mute", "Mute", Audio, Global, ["M"];
    AudioDelayDown, "player.audio_delay_down", "Audio delay -50 ms", Audio, Player, ["-"];
    AudioDelayUp, "player.audio_delay_up", "Audio delay +50 ms", Audio, Player, ["=", "+"];
    AudioTrackNext, "player.audio_track_next", "Cycle audio tracks", Audio, Player, ["B"];
    // Subtitles
    SubDelayDown, "player.sub_delay_down", "Subtitle delay -100 ms", Subtitles, Player, ["Z"];
    SubDelayUp, "player.sub_delay_up", "Subtitle delay +100 ms", Subtitles, Player, ["X"];
    SubTrackNext, "player.sub_track_next", "Cycle subtitle tracks", Subtitles, Player, ["V"];
    // Navigation
    Next, "player.next", "Next item in the playlist", Navigation, Player, ["N", "PageDown"];
    Prev, "player.prev", "Previous item in the playlist", Navigation, Player, ["P", "PageUp"];
    ChapterNext, "player.chapter_next", "Next chapter", Navigation, Player, ["Primary+Right", "Shift+PageDown"];
    ChapterPrev, "player.chapter_prev", "Previous chapter", Navigation, Player, ["Primary+Left", "Shift+PageUp"];
    OpenFile, "global.open_file", "Open a file", Navigation, Global, [];
    OpenUrl, "global.open_url", "Open a network URL", Navigation, Global, ["Primary+U"];
    // Window
    Fullscreen, "global.fullscreen", "Full screen", Window, Global, ["F"];
    AlwaysOnTop, "global.always_on_top", "Always on top", Window, Global, ["Primary+T"];
    Back, "global.back", "Close the open panel or exit full screen", Window, Global, ["Escape"];
    OpenSettings, "global.settings", "Open or close settings", Window, Global, [];
    CycleLayout, "global.cycle_layout", "Cycle layouts", Window, Global, ["Primary+L"];
    // Photos
    PhotoSlideshow, "photo.slideshow", "Start or stop the slideshow", Photos, Photo, ["Space"];
    PhotoTrash, "photo.trash", "Move to Trash", Photos, Photo, ["Delete"];
    PhotoNext, "photo.next", "Next photo", Photos, Photo, ["Right", "PageDown", "N"];
    PhotoPrev, "photo.prev", "Previous photo", Photos, Photo, ["Left", "PageUp", "P"];
    PhotoFirst, "photo.first", "First photo", Photos, Photo, ["Home"];
    PhotoLast, "photo.last", "Last photo", Photos, Photo, ["End"];
    PhotoFit, "photo.fit", "Fit to window", Photos, Photo, ["0"];
    PhotoActual, "photo.actual", "Actual size (100%)", Photos, Photo, ["1"];
    PhotoCycleZoom, "photo.cycle_zoom", "Cycle fit, fill and 100%", Photos, Photo, ["Z"];
    PhotoZoomIn, "photo.zoom_in", "Zoom in", Photos, Photo, ["=", "+"];
    PhotoZoomOut, "photo.zoom_out", "Zoom out", Photos, Photo, ["-"];
    PhotoRotateCw, "photo.rotate_cw", "Rotate right", Photos, Photo, ["R"];
    PhotoRotateCcw, "photo.rotate_ccw", "Rotate left", Photos, Photo, ["Shift+R"];
    PhotoInfo, "photo.info", "Show or hide photo info", Photos, Photo, ["I"];
    PhotoCopy, "photo.copy", "Copy the image", Photos, Photo, ["Primary+C"];
    // Watch Together
    ToggleTogether, "global.together", "Open or close Watch Together", WatchTogether, Global, [];
    // Watch Together v2 (0.2). Reserved ids and defaults; see `Action::hidden`.
    TogetherMic, "together.toggle_mic", "Mute or unmute your microphone", WatchTogether, Global, ["Shift+M"];
    TogetherCam, "together.toggle_cam", "Turn your camera on or off", WatchTogether, Global, ["Shift+C"];
    TogetherPushToTalk, "together.push_to_talk", "Push to talk (hold)", WatchTogether, Global, ["T"];
    TogetherTiles, "together.toggle_tiles", "Show or hide video tiles", WatchTogether, Global, ["H"];
    TogetherArrange, "together.arrange_tiles", "Arrange video tiles", WatchTogether, Global, ["Shift+H"];
    TogetherMuteAll, "together.mute_all", "Mute everyone", WatchTogether, Global, ["Shift+D"];
    TogetherPanel, "together.toggle_panel", "Show or hide the Watch Together panel", WatchTogether, Global, ["W"];
    TogetherNextTile, "together.next_tile", "Select the next video tile (Alt+arrows move it)", WatchTogether, Global, ["Shift+T"];
}

/// Set to true when the Watch Together v2 shortcuts are wired up.
pub const TOGETHER_V2_READY: bool = true;

impl Action {
    fn index(self) -> usize {
        self as usize
    }

    /// Watch Together v2 actions exist in the keymap (ids and defaults are fixed) but do nothing
    /// and stay out of the editor, lookups and conflict checks until the feature ships in 0.2.
    /// Flip [`TOGETHER_V2_READY`] then and handle the actions in `App::key`.
    pub fn hidden(self) -> bool {
        !TOGETHER_V2_READY
            && matches!(
                self,
                Action::TogetherMic
                    | Action::TogetherCam
                    | Action::TogetherPushToTalk
                    | Action::TogetherTiles
                    | Action::TogetherArrange
                    | Action::TogetherMuteAll
                    | Action::TogetherPanel
                    | Action::TogetherNextTile
            )
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.iter().copied().find(|a| a.id() == id)
    }
}

/// A physical key without modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyName {
    /// A printable key, lowercased.
    Char(char),
    Space,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    Insert,
    Enter,
    Backspace,
    Tab,
    Escape,
    F(u8),
}

impl KeyName {
    pub fn from_iced(key: &Key) -> Option<KeyName> {
        match key.as_ref() {
            Key::Character(s) => {
                let mut chars = s.chars();
                let c = chars.next()?;
                if chars.next().is_some() || c.is_control() || c.is_whitespace() {
                    return None;
                }
                Some(KeyName::Char(c.to_lowercase().next().unwrap_or(c)))
            }
            Key::Named(named) => Some(match named {
                Named::Space => KeyName::Space,
                Named::ArrowLeft => KeyName::Left,
                Named::ArrowRight => KeyName::Right,
                Named::ArrowUp => KeyName::Up,
                Named::ArrowDown => KeyName::Down,
                Named::PageUp => KeyName::PageUp,
                Named::PageDown => KeyName::PageDown,
                Named::Home => KeyName::Home,
                Named::End => KeyName::End,
                Named::Delete => KeyName::Delete,
                Named::Insert => KeyName::Insert,
                Named::Enter => KeyName::Enter,
                Named::Backspace => KeyName::Backspace,
                Named::Tab => KeyName::Tab,
                Named::Escape => KeyName::Escape,
                Named::F1 => KeyName::F(1),
                Named::F2 => KeyName::F(2),
                Named::F3 => KeyName::F(3),
                Named::F4 => KeyName::F(4),
                Named::F5 => KeyName::F(5),
                Named::F6 => KeyName::F(6),
                Named::F7 => KeyName::F(7),
                Named::F8 => KeyName::F(8),
                Named::F9 => KeyName::F(9),
                Named::F10 => KeyName::F(10),
                Named::F11 => KeyName::F(11),
                Named::F12 => KeyName::F(12),
                _ => return None,
            }),
            Key::Unidentified => None,
        }
    }

    fn parse(text: &str) -> Option<KeyName> {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && !c.is_control()
            && !c.is_whitespace()
        {
            return Some(KeyName::Char(c.to_lowercase().next().unwrap_or(c)));
        }
        let lower = text.to_ascii_lowercase();
        Some(match lower.as_str() {
            "space" | "spacebar" => KeyName::Space,
            "left" | "arrowleft" => KeyName::Left,
            "right" | "arrowright" => KeyName::Right,
            "up" | "arrowup" => KeyName::Up,
            "down" | "arrowdown" => KeyName::Down,
            "pageup" | "pgup" | "prior" => KeyName::PageUp,
            "pagedown" | "pgdn" | "pgdown" | "next" => KeyName::PageDown,
            "home" => KeyName::Home,
            "end" => KeyName::End,
            "delete" | "del" => KeyName::Delete,
            "insert" | "ins" => KeyName::Insert,
            "enter" | "return" => KeyName::Enter,
            "backspace" => KeyName::Backspace,
            "tab" => KeyName::Tab,
            "escape" | "esc" => KeyName::Escape,
            "plus" => KeyName::Char('+'),
            "minus" => KeyName::Char('-'),
            "comma" => KeyName::Char(','),
            "period" | "dot" => KeyName::Char('.'),
            "backslash" => KeyName::Char('\\'),
            "equals" | "equal" => KeyName::Char('='),
            f if f.starts_with('f') => {
                let n: u8 = f[1..].parse().ok()?;
                if (1..=12).contains(&n) {
                    KeyName::F(n)
                } else {
                    return None;
                }
            }
            _ => return None,
        })
    }

    /// Canonical config text.
    fn name(self) -> String {
        match self {
            KeyName::Char(c) => c.to_uppercase().collect(),
            KeyName::Space => "Space".into(),
            KeyName::Left => "Left".into(),
            KeyName::Right => "Right".into(),
            KeyName::Up => "Up".into(),
            KeyName::Down => "Down".into(),
            KeyName::PageUp => "PageUp".into(),
            KeyName::PageDown => "PageDown".into(),
            KeyName::Home => "Home".into(),
            KeyName::End => "End".into(),
            KeyName::Delete => "Delete".into(),
            KeyName::Insert => "Insert".into(),
            KeyName::Enter => "Enter".into(),
            KeyName::Backspace => "Backspace".into(),
            KeyName::Tab => "Tab".into(),
            KeyName::Escape => "Escape".into(),
            KeyName::F(n) => format!("F{n}"),
        }
    }
}

/// A key plus modifiers. `primary` is Cmd on macOS, Ctrl elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combo {
    pub key: KeyName,
    pub primary: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Combo {
    pub const fn plain(key: KeyName) -> Self {
        Combo {
            key,
            primary: false,
            alt: false,
            shift: false,
        }
    }

    /// The combo a key event stands for, or `None` for modifier-only and unknown keys.
    pub fn from_event(key: &Key, mods: Modifiers) -> Option<Combo> {
        Some(Combo {
            key: KeyName::from_iced(key)?,
            primary: mods.command(),
            alt: mods.alt(),
            shift: mods.shift(),
        })
    }

    /// Forgiving parser: case-insensitive, accepts `Ctrl`/`Cmd`/`Control`/`Mod` for `Primary`,
    /// `Esc`, `PgUp`, `Plus` and friends. `None` when the text is not a key combo.
    pub fn parse(text: &str) -> Option<Combo> {
        let text = text.trim();
        let (mods, key) = if text == "+" {
            ("", "+")
        } else if let Some(head) = text.strip_suffix("++") {
            (head, "+")
        } else if let Some((head, tail)) = text.rsplit_once('+') {
            (head, tail.trim())
        } else {
            ("", text)
        };
        let mut combo = Combo::plain(KeyName::parse(key)?);
        for m in mods.split('+').map(str::trim).filter(|m| !m.is_empty()) {
            match m.to_ascii_lowercase().as_str() {
                "primary" | "ctrl" | "control" | "cmd" | "command" | "mod" | "meta" | "super" => {
                    combo.primary = true
                }
                "alt" | "option" | "opt" => combo.alt = true,
                "shift" => combo.shift = true,
                _ => return None,
            }
        }
        Some(combo)
    }

    /// Canonical config text, e.g. `Primary+Shift+S`.
    pub fn format(&self) -> String {
        let mut out = String::new();
        if self.primary {
            out.push_str("Primary+");
        }
        if self.alt {
            out.push_str("Alt+");
        }
        if self.shift {
            out.push_str("Shift+");
        }
        out.push_str(&self.key.name());
        out
    }

    /// Text for the UI and tooltips: Cmd or Ctrl for `Primary`.
    pub fn display(&self) -> String {
        let mut out = String::new();
        if self.primary {
            out.push_str(if cfg!(target_os = "macos") {
                "Cmd+"
            } else {
                "Ctrl+"
            });
        }
        if self.alt {
            out.push_str(if cfg!(target_os = "macos") {
                "Option+"
            } else {
                "Alt+"
            });
        }
        if self.shift {
            out.push_str("Shift+");
        }
        out.push_str(&match self.key {
            KeyName::Escape => "Esc".to_owned(),
            other => other.name(),
        });
        out
    }

    /// Why this combo cannot be bound, if it cannot.
    pub fn reserved(&self) -> Option<&'static str> {
        match self.key {
            KeyName::Escape => Some("Esc always cancels and closes panels"),
            KeyName::Tab => Some("Tab moves keyboard focus"),
            KeyName::F(4) if self.alt => Some("Alt+F4 closes the window"),
            KeyName::Space if self.alt => Some("Alt+Space opens the window menu"),
            KeyName::Backspace if !self.primary && !self.alt && !self.shift => {
                Some("Backspace clears a shortcut")
            }
            KeyName::Char('q' | 'w' | 'h' | 'm') if cfg!(target_os = "macos") && self.primary => {
                Some("The system uses this shortcut")
            }
            _ => None,
        }
    }

    /// Whether a key press triggers this binding. A binding without Shift also fires with Shift
    /// held (Shift+= is still "="), unless `exact_shift` is set.
    fn matches(&self, key: KeyName, mods: Modifiers, exact_shift: bool) -> bool {
        self.key == key
            && self.primary == mods.command()
            && self.alt == mods.alt()
            && (self.shift == mods.shift() || (!exact_shift && !self.shift))
    }
}

/// Every action with its current bindings.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap {
    combos: Vec<Vec<Combo>>,
}

impl Default for Keymap {
    fn default() -> Self {
        Keymap {
            combos: Action::ALL.iter().map(|a| default_combos(*a)).collect(),
        }
    }
}

fn default_combos(action: Action) -> Vec<Combo> {
    action
        .defaults()
        .iter()
        .map(|d| Combo::parse(d).expect("default binding parses"))
        .collect()
}

/// Most bindings one action can hold (keeps the editor row tidy).
pub const MAX_BINDINGS: usize = 4;

impl Keymap {
    /// Defaults plus the user's overrides from `config.toml`. Unknown actions and unreadable or
    /// reserved bindings are ignored with a warning; an override that parses to nothing keeps the
    /// default, an explicitly empty list unbinds the action.
    pub fn from_overrides(overrides: &BTreeMap<String, Vec<String>>) -> Keymap {
        let mut map = Keymap::default();
        let mut touched = Vec::new();
        for (id, list) in overrides {
            let Some(action) = Action::from_id(id) else {
                tracing::warn!(id, "ignoring unknown shortcut action in config");
                continue;
            };
            let mut combos: Vec<Combo> = Vec::new();
            for text in list {
                match Combo::parse(text) {
                    Some(c) => {
                        if let Some(why) = c.reserved() {
                            tracing::warn!(id, binding = %text, why, "ignoring reserved shortcut");
                        } else if !combos.contains(&c) && combos.len() < MAX_BINDINGS {
                            combos.push(c);
                        }
                    }
                    None => tracing::warn!(id, binding = %text, "ignoring unreadable shortcut"),
                }
            }
            if combos.is_empty() && !list.is_empty() {
                continue;
            }
            map.combos[action.index()] = combos;
            touched.push(action);
        }
        map.resolve_conflicts(&touched);
        map
    }

    /// Two actions in overlapping scopes must not share a binding. The user's own entries win
    /// over defaults; between two user entries the earlier action in [`Action::ALL`] wins.
    fn resolve_conflicts(&mut self, overridden: &[Action]) {
        for &a in Action::ALL {
            for &b in Action::ALL {
                if a.index() >= b.index()
                    || a.hidden()
                    || b.hidden()
                    || !a.scope().overlaps(b.scope())
                {
                    continue;
                }
                let shared: Vec<Combo> = self.combos[a.index()]
                    .iter()
                    .filter(|c| self.combos[b.index()].contains(c))
                    .copied()
                    .collect();
                for combo in shared {
                    let loser = if overridden.contains(&b) && !overridden.contains(&a) {
                        a
                    } else {
                        b
                    };
                    tracing::warn!(binding = %combo.format(), action = loser.id(), "shortcut already in use, dropped");
                    self.combos[loser.index()].retain(|c| *c != combo);
                }
            }
        }
    }

    /// Only what differs from the defaults, for `config.toml`.
    pub fn to_overrides(&self) -> BTreeMap<String, Vec<String>> {
        Action::ALL
            .iter()
            .filter(|a| !self.is_default(**a))
            .map(|a| {
                (
                    a.id().to_owned(),
                    self.bindings(*a).iter().map(Combo::format).collect(),
                )
            })
            .collect()
    }

    pub fn bindings(&self, action: Action) -> &[Combo] {
        &self.combos[action.index()]
    }

    pub fn is_default(&self, action: Action) -> bool {
        self.combos[action.index()] == default_combos(action)
    }

    pub fn reset(&mut self, action: Action) {
        self.combos[action.index()] = default_combos(action);
    }

    pub fn reset_all(&mut self) {
        *self = Keymap::default();
    }

    /// The action that currently owns `combo` in a scope overlapping `action`'s.
    pub fn conflict(&self, action: Action, combo: &Combo) -> Option<Action> {
        Action::ALL.iter().copied().find(|other| {
            *other != action
                && !other.hidden()
                && other.scope().overlaps(action.scope())
                && self.combos[other.index()].contains(combo)
        })
    }

    /// Replace binding `slot` (or append when `None`). Duplicates collapse.
    pub fn set(&mut self, action: Action, slot: Option<usize>, combo: Combo) {
        let list = &mut self.combos[action.index()];
        match slot {
            Some(i) if i < list.len() => list[i] = combo,
            _ => list.push(combo),
        }
        let mut seen = Vec::new();
        list.retain(|c| {
            let fresh = !seen.contains(c);
            seen.push(*c);
            fresh
        });
    }

    pub fn remove(&mut self, action: Action, slot: usize) {
        let list = &mut self.combos[action.index()];
        if slot < list.len() {
            list.remove(slot);
        }
    }

    pub fn unbind(&mut self, action: Action, combo: &Combo) {
        self.combos[action.index()].retain(|c| c != combo);
    }

    /// The action a key press triggers while `scope` (Global on Home) is showing.
    /// Bare Escape always means [`Action::Back`] unless something else claims it.
    pub fn lookup(&self, scope: Scope, key: &Key, mods: Modifiers) -> Option<Action> {
        let name = KeyName::from_iced(key)?;
        for exact in [true, false] {
            for specific in [true, false] {
                for &action in Action::ALL.iter().filter(|a| !a.hidden()) {
                    let s = action.scope();
                    let in_scope = if specific {
                        s == scope && scope != Scope::Global
                    } else {
                        s == Scope::Global
                    };
                    if in_scope
                        && self.combos[action.index()]
                            .iter()
                            .any(|c| c.matches(name, mods, exact))
                    {
                        return Some(action);
                    }
                }
            }
        }
        (name == KeyName::Escape).then_some(Action::Back)
    }

    /// `"Pause"` becomes `"Pause (Space)"` using the first binding; unbound actions keep the plain text.
    pub fn tip(&self, text: &str, action: Action) -> String {
        match self.bindings(action).first() {
            Some(c) => format!("{text} ({})", c.display()),
            None => text.to_owned(),
        }
    }

    /// All bindings of an action as one string, `"N, PageDown"`.
    pub fn summary(&self, action: Action) -> String {
        self.bindings(action)
            .iter()
            .map(Combo::display)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(map: &Keymap, scope: Scope, key: Key, mods: Modifiers) -> Option<Action> {
        map.lookup(scope, &key, mods)
    }

    fn ch(c: &str) -> Key {
        Key::Character(c.into())
    }

    fn named(n: Named) -> Key {
        Key::Named(n)
    }

    #[cfg(not(target_os = "macos"))]
    const PRIMARY: Modifiers = Modifiers::CTRL;
    #[cfg(target_os = "macos")]
    const PRIMARY: Modifiers = Modifiers::LOGO;

    #[test]
    fn ids_unique_and_indexes_match() {
        for (i, a) in Action::ALL.iter().enumerate() {
            assert_eq!(a.index(), i);
            assert_eq!(Action::from_id(a.id()), Some(*a));
        }
        let mut ids: Vec<_> = Action::ALL.iter().map(|a| a.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Action::ALL.len());
    }

    #[test]
    fn defaults_round_trip() {
        for a in Action::ALL {
            for d in a.defaults() {
                let c = Combo::parse(d).unwrap_or_else(|| panic!("{d} parses"));
                assert_eq!(&c.format(), d, "{} canonical", a.id());
                assert_eq!(Combo::parse(&c.format()), Some(c));
                assert!(c.reserved().is_none() || *d == "Escape", "{d} reserved");
            }
        }
    }

    #[test]
    fn defaults_have_no_conflicts() {
        let map = Keymap::default();
        for a in Action::ALL {
            for c in map.bindings(*a) {
                assert_eq!(map.conflict(*a, c), None, "{} {}", a.id(), c.format());
            }
        }
    }

    #[test]
    fn forgiving_parse() {
        let c = Combo::parse(" ctrl + shift + s ").unwrap();
        assert!(c.primary && c.shift && !c.alt);
        assert_eq!(c.key, KeyName::Char('s'));
        assert_eq!(Combo::parse("PgUp"), Combo::parse("PageUp"));
        assert_eq!(Combo::parse("Esc"), Combo::parse("escape"));
        assert_eq!(Combo::parse("Primary++").unwrap().key, KeyName::Char('+'));
        assert_eq!(Combo::parse("+").unwrap().key, KeyName::Char('+'));
        assert_eq!(Combo::parse("Shift+Plus"), Combo::parse("Shift++"));
        assert_eq!(Combo::parse("["), Some(Combo::plain(KeyName::Char('['))));
        assert_eq!(Combo::parse("F12").unwrap().key, KeyName::F(12));
        for bad in ["", "Hyper+X", "Ctrl+", "F13", "Foo", "Ctrl+Nope"] {
            assert_eq!(Combo::parse(bad), None, "{bad:?}");
        }
        assert_eq!(
            Combo::parse("Primary+Shift+S").unwrap().format(),
            "Primary+Shift+S"
        );
    }

    /// Every shortcut that existed before the keymap, resolved through the default map.
    #[test]
    fn default_keymap_reproduces_existing_shortcuts() {
        use Action::*;
        let map = Keymap::default();
        let none = Modifiers::empty();
        let shift = Modifiers::SHIFT;
        let cases: Vec<(Scope, Key, Modifiers, Action)> = vec![
            (Scope::Player, named(Named::Space), none, PlayPause),
            (Scope::Player, named(Named::ArrowLeft), none, SeekBack),
            (Scope::Player, named(Named::ArrowRight), none, SeekForward),
            (Scope::Player, named(Named::ArrowLeft), shift, SeekBackLarge),
            (
                Scope::Player,
                named(Named::ArrowRight),
                shift,
                SeekForwardLarge,
            ),
            (Scope::Player, named(Named::ArrowUp), none, VolumeUp),
            (Scope::Player, named(Named::ArrowDown), none, VolumeDown),
            (Scope::Home, named(Named::ArrowUp), none, VolumeUp),
            (Scope::Player, named(Named::Escape), none, Back),
            (Scope::Photo, named(Named::Escape), none, Back),
            (Scope::Player, ch("f"), none, Fullscreen),
            (Scope::Home, ch("f"), none, Fullscreen),
            (Scope::Photo, ch("f"), none, Fullscreen),
            (Scope::Player, ch("m"), none, Mute),
            (Scope::Player, ch("t"), PRIMARY, AlwaysOnTop),
            (Scope::Player, ch("u"), PRIMARY, OpenUrl),
            (Scope::Photo, ch("u"), PRIMARY, OpenUrl),
            (Scope::Player, ch(","), none, FrameBack),
            (Scope::Player, ch("."), none, FrameForward),
            (Scope::Player, ch("["), none, SpeedDown),
            (Scope::Player, ch("]"), none, SpeedUp),
            (Scope::Player, ch("\\"), none, SpeedReset),
            (Scope::Player, ch("-"), none, AudioDelayDown),
            (Scope::Player, ch("="), none, AudioDelayUp),
            (Scope::Player, ch("="), shift, AudioDelayUp),
            (Scope::Player, ch("+"), none, AudioDelayUp),
            (Scope::Player, ch("z"), none, SubDelayDown),
            (Scope::Player, ch("x"), none, SubDelayUp),
            (Scope::Player, ch("v"), none, SubTrackNext),
            (Scope::Player, ch("b"), none, AudioTrackNext),
            (Scope::Player, ch("n"), none, Next),
            (Scope::Player, ch("p"), none, Prev),
            (Scope::Player, named(Named::PageDown), none, Next),
            (Scope::Player, named(Named::PageUp), none, Prev),
            (Scope::Player, named(Named::PageDown), shift, ChapterNext),
            (Scope::Player, named(Named::PageUp), shift, ChapterPrev),
            (
                Scope::Player,
                named(Named::ArrowRight),
                PRIMARY,
                ChapterNext,
            ),
            (Scope::Player, named(Named::ArrowLeft), PRIMARY, ChapterPrev),
            (Scope::Player, ch("l"), none, AbLoop),
            (Scope::Player, ch("s"), none, Screenshot),
            (Scope::Player, ch("l"), PRIMARY, CycleLayout),
            (Scope::Photo, named(Named::Space), none, PhotoSlideshow),
            (Scope::Photo, named(Named::Delete), none, PhotoTrash),
            (Scope::Photo, named(Named::ArrowLeft), none, PhotoPrev),
            (Scope::Photo, named(Named::PageUp), none, PhotoPrev),
            (Scope::Photo, ch("p"), none, PhotoPrev),
            (Scope::Photo, named(Named::ArrowRight), none, PhotoNext),
            (Scope::Photo, named(Named::PageDown), none, PhotoNext),
            (Scope::Photo, ch("n"), none, PhotoNext),
            (Scope::Photo, named(Named::Home), none, PhotoFirst),
            (Scope::Photo, named(Named::End), none, PhotoLast),
            (Scope::Photo, ch("0"), none, PhotoFit),
            (Scope::Photo, ch("1"), none, PhotoActual),
            (Scope::Photo, ch("z"), none, PhotoCycleZoom),
            (Scope::Photo, ch("r"), none, PhotoRotateCw),
            (Scope::Photo, ch("r"), shift, PhotoRotateCcw),
            (Scope::Photo, ch("i"), none, PhotoInfo),
            (Scope::Photo, ch("+"), none, PhotoZoomIn),
            (Scope::Photo, ch("="), shift, PhotoZoomIn),
            (Scope::Photo, ch("-"), none, PhotoZoomOut),
            (Scope::Photo, ch("c"), PRIMARY, PhotoCopy),
        ];
        for (scope, key, mods, want) in cases {
            assert_eq!(
                press(&map, scope, key.clone(), mods),
                Some(want),
                "{scope:?} {key:?} {mods:?}"
            );
        }
        // Letters are case-insensitive and Shift on a plain letter binding still fires it.
        assert_eq!(
            press(&map, Scope::Player, ch("V"), shift),
            Some(Action::SubTrackNext)
        );
        // Keys that were never shortcuts still do nothing.
        assert_eq!(press(&map, Scope::Player, ch("q"), none), None);
        assert_eq!(press(&map, Scope::Home, named(Named::Space), none), None);
        assert_eq!(press(&map, Scope::Player, ch("s"), PRIMARY), None);
    }

    #[test]
    fn together_v2_actions_are_live_and_do_not_collide() {
        let map = Keymap::default();
        for id in [
            "together.toggle_mic",
            "together.toggle_cam",
            "together.push_to_talk",
            "together.toggle_tiles",
            "together.arrange_tiles",
            "together.mute_all",
            "together.toggle_panel",
            "together.next_tile",
        ] {
            let a = Action::from_id(id).unwrap();
            assert!(!a.hidden() && !a.defaults().is_empty(), "{id}");
        }
        let shift = Modifiers::SHIFT;
        let none = Modifiers::empty();
        // Plain M stays playback mute; Shift+M is the microphone.
        assert_eq!(
            press(&map, Scope::Player, ch("m"), none),
            Some(Action::Mute)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("m"), shift),
            Some(Action::TogetherMic)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("c"), shift),
            Some(Action::TogetherCam)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("t"), none),
            Some(Action::TogetherPushToTalk)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("h"), none),
            Some(Action::TogetherTiles)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("h"), shift),
            Some(Action::TogetherArrange)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("d"), shift),
            Some(Action::TogetherMuteAll)
        );
        assert_eq!(
            press(&map, Scope::Player, ch("w"), none),
            Some(Action::TogetherPanel)
        );
        // Ctrl/Cmd+T stays Always on top, not push to talk.
        assert_eq!(
            press(&map, Scope::Player, ch("t"), PRIMARY),
            Some(Action::AlwaysOnTop)
        );
        // No two default bindings of different actions are the same key in the same scope.
        let mut seen: Vec<(Scope, String, Action)> = Vec::new();
        for &a in Action::ALL {
            for d in a.defaults() {
                for (scope, key, other) in &seen {
                    let overlap = (*scope == a.scope()
                        || *scope == Scope::Global
                        || a.scope() == Scope::Global)
                        && key == d
                        && *other != a;
                    assert!(!overlap, "{d} is bound to both {a:?} and {other:?}");
                }
                seen.push((a.scope(), (*d).to_owned(), a));
            }
        }
    }

    #[test]
    fn same_key_in_different_scopes_is_not_a_conflict() {
        let map = Keymap::default();
        assert_eq!(
            map.conflict(Action::PhotoSlideshow, &Combo::parse("Space").unwrap()),
            None
        );
        assert_eq!(
            map.conflict(Action::SubDelayDown, &Combo::parse("R").unwrap()),
            None
        );
    }

    #[test]
    fn conflict_detection_respects_scope() {
        let map = Keymap::default();
        // Global Fullscreen overlaps everything.
        assert_eq!(
            map.conflict(Action::SeekBack, &Combo::parse("F").unwrap()),
            Some(Action::Fullscreen)
        );
        assert_eq!(
            map.conflict(Action::PhotoInfo, &Combo::parse("F").unwrap()),
            Some(Action::Fullscreen)
        );
        // Same scope.
        assert_eq!(
            map.conflict(Action::Screenshot, &Combo::parse("L").unwrap()),
            Some(Action::AbLoop)
        );
        // Photo vs player: fine.
        assert_eq!(
            map.conflict(Action::PhotoInfo, &Combo::parse("L").unwrap()),
            None
        );
        // Own binding is never a conflict.
        assert_eq!(
            map.conflict(Action::AbLoop, &Combo::parse("L").unwrap()),
            None
        );
    }

    #[test]
    fn override_merge_and_lookup_of_remapped_key() {
        let mut o = BTreeMap::new();
        o.insert(
            "player.play_pause".to_owned(),
            vec!["Space".to_owned(), "K".to_owned()],
        );
        o.insert(
            "global.fullscreen".to_owned(),
            vec!["Primary+Shift+F".to_owned()],
        );
        o.insert("player.screenshot".to_owned(), vec![]);
        let map = Keymap::from_overrides(&o);
        let none = Modifiers::empty();
        assert_eq!(
            press(&map, Scope::Player, ch("k"), none),
            Some(Action::PlayPause)
        );
        assert_eq!(
            press(&map, Scope::Player, named(Named::Space), none),
            Some(Action::PlayPause)
        );
        // Old fullscreen key is free, the new one works.
        assert_eq!(press(&map, Scope::Player, ch("f"), none), None);
        assert_eq!(
            press(&map, Scope::Player, ch("f"), PRIMARY | Modifiers::SHIFT),
            Some(Action::Fullscreen)
        );
        // Explicitly emptied.
        assert_eq!(press(&map, Scope::Player, ch("s"), none), None);
        // Untouched actions keep their defaults.
        assert!(map.is_default(Action::Mute));
        assert_eq!(map.to_overrides(), o);
    }

    #[test]
    fn overrides_only_store_differences() {
        assert!(Keymap::default().to_overrides().is_empty());
        let mut map = Keymap::default();
        map.set(Action::Mute, None, Combo::parse("Shift+Q").unwrap());
        let o = map.to_overrides();
        assert_eq!(o.len(), 1);
        assert_eq!(o["global.mute"], vec!["M", "Shift+Q"]);
        assert_eq!(Keymap::from_overrides(&o), map);
        map.reset(Action::Mute);
        assert!(map.to_overrides().is_empty());
    }

    #[test]
    fn invalid_config_falls_back_to_defaults() {
        let mut o = BTreeMap::new();
        o.insert("nope.nothing".to_owned(), vec!["X".to_owned()]);
        o.insert(
            "player.play_pause".to_owned(),
            vec!["Ctrl+Banana".to_owned(), "".to_owned()],
        );
        o.insert("global.mute".to_owned(), vec!["Tab".to_owned()]);
        o.insert(
            "player.next".to_owned(),
            vec!["Bogus".to_owned(), "J".to_owned()],
        );
        let map = Keymap::from_overrides(&o);
        assert!(map.is_default(Action::PlayPause));
        assert!(map.is_default(Action::Mute));
        assert_eq!(map.bindings(Action::Next), &[Combo::parse("J").unwrap()]);
        for a in Action::ALL {
            if *a != Action::Next {
                assert!(map.is_default(*a), "{}", a.id());
            }
        }
    }

    #[test]
    fn conflicting_override_beats_default() {
        let mut o = BTreeMap::new();
        o.insert("player.seek_back".to_owned(), vec!["F".to_owned()]);
        let map = Keymap::from_overrides(&o);
        assert_eq!(
            map.bindings(Action::SeekBack),
            &[Combo::parse("F").unwrap()]
        );
        assert!(map.bindings(Action::Fullscreen).is_empty());
    }

    #[test]
    fn swap_in_config_is_not_a_conflict() {
        let mut o = BTreeMap::new();
        o.insert("global.mute".to_owned(), vec!["F".to_owned()]);
        o.insert("global.fullscreen".to_owned(), vec!["M".to_owned()]);
        let map = Keymap::from_overrides(&o);
        assert_eq!(map.bindings(Action::Mute), &[Combo::parse("F").unwrap()]);
        assert_eq!(
            map.bindings(Action::Fullscreen),
            &[Combo::parse("M").unwrap()]
        );
    }

    #[test]
    fn reserved_and_escape_fallback() {
        assert!(Combo::parse("Escape").unwrap().reserved().is_some());
        assert!(Combo::parse("Tab").unwrap().reserved().is_some());
        assert!(Combo::parse("Shift+Tab").unwrap().reserved().is_some());
        assert!(Combo::parse("Alt+F4").unwrap().reserved().is_some());
        assert!(
            Combo::parse("Primary+Backspace")
                .unwrap()
                .reserved()
                .is_none()
        );
        // Even with Back unbound, Escape still closes panels.
        let mut map = Keymap::default();
        map.remove(Action::Back, 0);
        assert_eq!(
            press(
                &map,
                Scope::Player,
                named(Named::Escape),
                Modifiers::empty()
            ),
            Some(Action::Back)
        );
    }

    #[test]
    fn settings_can_always_be_opened_by_button() {
        // The gear button is not a shortcut, so unbinding every action cannot lock anyone out.
        let mut map = Keymap::default();
        for a in Action::ALL {
            while !map.bindings(*a).is_empty() {
                map.remove(*a, 0);
            }
        }
        assert!(map.bindings(Action::OpenSettings).is_empty());
        assert_eq!(
            press(&map, Scope::Home, named(Named::Escape), Modifiers::empty()),
            Some(Action::Back)
        );
    }

    #[test]
    fn tips_show_current_binding() {
        let mut map = Keymap::default();
        assert_eq!(map.tip("Mute", Action::Mute), "Mute (M)");
        map.set(
            Action::Mute,
            Some(0),
            Combo::parse("Primary+Shift+M").unwrap(),
        );
        let key = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        assert_eq!(
            map.tip("Mute", Action::Mute),
            format!("Mute ({key}+Shift+M)")
        );
        map.remove(Action::Mute, 0);
        assert_eq!(map.tip("Mute", Action::Mute), "Mute");
    }
}
