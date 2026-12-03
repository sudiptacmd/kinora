//! Subtitle and track state: sidecar discovery, auto-selection, external and embedded cues,
//! delays, online search state and the update logic behind the track menus.
//!
//! Everything slow (directory scans, parsing, network) runs off the UI thread; the UI thread
//! only does binary-search lookups and rebuilds the visible cue list when a cue boundary passes.

mod feed;
pub mod online;
pub mod render;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::Task;
use kinora_core::{Command, MediaInfo, Micros, TrackInfo, TrackKind};
use kinora_subtitle::online::{Quota, SubtitleResult};
use kinora_subtitle::{Track, find_sidecar_subtitles, normalize_language, parse_any};

pub use self::feed::{SubBatch, SubFeed};
use self::online::{Downloaded, Keys, SearchOutcome, SearchParams};
use self::render::{AssContext, RenderCue, cue_to_render, decode_event};
#[cfg(debug_assertions)]
use crate::app::ExtraMsg;
use crate::app::{App, Menu, Message, View};
use crate::config::Config;
use crate::keymap::Action;

/// Subtitle delay step of the Z / X keys.
pub const SUB_DELAY_STEP: Micros = 100_000;
/// Audio delay step of the - / = keys.
pub const AUDIO_DELAY_STEP: Micros = 50_000;
/// Limits for both delays.
pub const MAX_DELAY: Micros = 10_000_000;
/// Embedded cues kept in memory.
const MAX_EMBEDDED: usize = 4096;

// ---- languages ---------------------------------------------------------------------------------

/// A language choice (ISO 639-1 code and display name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LangOpt(pub &'static str, pub &'static str);

impl std::fmt::Display for LangOpt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.1)
    }
}

pub const LANGS: &[LangOpt] = &[
    LangOpt("en", "English"),
    LangOpt("es", "Spanish"),
    LangOpt("fr", "French"),
    LangOpt("de", "German"),
    LangOpt("it", "Italian"),
    LangOpt("pt", "Portuguese"),
    LangOpt("ru", "Russian"),
    LangOpt("ja", "Japanese"),
    LangOpt("ko", "Korean"),
    LangOpt("zh", "Chinese"),
    LangOpt("ar", "Arabic"),
    LangOpt("hi", "Hindi"),
    LangOpt("bn", "Bengali"),
    LangOpt("tr", "Turkish"),
    LangOpt("nl", "Dutch"),
    LangOpt("pl", "Polish"),
    LangOpt("sv", "Swedish"),
    LangOpt("no", "Norwegian"),
    LangOpt("da", "Danish"),
    LangOpt("fi", "Finnish"),
    LangOpt("el", "Greek"),
    LangOpt("he", "Hebrew"),
    LangOpt("cs", "Czech"),
    LangOpt("hu", "Hungarian"),
    LangOpt("ro", "Romanian"),
    LangOpt("uk", "Ukrainian"),
    LangOpt("id", "Indonesian"),
    LangOpt("vi", "Vietnamese"),
    LangOpt("th", "Thai"),
    LangOpt("fa", "Persian"),
    LangOpt("bg", "Bulgarian"),
    LangOpt("hr", "Croatian"),
    LangOpt("sr", "Serbian"),
    LangOpt("sk", "Slovak"),
    LangOpt("sl", "Slovenian"),
    LangOpt("ms", "Malay"),
    LangOpt("ta", "Tamil"),
    LangOpt("ur", "Urdu"),
];

pub fn lang_opt(code: &str) -> Option<LangOpt> {
    let code = normalize_language(code)?;
    LANGS.iter().copied().find(|l| l.0 == code)
}

/// Display name of a language tag (`eng`, `en-US`, `German`); unknown tags are shown as given.
pub fn language_name(tag: &str) -> String {
    lang_opt(tag).map_or_else(|| tag.to_owned(), |l| l.1.to_owned())
}

/// Language of the desktop session (`LC_ALL`, `LC_MESSAGES`, `LANG`), when it can be told.
pub fn system_language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find_map(|value| {
            value
                .split([':', '.', '@'])
                .next()
                .and_then(normalize_language)
                .map(str::to_owned)
        })
}

/// Parse a comma separated language preference into ISO 639-1 codes (unknown entries dropped).
pub fn parse_languages(list: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for code in list.split([',', ';', ' ']).filter_map(normalize_language) {
        if !out.iter().any(|c| c == code) {
            out.push(code.to_owned());
        }
    }
    out
}

/// Effective subtitle language preference: the configured list, else system language then English.
pub fn preferred_subtitle_languages(cfg: &Config, system: Option<&str>) -> Vec<String> {
    let mut langs = parse_languages(&cfg.subtitle_languages);
    if langs.is_empty() {
        langs.extend(system.and_then(normalize_language).map(str::to_owned));
        if !langs.iter().any(|l| l == "en") {
            langs.push("en".into());
        }
    }
    langs
}

// ---- selection -----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Selection {
    #[default]
    Off,
    Embedded(u32),
    External(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtSub {
    pub path: PathBuf,
    pub lang: Option<String>,
}

impl ExtSub {
    pub fn file_name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    }
}

fn same_language(tag: Option<&str>, wanted: &str) -> bool {
    tag.and_then(normalize_language) == Some(wanted)
}

/// Pick the subtitle to show when a file opens.
///
/// For each preferred language in order a sidecar file wins over an embedded (non-forced) track.
/// If nothing matches, a sidecar without a recognisable language is used (a lone `movie.srt`);
/// otherwise subtitles stay off.
pub fn choose_auto(langs: &[String], embedded: &[&TrackInfo], sidecars: &[ExtSub]) -> Selection {
    for lang in langs {
        if let Some(i) = sidecars
            .iter()
            .position(|s| same_language(s.lang.as_deref(), lang))
        {
            return Selection::External(i);
        }
        if let Some(track) = embedded
            .iter()
            .find(|t| !t.forced && same_language(t.language.as_deref(), lang))
        {
            return Selection::Embedded(track.id);
        }
    }
    sidecars
        .iter()
        .position(|s| s.lang.is_none())
        .map_or(Selection::Off, Selection::External)
}

/// Pick the audio track for the configured language preference; `None` keeps the default.
pub fn choose_audio(langs: &[String], tracks: &[&TrackInfo]) -> Option<u32> {
    langs.iter().find_map(|lang| {
        tracks
            .iter()
            .find(|t| same_language(t.language.as_deref(), lang))
            .map(|t| t.id)
    })
}

/// Next entry when cycling `Off -> track 1 -> ... -> Off`.
pub fn cycle_selection(current: Selection, all: &[Selection]) -> Selection {
    match all.iter().position(|s| *s == current) {
        Some(i) => all.get(i + 1).copied().unwrap_or(Selection::Off),
        None => all.first().copied().unwrap_or(Selection::Off),
    }
}

pub fn is_styled_codec(codec: &str) -> bool {
    matches!(codec, "ass" | "ssa")
}

pub fn track_label(track: &TrackInfo) -> String {
    let language = track
        .language
        .as_deref()
        .filter(|l| !l.eq_ignore_ascii_case("und"))
        .map(language_name);
    let title = track.title.as_deref().filter(|t| !t.trim().is_empty());
    match (language, title) {
        (Some(l), Some(t)) if !t.to_lowercase().contains(&l.to_lowercase()) => format!("{l} · {t}"),
        (Some(l), _) => l,
        (None, Some(t)) => t.to_owned(),
        (None, None) => format!("Track {}", track.id),
    }
}

pub fn channel_label(channels: u16) -> String {
    match channels {
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} ch"),
    }
}

pub fn delay_label(delay: Micros) -> String {
    format!("{:+} ms", delay / 1_000)
}

// ---- state ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct EmbeddedCue {
    start: Micros,
    end: Micros,
    bitmap: bool,
    cue: Option<Arc<RenderCue>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Idle,
    Searching,
    Downloading(usize),
}

#[derive(Debug)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub lang: LangOpt,
    pub busy: Busy,
    pub results: Vec<SubtitleResult>,
    pub searched: bool,
    pub errors: Vec<String>,
    pub quota: Vec<(String, Quota)>,
    request: u64,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            lang: LANGS[0],
            busy: Busy::Idle,
            results: Vec::new(),
            searched: false,
            errors: Vec::new(),
            quota: Vec::new(),
            request: 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct Subs {
    pub external: Vec<ExtSub>,
    pub selection: Selection,
    pub delay: Micros,
    pub audio_delay: Micros,
    /// Video track chosen in the menu (`None`: the container default).
    pub video_track: Option<u32>,
    pub search: SearchState,
    /// Cues to draw right now.
    pub visible: Vec<Arc<RenderCue>>,
    /// True while an external file is being read.
    pub loading: bool,
    scanned: Option<PathBuf>,
    scan_done: bool,
    info_ready: bool,
    auto_done: bool,
    wanted: Option<PathBuf>,
    ext_path: Option<PathBuf>,
    ext_track: Option<Arc<Track>>,
    embedded: Vec<EmbeddedCue>,
    generation: u64,
    ass: AssContext,
    emb_styled: bool,
    key: Vec<(Micros, Micros, u64)>,
    next_change: Option<Micros>,
    /// Debug-build scripted actions (`KINORA_DEBUG_ACTIONS`), run once after auto-selection.
    debug_actions: Vec<String>,
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

impl Subs {
    pub fn initialize(&mut self, cfg: &Config) {
        #[cfg(debug_assertions)]
        {
            self.debug_actions = std::env::var("KINORA_DEBUG_ACTIONS")
                .map(|v| {
                    v.split(';')
                        .map(|a| a.trim().to_owned())
                        .filter(|a| !a.is_empty())
                        .collect()
                })
                .unwrap_or_default();
        }
        self.search.lang =
            lang_opt(&preferred_subtitle_languages(cfg, system_language().as_deref())[0])
                .unwrap_or(LANGS[0]);
    }

    /// Forget everything tied to the previous media.
    pub fn reset_for(&mut self, video: &Path) {
        let search = std::mem::take(&mut self.search);
        let debug_actions = std::mem::take(&mut self.debug_actions);
        *self = Self {
            debug_actions,
            search: SearchState {
                open: false,
                lang: search.lang,
                ..SearchState::default()
            },
            scanned: Some(video.to_owned()),
            ..Self::default()
        };
    }

    pub fn active(&self) -> bool {
        self.selection != Selection::Off
    }

    pub fn current_ext(&self) -> Option<&ExtSub> {
        match self.selection {
            Selection::External(i) => self.external.get(i),
            _ => None,
        }
    }

    fn ensure_external(&mut self, path: &Path, lang: Option<String>) -> usize {
        if let Some(i) = self.external.iter().position(|e| e.path == path) {
            return i;
        }
        self.external.push(ExtSub {
            path: path.to_owned(),
            lang,
        });
        self.external.len() - 1
    }

    fn clear_visible(&mut self) -> bool {
        self.next_change = None;
        self.key.clear();
        let changed = !self.visible.is_empty();
        self.visible.clear();
        changed
    }

    /// Take events published by the player worker.
    pub fn absorb(&mut self, batch: SubBatch) {
        if batch.generation != self.generation {
            self.generation = batch.generation;
            self.embedded.clear();
            self.key.clear();
        }
        if let Some(header) = batch.header {
            self.ass = AssContext::new(&header, self.emb_styled);
        }
        if !matches!(self.selection, Selection::Embedded(_)) {
            return;
        }
        for event in batch.events {
            if let Some(d) = decode_event(event, &self.ass) {
                self.embedded.push(EmbeddedCue {
                    start: d.start,
                    end: d.end,
                    bitmap: d.bitmap,
                    cue: d.cue.map(Arc::new),
                });
            }
        }
        if self.embedded.len() > MAX_EMBEDDED {
            self.embedded.drain(..MAX_EMBEDDED / 4);
        }
    }

    /// Recompute the visible cues for playback position `pos`. Returns true when they changed,
    /// so callers only redraw at cue boundaries.
    pub fn refresh(&mut self, pos: Micros) -> bool {
        let t = pos.saturating_sub(self.delay);
        let mut key: Vec<(Micros, Micros, u64)> = Vec::new();
        let mut next: Option<Micros> = None;
        let mut note = |at: Micros| {
            if at > t {
                next = Some(next.map_or(at, |n| n.min(at)));
            }
        };
        let mut build: Vec<Arc<RenderCue>> = Vec::new();
        match self.selection {
            Selection::Off => return self.clear_visible(),
            Selection::External(_) => {
                let Some(track) = self.ext_track.clone() else {
                    return self.clear_visible();
                };
                let cues = track.cues();
                let hi = cues.partition_point(|c| c.start <= t);
                if let Some(c) = cues.get(hi) {
                    note(c.start);
                }
                for cue in track.active_at(t) {
                    note(cue.end);
                    key.push((cue.start, cue.end, text_hash(&cue.plain_text())));
                    build.push(Arc::new(cue_to_render(cue, &track)));
                }
            }
            Selection::Embedded(_) => {
                let mut bitmap: Option<&EmbeddedCue> = None;
                for cue in &self.embedded {
                    note(cue.start);
                    note(cue.end);
                    if cue.bitmap {
                        if cue.start <= t && bitmap.is_none_or(|b| cue.start >= b.start) {
                            bitmap = Some(cue);
                        }
                    } else if cue.start <= t
                        && t < cue.end
                        && let Some(arc) = &cue.cue
                    {
                        key.push((cue.start, cue.end, Arc::as_ptr(arc) as usize as u64));
                        build.push(Arc::clone(arc));
                    }
                }
                if let Some(cue) = bitmap.filter(|b| t < b.end)
                    && let Some(arc) = &cue.cue
                {
                    key.push((cue.start, cue.end, Arc::as_ptr(arc) as usize as u64));
                    build.push(Arc::clone(arc));
                }
            }
        }
        self.next_change = next.map(|n| n.saturating_add(self.delay));
        if key == self.key {
            return false;
        }
        self.key = key;
        self.visible = build;
        true
    }

    /// Time to wait (wall clock) until the next cue boundary while playing at `rate`.
    pub fn next_deadline(&self, pos: Micros, rate: f64) -> Option<Duration> {
        let next = self.next_change?;
        let media = (next - pos).max(0) as f64;
        let wall = media / rate.max(0.1);
        Some(Duration::from_micros(wall as u64).max(Duration::from_millis(8)))
    }

    pub fn set_delay(&mut self, delay: Micros) {
        self.delay = delay.clamp(-MAX_DELAY, MAX_DELAY);
        self.key.clear();
    }
}

// ---- messages ------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    SubtitleLanguages,
    AudioLanguages,
    OpenSubtitlesKey,
    SubdlKey,
}

#[derive(Debug, Clone)]
pub enum SubMsg {
    Select(Selection),
    CycleSubtitle,
    SelectVideo(u32),
    LoadFile,
    FileChosen(Option<PathBuf>),
    Scanned(PathBuf, Vec<ExtSub>),
    Loaded {
        path: PathBuf,
        result: Result<Arc<Track>, String>,
    },
    Delay(Micros),
    ResetDelay,
    AudioDelay(Micros),
    ResetAudioDelay,
    Tick,
    OpenSearch,
    CloseSearch,
    Query(String),
    Language(LangOpt),
    RunSearch,
    SearchDone(u64, Box<SearchOutcome>),
    Download(usize),
    Downloaded(u64, Box<Result<Downloaded, String>>),
    SetText(TextField, String),
    SetSize(f32),
}

/// Run blocking work on its own thread and await the result without blocking an executor.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("kinora-subs".into())
        .spawn(move || {
            let _ = tx.send_blocking(work());
        })
        .ok()?;
    rx.recv().await.ok()
}

fn read_track(path: &Path) -> Result<Arc<Track>, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let ext = path.extension().and_then(|e| e.to_str());
    parse_any(&bytes, ext)
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

fn is_local_video(path: &Path) -> bool {
    path.is_file()
}

impl App {
    fn toast_now(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    fn save_cfg(&self) -> Task<Message> {
        let cfg = self.cfg.clone();
        Task::perform(async move { cfg.save() }, |()| Message::Noop)
    }

    fn embedded_tracks(&self, kind: TrackKind) -> Vec<&TrackInfo> {
        self.info
            .iter()
            .flat_map(|i| i.tracks.iter())
            .filter(|t| t.kind == kind)
            .collect()
    }

    /// Called when a new video starts opening. Starts the sidecar scan.
    pub fn subs_on_open(&mut self, video: &Path) -> Task<Message> {
        self.subs.reset_for(video);
        self.engine.set_audio_delay(0);
        let video = video.to_owned();
        if !is_local_video(&video) {
            self.subs.scan_done = true;
            return Task::none();
        }
        Task::perform(
            async move {
                let probe = video.clone();
                let found = blocking(move || {
                    find_sidecar_subtitles(&probe)
                        .into_iter()
                        .map(|(path, lang)| ExtSub { path, lang })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                (video, found)
            },
            |(video, found)| Message::Sub(SubMsg::Scanned(video, found)),
        )
    }

    /// Called from `sync_engine` when the media info arrived.
    pub fn subs_on_opened(&mut self) {
        self.subs.info_ready = true;
        let audio: Vec<&TrackInfo> = self.embedded_tracks(TrackKind::Audio);
        let wanted = choose_audio(&parse_languages(&self.cfg.audio_languages), &audio);
        let chosen = wanted
            .or_else(|| audio.iter().find(|t| t.default).map(|t| t.id))
            .or_else(|| audio.first().map(|t| t.id));
        if let Some(id) = chosen {
            self.selected_audio = Some(id);
            self.engine.command(Command::SelectTrack {
                kind: TrackKind::Audio,
                id: Some(id),
            });
        }
        // Subtitles stay off until the auto-selection (below) or the user picks something.
        self.engine.command(Command::SelectTrack {
            kind: TrackKind::Subtitle,
            id: None,
        });
    }

    /// Called from `sync_engine`: move new embedded events into the cue list.
    pub fn subs_sync(&mut self) {
        if let Some(batch) = self.engine.poll_subtitles() {
            self.subs.absorb(batch);
        }
        if self.subs.active() {
            self.subs.refresh(self.position);
        }
    }

    /// Work queued by `sync_engine`, which cannot return tasks itself.
    pub fn subs_followup(&mut self) -> Task<Message> {
        if self.view != View::Player
            || self.subs.auto_done
            || !self.subs.info_ready
            || !self.subs.scan_done
        {
            return Task::none();
        }
        self.subs.auto_done = true;
        let langs = preferred_subtitle_languages(&self.cfg, system_language().as_deref());
        let embedded = self.embedded_tracks(TrackKind::Subtitle);
        let choice = choose_auto(&langs, &embedded, &self.subs.external);
        let task = if choice == Selection::Off {
            Task::none()
        } else {
            self.select_subtitle(choice, false)
        };
        #[cfg(debug_assertions)]
        let task = Task::batch([task, self.run_debug_actions()]);
        task
    }

    /// Scripted UI state for screenshots: `KINORA_DEBUG_ACTIONS="speed=2;sub_delay=500;menu=audio"`.
    #[cfg(debug_assertions)]
    pub(crate) fn run_debug_actions(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        for action in std::mem::take(&mut self.subs.debug_actions) {
            let (name, value) = action.split_once('=').unwrap_or((action.as_str(), ""));
            match name {
                "speed" => self.set_speed(value.parse().unwrap_or(1.0)),
                "sub_delay" => {
                    self.nudge_subtitle_delay(value.parse::<Micros>().unwrap_or(0) * 1000)
                }
                "audio_delay" => {
                    self.nudge_audio_delay(value.parse::<Micros>().unwrap_or(0) * 1000)
                }
                "audio" => self.select_audio_track(value.parse().unwrap_or(0)),
                "sub" => {
                    let selection = match value.split_once(':') {
                        Some(("emb", id)) => Selection::Embedded(id.parse().unwrap_or(0)),
                        Some(("ext", i)) => Selection::External(i.parse().unwrap_or(0)),
                        _ => Selection::Off,
                    };
                    tasks.push(self.select_subtitle(selection, true));
                }
                "menu" => {
                    self.menu = match value {
                        "audio" => Menu::Audio,
                        "speed" => Menu::Speed,
                        "quick" => Menu::Quick,
                        "chapters" => Menu::Chapters,
                        "volume" => Menu::Volume,
                        _ => Menu::Subtitles,
                    };
                }
                "search" => self.open_search(),
                "hold" => self.debug_hold = true,
                "toast" => tasks.push(self.update(Message::Toast(value.to_owned()))),
                "sidebar" => tasks.push(self.update(Message::ToggleSidebar)),
                "together" => tasks.push(self.update(Message::ToggleTogether)),
                other if other.starts_with("rt_") => {
                    if let Some(task) = self.rt_debug_action(other, value) {
                        tasks.push(task);
                    }
                }
                "url" => tasks.push(self.update(Message::Extra(ExtraMsg::ShowUrl))),
                "ab" => {
                    tasks.push(self.update(Message::Extra(ExtraMsg::AbLoop)));
                    tasks.push(self.update(Message::Extra(ExtraMsg::AbLoop)));
                }
                "settings" => {
                    self.tab = crate::app::Tab::Subtitles;
                    self.settings_open = true;
                }
                "settings_tab" | "kb_filter" | "kb_record" | "kb_press" => {
                    self.debug_keybinds(name, value)
                }
                _ => {}
            }
        }
        Task::batch(tasks)
    }

    /// Screenshots wait until playback reached `KINORA_SCREENSHOT_AT` seconds (plus a cue, if any).
    #[cfg(debug_assertions)]
    pub fn debug_shot_ready(&self) -> bool {
        let Some(at) = std::env::var("KINORA_SCREENSHOT_AT")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
        else {
            return true;
        };
        let cue_ok = !self.subs.active() || self.subs.loading || !self.subs.visible.is_empty();
        self.position >= (at * 1e6) as Micros && cue_ok && self.subs.auto_done
    }

    /// Next one-shot timer for the following cue boundary (none while paused or idle).
    pub fn subs_deadline(&self) -> Option<Duration> {
        if self.view != View::Player || !self.playing() || !self.subs.active() || self.settings_open
        {
            return None;
        }
        self.subs.next_deadline(self.position, self.rate)
    }

    pub fn select_subtitle(&mut self, selection: Selection, announce: bool) -> Task<Message> {
        self.subs.selection = selection;
        self.subs.visible.clear();
        self.subs.key.clear();
        self.subs.embedded.clear();
        self.subs.wanted = None;
        self.subs.loading = false;
        self.menu = Menu::None;
        let mut task = Task::none();
        let label = match selection {
            Selection::Off => {
                self.engine.command(Command::SelectTrack {
                    kind: TrackKind::Subtitle,
                    id: None,
                });
                "Subtitles off".to_owned()
            }
            Selection::Embedded(id) => {
                let track = self
                    .embedded_tracks(TrackKind::Subtitle)
                    .into_iter()
                    .find(|t| t.id == id)
                    .cloned();
                self.subs.emb_styled = track.as_ref().is_some_and(|t| is_styled_codec(&t.codec));
                self.subs.ass = AssContext::new("", self.subs.emb_styled);
                self.engine.command(Command::SelectTrack {
                    kind: TrackKind::Subtitle,
                    id: Some(id),
                });
                track.map_or_else(
                    || "Subtitles on".to_owned(),
                    |t| format!("Subtitles: {}", track_label(&t)),
                )
            }
            Selection::External(i) => {
                self.engine.command(Command::SelectTrack {
                    kind: TrackKind::Subtitle,
                    id: None,
                });
                match self.subs.external.get(i).cloned() {
                    Some(ext) => {
                        let text = format!("Subtitles: {}", ext.file_name());
                        if self.subs.ext_path.as_ref() == Some(&ext.path)
                            && self.subs.ext_track.is_some()
                        {
                            // Already parsed (switching back to a loaded file).
                        } else {
                            self.subs.ext_track = None;
                            self.subs.ext_path = None;
                            self.subs.loading = true;
                            self.subs.wanted = Some(ext.path.clone());
                            let path = ext.path;
                            task = Task::perform(
                                async move {
                                    let probe = path.clone();
                                    let result = blocking(move || read_track(&probe))
                                        .await
                                        .unwrap_or_else(|| Err("Reading the file failed.".into()));
                                    (path, result)
                                },
                                |(path, result)| Message::Sub(SubMsg::Loaded { path, result }),
                            );
                        }
                        text
                    }
                    None => {
                        self.subs.selection = Selection::Off;
                        "Subtitles off".to_owned()
                    }
                }
            }
        };
        if announce {
            self.toast_now(label);
        }
        self.subs.refresh(self.position);
        task
    }

    fn load_external(&mut self, path: PathBuf, lang: Option<String>) -> Task<Message> {
        let index = self.subs.ensure_external(&path, lang);
        self.select_subtitle(Selection::External(index), true)
    }

    fn nudge_subtitle_delay(&mut self, delta: Micros) {
        let delay = if delta == 0 {
            0
        } else {
            self.subs.delay + delta
        };
        self.subs.set_delay(delay);
        self.subs.refresh(self.position);
        let text = format!("Subtitle delay: {}", delay_label(self.subs.delay));
        self.toast_now(text);
    }

    fn nudge_audio_delay(&mut self, delta: Micros) {
        let delay = if delta == 0 {
            0
        } else {
            self.subs.audio_delay + delta
        };
        self.subs.audio_delay = delay.clamp(-MAX_DELAY, MAX_DELAY);
        self.engine.set_audio_delay(self.subs.audio_delay);
        let text = format!("Audio delay: {}", delay_label(self.subs.audio_delay));
        self.toast_now(text);
    }

    /// Apply a speed from the menu or the keyboard and show it.
    pub fn set_speed(&mut self, rate: f64) {
        let rate = rate.clamp(crate::speed::MIN, crate::speed::MAX);
        self.rate = rate;
        self.menu = Menu::None;
        self.cmd_rate(rate);
        let text = format!("Speed: {}", crate::speed::label(rate));
        self.toast_now(text);
    }

    fn cmd_rate(&mut self, rate: f64) {
        self.engine.command(Command::SetRate(rate));
    }

    pub fn select_audio_track(&mut self, id: u32) {
        self.selected_audio = Some(id);
        self.menu = Menu::None;
        self.engine.command(Command::SelectTrack {
            kind: TrackKind::Audio,
            id: Some(id),
        });
        if let Some(t) = self
            .embedded_tracks(TrackKind::Audio)
            .into_iter()
            .find(|t| t.id == id)
            .cloned()
        {
            self.toast_now(format!("Audio: {}", track_label(&t)));
        }
    }

    fn subtitle_cycle_list(&self) -> Vec<Selection> {
        let mut all: Vec<Selection> = self
            .embedded_tracks(TrackKind::Subtitle)
            .iter()
            .map(|t| Selection::Embedded(t.id))
            .collect();
        all.extend((0..self.subs.external.len()).map(Selection::External));
        all
    }

    /// Keyboard shortcuts of this module. Returns `None` when the action is not ours.
    pub fn subs_key(&mut self, action: Option<Action>) -> Option<Task<Message>> {
        if self.view != View::Player || self.settings_open || self.subs.search.open {
            return None;
        }
        let task = match action? {
            Action::SpeedDown => {
                self.set_speed(crate::speed::step(self.rate, -crate::speed::NUDGE));
                Task::none()
            }
            Action::SpeedUp => {
                self.set_speed(crate::speed::step(self.rate, crate::speed::NUDGE));
                Task::none()
            }
            Action::SpeedReset => {
                self.set_speed(1.0);
                Task::none()
            }
            Action::AudioDelayDown => {
                self.nudge_audio_delay(-AUDIO_DELAY_STEP);
                Task::none()
            }
            Action::AudioDelayUp => {
                self.nudge_audio_delay(AUDIO_DELAY_STEP);
                Task::none()
            }
            Action::SubDelayDown => {
                self.nudge_subtitle_delay(-SUB_DELAY_STEP);
                Task::none()
            }
            Action::SubDelayUp => {
                self.nudge_subtitle_delay(SUB_DELAY_STEP);
                Task::none()
            }
            Action::SubTrackNext => {
                let next = cycle_selection(self.subs.selection, &self.subtitle_cycle_list());
                self.select_subtitle(next, true)
            }
            Action::AudioTrackNext => {
                let audio = self.embedded_tracks(TrackKind::Audio);
                if audio.len() > 1 {
                    let i = audio
                        .iter()
                        .position(|t| Some(t.id) == self.selected_audio)
                        .map_or(0, |i| (i + 1) % audio.len());
                    let id = audio[i].id;
                    self.select_audio_track(id);
                }
                Task::none()
            }
            _ => return None,
        };
        Some(task)
    }

    fn search_params(&self) -> SearchParams {
        SearchParams {
            video: self.current.clone().filter(|p| is_local_video(p)),
            query: self.subs.search.query.clone(),
            language: self.subs.search.lang.0.to_owned(),
            preferred: preferred_subtitle_languages(&self.cfg, system_language().as_deref()),
            keys: self.keys(),
        }
    }

    pub fn keys(&self) -> Keys {
        Keys {
            opensubtitles: self.cfg.opensubtitles_key.0.clone(),
            subdl: self.cfg.subdl_key.0.clone(),
        }
    }

    pub fn has_search_keys(&self) -> bool {
        !self.cfg.opensubtitles_key.0.trim().is_empty() || !self.cfg.subdl_key.0.trim().is_empty()
    }

    fn open_search(&mut self) {
        self.menu = Menu::None;
        let first = !self.subs.search.open && self.subs.search.query.is_empty();
        self.subs.search.open = true;
        if first {
            let name = self
                .current
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.subs.search.query = kinora_subtitle::online::parse_release_name(&name).title;
        }
    }

    pub fn sub_update(&mut self, msg: SubMsg) -> Task<Message> {
        match msg {
            SubMsg::Select(selection) => return self.select_subtitle(selection, true),
            SubMsg::CycleSubtitle => {
                let next = cycle_selection(self.subs.selection, &self.subtitle_cycle_list());
                return self.select_subtitle(next, true);
            }
            SubMsg::SelectVideo(id) => {
                self.menu = Menu::None;
                self.subs.video_track = Some(id);
                self.engine.command(Command::SelectTrack {
                    kind: TrackKind::Video,
                    id: Some(id),
                });
            }
            SubMsg::LoadFile => {
                self.menu = Menu::None;
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .add_filter("Subtitles", &["srt", "ass", "ssa", "vtt"])
                            .add_filter("All files", &["*"])
                            .pick_file()
                            .await
                            .map(|f| f.path().to_path_buf())
                    },
                    |path| Message::Sub(SubMsg::FileChosen(path)),
                );
            }
            SubMsg::FileChosen(Some(path)) => return self.load_external(path, None),
            SubMsg::FileChosen(None) => {}
            SubMsg::Scanned(video, found) => {
                if self.subs.scanned.as_ref() == Some(&video) {
                    for ext in found {
                        self.subs.ensure_external(&ext.path, ext.lang);
                    }
                    self.subs.scan_done = true;
                }
            }
            SubMsg::Loaded { path, result } => {
                if self.subs.wanted.as_ref() != Some(&path) {
                    return Task::none();
                }
                self.subs.wanted = None;
                self.subs.loading = false;
                match result {
                    Ok(track) => {
                        self.subs.ext_path = Some(path);
                        self.subs.ext_track = Some(track);
                        self.subs.refresh(self.position);
                    }
                    Err(error) => {
                        self.subs.selection = Selection::Off;
                        self.subs.visible.clear();
                        self.toast_now(format!("Could not read that subtitle file. {error}"));
                    }
                }
            }
            SubMsg::Delay(0) | SubMsg::ResetDelay => self.nudge_subtitle_delay(0),
            SubMsg::Delay(delta) => self.nudge_subtitle_delay(delta),
            SubMsg::AudioDelay(0) | SubMsg::ResetAudioDelay => self.nudge_audio_delay(0),
            SubMsg::AudioDelay(delta) => self.nudge_audio_delay(delta),
            SubMsg::Tick => {
                self.subs.refresh(self.position);
            }
            SubMsg::OpenSearch => self.open_search(),
            SubMsg::CloseSearch => self.subs.search.open = false,
            SubMsg::Query(q) => self.subs.search.query = q,
            SubMsg::Language(lang) => self.subs.search.lang = lang,
            SubMsg::RunSearch => {
                if self.subs.search.busy != Busy::Idle {
                    return Task::none();
                }
                if !self.has_search_keys() {
                    return Task::none();
                }
                let search = &mut self.subs.search;
                search.request += 1;
                search.busy = Busy::Searching;
                search.results.clear();
                search.errors.clear();
                search.searched = false;
                let request = search.request;
                let params = self.search_params();
                return Task::perform(
                    async move {
                        blocking(move || online::run_search(&params))
                            .await
                            .unwrap_or_else(|| SearchOutcome {
                                errors: vec!["The search could not start.".into()],
                                ..SearchOutcome::default()
                            })
                    },
                    move |outcome| Message::Sub(SubMsg::SearchDone(request, Box::new(outcome))),
                );
            }
            SubMsg::SearchDone(request, outcome) => {
                let search = &mut self.subs.search;
                if request != search.request {
                    return Task::none();
                }
                search.busy = Busy::Idle;
                search.searched = true;
                search.results = outcome.results;
                search.errors = outcome.errors;
                if !outcome.quota.is_empty() {
                    search.quota = outcome.quota;
                }
            }
            SubMsg::Download(index) => {
                let search = &mut self.subs.search;
                if search.busy != Busy::Idle {
                    return Task::none();
                }
                let Some(result) = search.results.get(index).cloned() else {
                    return Task::none();
                };
                search.busy = Busy::Downloading(index);
                search.request += 1;
                let request = search.request;
                let video = self.current.clone().filter(|p| is_local_video(p));
                let keys = self.keys();
                return Task::perform(
                    async move {
                        blocking(move || online::run_download(&result, video.as_deref(), &keys))
                            .await
                            .unwrap_or_else(|| Err("The download could not start.".into()))
                    },
                    move |result| Message::Sub(SubMsg::Downloaded(request, Box::new(result))),
                );
            }
            SubMsg::Downloaded(request, result) => {
                if request != self.subs.search.request {
                    return Task::none();
                }
                self.subs.search.busy = Busy::Idle;
                match *result {
                    Ok(done) => {
                        if let Some((provider, quota)) = done.quota {
                            self.subs.search.quota.retain(|(p, _)| *p != provider);
                            self.subs.search.quota.push((provider, quota));
                        }
                        self.subs.search.open = false;
                        let lang = Some(done.language).filter(|l| l != "und");
                        let note = if done.in_cache {
                            " (saved in the Kinora cache)"
                        } else {
                            ""
                        };
                        let task = self.load_external(done.path, lang);
                        let text = format!("Subtitle downloaded{note}");
                        self.toast_now(text);
                        return task;
                    }
                    Err(error) => self.toast_now(error),
                }
            }
            SubMsg::SetText(field, value) => {
                match field {
                    TextField::SubtitleLanguages => self.cfg.subtitle_languages = value,
                    TextField::AudioLanguages => self.cfg.audio_languages = value,
                    TextField::OpenSubtitlesKey => {
                        self.cfg.opensubtitles_key.0 = value.trim().to_owned()
                    }
                    TextField::SubdlKey => self.cfg.subdl_key.0 = value.trim().to_owned(),
                }
                return self.save_cfg();
            }
            SubMsg::SetSize(size) => {
                self.cfg.subtitle_size = size;
                return self.save_cfg();
            }
        }
        Task::none()
    }
}

/// Wraps a [`MediaInfo`] lookup used by menus.
pub fn tracks_of(info: Option<&MediaInfo>, kind: TrackKind) -> Vec<&TrackInfo> {
    info.into_iter()
        .flat_map(|i| i.tracks.iter())
        .filter(|t| t.kind == kind)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_core::TrackInfo;
    use kinora_subtitle::{Cue, CueContent, Format, Span, TextCue, TextStyle};

    fn track(id: u32, kind: TrackKind, lang: Option<&str>, forced: bool) -> TrackInfo {
        TrackInfo {
            id,
            kind,
            codec: "subrip".into(),
            language: lang.map(str::to_owned),
            title: None,
            default: false,
            forced,
            channels: None,
            sample_rate: None,
            width: None,
            height: None,
        }
    }

    fn ext(name: &str, lang: Option<&str>) -> ExtSub {
        ExtSub {
            path: PathBuf::from(name),
            lang: lang.map(str::to_owned),
        }
    }

    fn langs(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn language_preferences() {
        let cfg = Config {
            subtitle_languages: "fr, Spanish eng".into(),
            ..Config::default()
        };
        assert_eq!(parse_languages(&cfg.subtitle_languages), ["fr", "es", "en"]);
        assert_eq!(
            preferred_subtitle_languages(&cfg, Some("de")),
            ["fr", "es", "en"]
        );
        let empty = Config::default();
        assert_eq!(
            preferred_subtitle_languages(&empty, Some("de")),
            ["de", "en"]
        );
        assert_eq!(preferred_subtitle_languages(&empty, Some("en")), ["en"]);
        assert_eq!(preferred_subtitle_languages(&empty, None), ["en"]);
        assert_eq!(language_name("eng"), "English");
        assert_eq!(language_name("xx"), "xx");
    }

    #[test]
    fn auto_select_prefers_language_then_sidecar_over_embedded() {
        let en = track(3, TrackKind::Subtitle, Some("eng"), false);
        let fr = track(4, TrackKind::Subtitle, Some("fre"), false);
        let forced = track(5, TrackKind::Subtitle, Some("eng"), true);
        let embedded = [&forced, &fr, &en];
        // Sidecar with the preferred language wins over the embedded track of that language.
        assert_eq!(
            choose_auto(
                &langs(&["en"]),
                &embedded,
                &[ext("a.fr.srt", Some("fr")), ext("a.en.srt", Some("en"))]
            ),
            Selection::External(1)
        );
        // No sidecar: embedded non-forced track, in preference order.
        assert_eq!(
            choose_auto(&langs(&["fr", "en"]), &embedded, &[]),
            Selection::Embedded(4)
        );
        assert_eq!(
            choose_auto(&langs(&["en"]), &embedded, &[]),
            Selection::Embedded(3)
        );
        // Forced-only tracks are not picked automatically.
        assert_eq!(
            choose_auto(&langs(&["en"]), &[&forced], &[]),
            Selection::Off
        );
        // Nothing for the language: off.
        assert_eq!(
            choose_auto(&langs(&["ja"]), &embedded, &[ext("a.en.srt", Some("en"))]),
            Selection::Off
        );
        // A lone language-less sidecar is used as a fallback.
        assert_eq!(
            choose_auto(&langs(&["ja"]), &[], &[ext("a.srt", None)]),
            Selection::External(0)
        );
        assert_eq!(choose_auto(&[], &[], &[]), Selection::Off);
    }

    #[test]
    fn audio_language_choice() {
        let a = track(1, TrackKind::Audio, Some("jpn"), false);
        let b = track(2, TrackKind::Audio, Some("eng"), false);
        assert_eq!(choose_audio(&langs(&["en"]), &[&a, &b]), Some(2));
        assert_eq!(choose_audio(&langs(&["de", "ja"]), &[&a, &b]), Some(1));
        assert_eq!(choose_audio(&langs(&["de"]), &[&a, &b]), None);
        assert_eq!(choose_audio(&[], &[&a, &b]), None);
    }

    #[test]
    fn cycling_wraps_through_off() {
        let all = [Selection::Embedded(3), Selection::External(0)];
        assert_eq!(
            cycle_selection(Selection::Off, &all),
            Selection::Embedded(3)
        );
        assert_eq!(
            cycle_selection(Selection::Embedded(3), &all),
            Selection::External(0)
        );
        assert_eq!(
            cycle_selection(Selection::External(0), &all),
            Selection::Off
        );
        assert_eq!(cycle_selection(Selection::Off, &[]), Selection::Off);
    }

    fn cue(start: Micros, end: Micros, text: &str) -> Cue {
        Cue {
            start,
            end,
            content: CueContent::Text(TextCue {
                spans: vec![Span {
                    text: text.into(),
                    style: TextStyle::default(),
                }],
                alignment: None,
            }),
        }
    }

    fn external(cues: Vec<Cue>) -> Subs {
        let mut subs = Subs::default();
        subs.external.push(ext("x.srt", None));
        subs.selection = Selection::External(0);
        subs.ext_track = Some(Arc::new(Track::new(Format::Srt, cues)));
        subs
    }

    fn shown(subs: &Subs) -> Vec<String> {
        subs.visible
            .iter()
            .map(|c| match &**c {
                RenderCue::Text(t) => t.spans.iter().map(|s| s.text.as_str()).collect(),
                RenderCue::Bitmap(_) => "<bitmap>".to_owned(),
            })
            .collect()
    }

    #[test]
    fn external_lookup_only_reports_changes_at_boundaries() {
        let mut subs = external(vec![
            cue(1_000_000, 2_000_000, "a"),
            cue(3_000_000, 4_000_000, "b"),
        ]);
        assert!(!subs.refresh(0), "nothing visible yet, nothing changed");
        assert_eq!(subs.next_change, Some(1_000_000));
        assert!(subs.refresh(1_500_000));
        assert_eq!(shown(&subs), ["a"]);
        assert_eq!(subs.next_change, Some(2_000_000));
        assert!(!subs.refresh(1_900_000), "still the same cue: no rebuild");
        assert!(subs.refresh(2_500_000));
        assert!(shown(&subs).is_empty());
        assert_eq!(subs.next_change, Some(3_000_000));
        assert!(subs.refresh(3_100_000));
        assert_eq!(shown(&subs), ["b"]);
        assert_eq!(subs.next_change, Some(4_000_000));
    }

    #[test]
    fn subtitle_delay_shifts_cues_and_deadlines() {
        let mut subs = external(vec![cue(1_000_000, 2_000_000, "a")]);
        subs.set_delay(500_000);
        assert!(!subs.refresh(1_200_000), "delayed cue is not due yet");
        assert_eq!(subs.next_change, Some(1_500_000));
        assert!(subs.refresh(1_600_000));
        assert_eq!(shown(&subs), ["a"]);
        assert_eq!(subs.next_change, Some(2_500_000));
        subs.set_delay(-500_000);
        assert!(subs.refresh(600_000));
        assert_eq!(shown(&subs), ["a"]);
        subs.set_delay(MAX_DELAY * 5);
        assert_eq!(subs.delay, MAX_DELAY);
    }

    #[test]
    fn deadline_scales_with_playback_rate() {
        let mut subs = external(vec![cue(2_000_000, 3_000_000, "a")]);
        subs.refresh(0);
        assert_eq!(subs.next_deadline(0, 1.0), Some(Duration::from_secs(2)));
        assert_eq!(subs.next_deadline(0, 2.0), Some(Duration::from_secs(1)));
        assert_eq!(
            subs.next_deadline(1_999_999, 1.0),
            Some(Duration::from_millis(8))
        );
    }

    fn text_event(start: Micros, end: Micros, text: &str) -> kinora_core::SubtitleEvent {
        kinora_core::SubtitleEvent {
            start,
            end,
            payload: kinora_core::SubtitlePayload::Text(
                format!("0,0,Default,,0,0,0,,{text}"),
                true,
            ),
        }
    }

    fn bitmap_event(start: Micros, with_rect: bool) -> kinora_core::SubtitleEvent {
        let rects = if with_rect {
            vec![kinora_core::SubtitleRect {
                x: 0,
                y: 0,
                w: 1,
                h: 1,
                rgba: vec![255; 4],
            }]
        } else {
            vec![]
        };
        kinora_core::SubtitleEvent {
            start,
            end: Micros::MAX,
            payload: kinora_core::SubtitlePayload::Bitmap {
                rects,
                canvas_w: 1920,
                canvas_h: 1080,
            },
        }
    }

    #[test]
    fn embedded_text_and_generation_reset() {
        let mut subs = Subs {
            selection: Selection::Embedded(2),
            ..Subs::default()
        };
        subs.absorb(SubBatch {
            generation: 1,
            header: Some(String::new()),
            events: vec![text_event(1_000_000, 2_000_000, "hi")],
        });
        assert!(subs.refresh(1_500_000));
        assert_eq!(shown(&subs), ["hi"]);
        assert!(subs.refresh(2_000_000));
        subs.absorb(SubBatch {
            generation: 2,
            header: None,
            events: vec![],
        });
        assert!(
            subs.embedded.is_empty(),
            "a seek or track switch drops buffered cues"
        );
    }

    #[test]
    fn embedded_bitmaps_replace_each_other_and_clear() {
        let mut subs = Subs {
            selection: Selection::Embedded(2),
            ..Subs::default()
        };
        subs.absorb(SubBatch {
            generation: 1,
            header: None,
            events: vec![
                bitmap_event(1_000_000, true),
                bitmap_event(3_000_000, false),
                bitmap_event(5_000_000, true),
            ],
        });
        assert!(!subs.refresh(500_000));
        assert!(subs.refresh(2_000_000));
        assert_eq!(shown(&subs), ["<bitmap>"]);
        assert!(subs.refresh(3_500_000), "the empty event clears the screen");
        assert!(shown(&subs).is_empty());
        assert!(subs.refresh(6_000_000));
        assert_eq!(shown(&subs), ["<bitmap>"]);
    }

    #[test]
    fn events_are_ignored_unless_an_embedded_track_is_selected() {
        let mut subs = Subs::default();
        subs.absorb(SubBatch {
            generation: 1,
            header: None,
            events: vec![text_event(0, 1_000_000, "x")],
        });
        assert!(subs.embedded.is_empty());
    }

    #[test]
    fn labels() {
        let mut t = track(1, TrackKind::Audio, Some("jpn"), false);
        assert_eq!(track_label(&t), "Japanese");
        t.title = Some("Commentary".into());
        assert_eq!(track_label(&t), "Japanese · Commentary");
        t.language = None;
        assert_eq!(track_label(&t), "Commentary");
        t.title = None;
        assert_eq!(track_label(&t), "Track 1");
        assert_eq!(channel_label(6), "5.1");
        assert_eq!(delay_label(-150_000), "-150 ms");
        assert_eq!(delay_label(50_000), "+50 ms");
        assert_eq!(delay_label(0), "+0 ms");
    }
}
