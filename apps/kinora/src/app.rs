//! Application state, messages, update logic and subscriptions.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use iced::futures::StreamExt;
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::{Point, Size, Subscription, Task, event, window};
use kinora_core::{Command, Event as CoreEvent, MediaInfo, Micros, PlaybackState};
use kinora_image::{MediaKind, media_kind};
use kinora_theme::{Catalog, Layout, TitleBar};

use crate::config::{self, Config, Geometry, Recent};
use crate::engine::{Engine, RealEngine, Wake};
use crate::keymap::{Action, Keymap, Scope};
use crate::photo::PhotoState;
use crate::style::Tokens;

mod appearance;
mod extra;
mod live;
pub(crate) mod net;
mod rt;
mod tier;
mod together;
pub use appearance::Msg as AppearanceMsg;
pub use extra::{Msg as ExtraMsg, URL_INPUT_ID};
pub use rt::{Msg as RtMsg, Participant, TileAct, cam_tier_label, mode_label, tier_label};
pub use rt::{PolicyEdit, projected_upload_kbps};
pub use together::{Msg as TogetherMsg, NetEdit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Home,
    Player,
    Photo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    None,
    Speed,
    Quick,
    Volume,
    Chapters,
    Audio,
    Subtitles,
    /// Microphone, speaker and camera pickers (Watch Together).
    Devices,
    /// Movie quality chip (Watch Together viewers).
    Quality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Appearance,
    Playback,
    Shortcuts,
    Subtitles,
    Audio,
    Together,
    Privacy,
}

#[derive(Debug, Clone)]
pub enum Message {
    RetryDecoder,
    WindowId(Option<window::Id>),
    Frame(Instant),
    MediaReady,
    Photo(crate::photo::Msg),
    FontLoaded(bool),
    Tick(Instant),
    Key(Key, Modifiers),
    KeyUp(Key, Modifiers),
    Keybinds(crate::ui::keybinds::Msg),
    CursorMoved(Point),
    WinResized(Size),
    WinMoved(Point),
    WinMaximized(bool),
    WinFocused(bool),
    FileHover(bool),
    FileDropped(PathBuf),
    CloseRequested,
    CatalogLoaded(Box<(Catalog, Vec<String>)>),
    RecentsLoaded(Vec<Recent>),
    PostersLoaded(Vec<(PathBuf, iced::widget::image::Handle)>),
    PickFile,
    PickedFiles(Vec<PathBuf>),
    AddFiles,
    Open(PathBuf),
    OpenRecent(usize),
    ClearRecent,
    QueuePlay(usize),
    TogglePause,
    SeekStart(f32),
    SeekDrag(f32),
    SeekEnd(f32, Option<f32>),
    SeekHover(Option<f32>),
    SeekFocus(bool),
    SeekChapter(Micros),
    SelectAudio(u32),
    SeekBy(i64),
    Next,
    Prev,
    SetVolume(f32),
    /// Mouse wheel over the video or the speaker: one notch is 5 %.
    VolumeWheel(iced::mouse::ScrollDelta),
    ToggleMute,
    SetRate(f64),
    ToggleFullscreen,
    TogglePin,
    ToggleRemaining,
    ToggleMenu(Menu),
    CloseMenus,
    SetTheme(String),
    SetLayout(String),
    CycleLayout,
    ToggleTogether,
    ToggleSidebar,
    OpenSettings(bool),
    SettingsTab(Tab),
    ToggleReducedMotion,
    SystemReducedMotion(bool),
    ChatChanged(String),
    SetBicubic(bool),
    WinMinimize,
    WinMaximize,
    WinClose,
    WinDrag,
    WinResize(window::Direction),
    OverChrome(bool),
    VideoDown,
    VideoUp,
    Toast(String),
    Noop,
    Sub(crate::subs::SubMsg),
    Appearance(appearance::Msg),
    Extra(extra::Msg),
    Together(together::Msg),
    Net(net::Msg),
    Rt(rt::Msg),
    #[cfg(debug_assertions)]
    ScreenshotSaved(Result<PathBuf, String>),
}

#[derive(Debug)]
pub struct App {
    pub cfg: Config,
    pub catalog: Catalog,
    pub tokens: Tokens,
    iced_theme: iced::Theme,
    pub view: View,
    pub win: Option<window::Id>,
    pub win_size: Size,
    pub win_pos: Option<Point>,
    pub decorated: bool,
    pub fullscreen: bool,
    pub maximized: bool,
    /// Last known cursor position inside the window (logical px).
    cursor: Point,
    /// Where a press on the video started; becomes a window drag once the cursor moves.
    video_press: Option<Point>,

    pub engine: Box<dyn Engine>,
    pub info: Option<MediaInfo>,
    pub title: String,
    pub current: Option<PathBuf>,
    pub state: PlaybackState,
    pub position: Micros,
    pub buffered: Micros,
    pub frame_size: Option<(u32, u32)>,
    /// Chapter start times (excluding 0), sorted; drawn as seek-bar splits.
    pub chapter_starts: Vec<Micros>,
    pub rate: f64,
    pub timecode: [String; 3],
    timecode_secs: [i64; 3],
    pub selected_audio: Option<u32>,
    pub subs: crate::subs::Subs,
    pub pending_resume: Option<Micros>,
    events: Vec<CoreEvent>,
    wake: Wake,
    pub(crate) wake_tx: async_channel::Sender<()>,
    startup: crate::Startup,
    first_window_frame: bool,
    pub(crate) prewarm_video: bool,
    video_opened_at: Option<Instant>,
    pub ph: PhotoState,

    pub recents: Vec<Recent>,
    pub queue: Vec<PathBuf>,
    pub home_error: Option<String>,

    pub now: Instant,
    pub last_activity: Instant,
    pub over_chrome: bool,
    pub scrubbing: bool,
    pub hover_seek: Option<f32>,
    pub seek_focus: bool,
    pub show_remaining: bool,
    pub menu: Menu,
    pub sidebar_open: bool,
    pub together_open: bool,
    pub settings_open: bool,
    pub tab: Tab,
    pub file_hover: bool,
    pub toast: Option<(String, Instant)>,
    pub chat_input: String,
    window_focused: bool,
    chrome: Chrome,
    system_reduced_motion: bool,
    fonts_pending: usize,
    recents_ready: bool,
    posters_ready: bool,
    pub posters: crate::poster::PosterCache,
    pub ap: appearance::State,
    pub ex: extra::State,
    pub keymap: Keymap,
    pub kb: crate::ui::keybinds::Editor,
    pub tg: together::State,
    pub net_draft: net::Draft,
    pub rt: rt::State,
    #[cfg(debug_assertions)]
    screenshot: Option<PathBuf>,
    #[cfg(debug_assertions)]
    screenshot_view: Option<String>,
    /// Debug aid: keep the playback controls visible (`KINORA_DEBUG_ACTIONS=hold`).
    #[cfg(debug_assertions)]
    pub debug_hold: bool,
}

#[derive(Debug)]
struct Chrome {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
}

impl Chrome {
    fn at(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let ratio = (now.saturating_duration_since(self.start).as_secs_f32()
            / self.duration.as_secs_f32())
        .min(1.0);
        self.from + (self.to - self.from) * ratio
    }

    fn moving(&self, now: Instant) -> bool {
        self.from != self.to && now.saturating_duration_since(self.start) < self.duration
    }
}

/// Size and position of the window for a layout: Mini remembers its own geometry (falling back to
/// the normal window's), everything else uses the saved player window.
fn saved_geometry(cfg: &Config, layout: &Layout) -> Option<Geometry> {
    if layout.window.borderless {
        cfg.mini_window
            .filter(|_| layout.window.remember_geometry)
            .or(cfg.window)
    } else {
        cfg.window
    }
}

pub fn window_settings(cfg: &Config, layout: &Layout) -> window::Settings {
    let frameless = layout.window.borderless;
    let geo = saved_geometry(cfg, layout);
    let (dw, dh) = (
        layout.window.default_width.unwrap_or(1100),
        layout.window.default_height.unwrap_or(650),
    );
    let size = geo.map_or(Size::new(dw as f32, dh as f32), |g| Size::new(g.w, g.h));
    let position = match geo {
        Some(Geometry {
            x: Some(x),
            y: Some(y),
            ..
        }) => window::Position::Specific(Point::new(x, y)),
        _ => window::Position::Centered,
    };
    window::Settings {
        size,
        position,
        min_size: Some(Size::new(
            layout.window.min_width as f32,
            layout.window.min_height as f32,
        )),
        decorations: layout.window.title_bar == TitleBar::System && !frameless,
        resizable: true,
        transparent: true,
        icon: window::icon::from_rgba(
            include_bytes!(concat!(env!("OUT_DIR"), "/logo.rgba")).to_vec(),
            64,
            64,
        )
        .ok(),
        level: level_for(cfg.always_on_top),
        exit_on_close_request: false,
        // Publish a stable application id so the compositor can associate the
        // window with io.github.sudiptacmd.Kinora.desktop. Without this, Wayland
        // app_id and X11 WM_CLASS are empty, which makes GNOME (Dash to Dock)
        // fall back to a generic icon even though the launcher entry is correct.
        #[cfg(target_os = "linux")]
        platform_specific: window::settings::PlatformSpecific {
            application_id: String::from("io.github.sudiptacmd.Kinora"),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn level_for(pinned: bool) -> window::Level {
    if pinned {
        window::Level::AlwaysOnTop
    } else {
        window::Level::Normal
    }
}

pub fn fmt_time(us: Micros) -> String {
    let s = (us.max(0) / 1_000_000) as u64;
    let (h, m, sec) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m:02}:{sec:02}")
    }
}

impl App {
    pub fn boot(cfg: Config, catalog: Catalog, startup: crate::Startup) -> (Self, Task<Message>) {
        let theme = catalog.theme(&cfg.theme).unwrap_or(&catalog.themes[0]);
        let tokens = crate::appearance::tokens(theme, &cfg);
        let layout = catalog
            .layout(&cfg.layout)
            .unwrap_or(&catalog.layouts[0])
            .clone();
        let ws = window_settings(&cfg, &layout);
        let now = Instant::now();
        let keymap = Keymap::from_overrides(&cfg.keybinds);
        let (wake_tx, wake_rx) = async_channel::bounded(1);
        let (redraw_tx, redraw_rx) = async_channel::bounded(1);
        let mut engine = Box::new(RealEngine::new(wake_tx.clone(), redraw_tx));
        engine.command(Command::SetVolume(cfg.volume));
        engine.command(Command::SetMuted(cfg.muted));
        let ap = appearance::State::new(&cfg);
        let cfg_rt = cfg.rt.clone();
        let cfg_net = cfg.together_net;
        let cfg_prefetch = cfg.together_prefetch;
        let code_server = cfg.together_code_server.clone();
        let mut app = App {
            decorated: ws.decorations,
            win_size: ws.size,
            win_pos: None,
            fullscreen: false,
            maximized: false,
            cursor: Point::ORIGIN,
            video_press: None,
            cfg,
            catalog,
            tokens,
            iced_theme: tokens.iced_theme(),
            view: View::Home,
            win: None,
            engine,
            info: None,
            title: String::new(),
            current: None,
            state: PlaybackState::Idle,
            position: 0,
            buffered: 0,
            frame_size: None,
            chapter_starts: Vec::new(),
            rate: 1.0,
            timecode: [fmt_time(0), fmt_time(0), fmt_time(0)],
            timecode_secs: [0; 3],
            selected_audio: None,
            subs: crate::subs::Subs::default(),
            pending_resume: None,
            events: Vec::new(),
            wake: Wake(wake_rx),
            ap,
            ex: extra::State::new(wake_tx.clone()),
            keymap,
            kb: Default::default(),
            net_draft: net::Draft::new(&cfg_net),
            tg: together::State::new(cfg_net, cfg_prefetch, &code_server),
            rt: rt::State::new(&cfg_rt),
            wake_tx,
            startup,
            first_window_frame: true,
            prewarm_video: false,
            video_opened_at: None,
            ph: PhotoState::default(),
            recents: Vec::new(),
            queue: Vec::new(),
            home_error: None,
            now,
            last_activity: now,
            over_chrome: false,
            scrubbing: false,
            hover_seek: None,
            seek_focus: false,
            show_remaining: false,
            menu: Menu::None,
            sidebar_open: layout.sidebar.enabled,
            together_open: false,
            settings_open: false,
            tab: Tab::Appearance,
            file_hover: false,
            toast: None,
            chat_input: String::new(),
            window_focused: true,
            chrome: Chrome {
                from: 1.0,
                to: 1.0,
                start: now,
                duration: Duration::ZERO,
            },
            system_reduced_motion: false,
            fonts_pending: 1,
            recents_ready: false,
            posters_ready: false,
            posters: crate::poster::PosterCache::default(),
            #[cfg(debug_assertions)]
            screenshot: std::env::var_os("KINORA_SCREENSHOT").map(PathBuf::from),
            #[cfg(debug_assertions)]
            screenshot_view: None,
            #[cfg(debug_assertions)]
            debug_hold: false,
        };
        #[cfg(debug_assertions)]
        if app.screenshot.is_some() {
            app.screenshot_view = std::env::var("KINORA_SCREENSHOT_VIEW").ok();
            app.settings_open = app.screenshot_view.as_deref() == Some("settings");
        }
        app.refresh_chrome();
        startup.phase("application initialized");
        // Redraw the retained view when a picture is ready, without an application message
        // that would rebuild the widget tree. The channel can coalesce pending redraws.
        let redraw = Task::stream(redraw_rx).then(|()| {
            iced_runtime::task::effect(iced_runtime::Action::Window(
                iced_runtime::window::Action::RedrawAll,
            ))
        });
        (
            app,
            Task::batch([window::oldest().map(Message::WindowId), redraw]),
        )
    }

    // Iced delivers the redraw subscription message through its event loop, after
    // presenting the frame. Keep startup work out of that first redraw.
    fn after_first_paint(&mut self) -> Task<Message> {
        self.prewarm_video = true;
        self.subs.initialize(&self.cfg);
        #[cfg(feature = "ffmpeg")]
        kinora_media::remote::warm_local_decoder();
        let together_boot = self.together_boot_task();
        let mut tasks = vec![
            together_boot,
            iced::font::load(include_bytes!("../assets/fonts/Manrope-SemiBold.ttf").as_slice())
                .map(|result| Message::FontLoaded(result.is_ok())),
            Task::perform(crate::bg::run(config::load_recent), |recent| {
                Message::RecentsLoaded(recent.unwrap_or_default())
            }),
            Task::perform(crate::bg::run(config::system_reduced_motion), |reduced| {
                Message::SystemReducedMotion(reduced.unwrap_or_default())
            }),
            self.extra_boot_task(),
            Task::perform(
                crate::bg::run(|| match config::config_dir() {
                    Some(d) => Catalog::with_user_dir(&d),
                    None => (Catalog::builtin(), Vec::new()),
                }),
                |r| {
                    r.map_or(Message::Noop, |catalog| {
                        Message::CatalogLoaded(Box::new(catalog))
                    })
                },
            ),
        ];
        if let Some(p) = std::env::args_os().nth(1) {
            tasks.push(Task::done(Message::Open(PathBuf::from(p))));
        } else {
            // Home-screen screenshots: scripted actions (settings tabs, toasts) run right away.
            #[cfg(debug_assertions)]
            tasks.push(self.run_debug_actions());
        }
        Task::batch(tasks)
    }

    // ---- derived state -------------------------------------------------------------------

    pub fn layout(&self) -> &Layout {
        self.catalog
            .layout(&self.cfg.layout)
            .unwrap_or(&self.catalog.layouts[0])
    }

    /// Frameless layout (Mini): no OS decorations, so Kinora draws the window buttons and resize grips.
    pub fn frameless(&self) -> bool {
        self.layout().window.borderless
    }

    pub fn is_pinned(&self) -> bool {
        self.cfg.always_on_top
    }

    pub fn duration(&self) -> Micros {
        self.info.as_ref().and_then(|i| i.duration).unwrap_or(0)
    }

    pub fn playing(&self) -> bool {
        self.state == PlaybackState::Playing
    }

    pub fn has_nav(&self) -> bool {
        self.queue.len() > 1 || self.info.as_ref().is_some_and(|i| i.chapters.len() > 1)
    }

    /// Controls float over the video (vs docked below it).
    pub fn overlay_controls(&self) -> bool {
        self.fullscreen || self.layout().controls.placement == kinora_theme::Placement::Overlay
    }

    /// The window clear supplies the black letterbox bars when the canvas fills the window.
    pub fn video_clears_window(&self) -> bool {
        self.view == View::Player
            && !self.settings_open
            && self.overlay_controls()
            && (!self.frameless() || self.fullscreen || self.maximized)
            && (!self.together_open || self.panel_floating())
            && (!self.sidebar_open || self.fullscreen || !self.layout().sidebar.enabled)
    }

    fn autohide(&self) -> bool {
        self.fullscreen || self.layout().controls.auto_hide
    }

    pub fn chrome_alpha(&self) -> f32 {
        self.chrome.at(self.now)
    }

    fn chrome_hold_free(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.debug_hold {
            return false;
        }
        !(self.over_chrome
            || self.scrubbing
            || self.menu != Menu::None
            || self.seek_focus
            || self.subs.search.open)
    }

    fn refresh_chrome(&mut self) {
        let hold = !self.chrome_hold_free();
        let show = !self.autohide()
            || !self.playing()
            || hold
            || self.now.saturating_duration_since(self.last_activity)
                < Duration::from_millis(self.tokens.autohide_ms.into());
        let target = f32::from(show);
        let duration = if self
            .cfg
            .reduced_motion
            .unwrap_or(self.system_reduced_motion)
            || self.view != View::Player
            || self.settings_open
        {
            0
        } else if show {
            self.tokens.fast_ms
        } else {
            self.tokens.normal_ms
        };
        if target != self.chrome.to || (duration == 0 && self.chrome.moving(self.now)) {
            self.chrome = Chrome {
                from: self.chrome_alpha(),
                to: target,
                start: self.now,
                duration: Duration::from_millis(duration.into()),
            };
        }
    }

    pub fn chapter(&self, at: Micros) -> Option<&str> {
        self.info
            .as_ref()?
            .chapters
            .iter()
            .rev()
            .find(|c| c.start <= at)
            .map(|c| c.title.as_str())
    }

    pub fn motion_label(&self) -> &'static str {
        match self.cfg.reduced_motion {
            None => "Follow system",
            Some(true) => "On",
            Some(false) => "Off",
        }
    }

    pub fn seekable(&self) -> bool {
        self.info
            .as_ref()
            .is_some_and(|i| i.seekable && self.duration() > 0)
    }

    fn refresh_timecode(&mut self) {
        let duration = self.duration();
        let times = [
            self.position,
            duration,
            duration.saturating_sub(self.position),
        ];
        for ((label, second), us) in self
            .timecode
            .iter_mut()
            .zip(&mut self.timecode_secs)
            .zip(times)
        {
            let next = us.max(0) / 1_000_000;
            if next != *second {
                *second = next;
                *label = fmt_time(us);
            }
        }
    }

    pub fn aspect(&self) -> f32 {
        match self.frame_size {
            Some((w, h)) if h > 0 => w as f32 / h as f32,
            _ => self
                .info
                .as_ref()
                .filter(|i| i.height > 0)
                .map_or(16.0 / 9.0, |i| i.width as f32 / i.height as f32),
        }
    }

    pub fn title_text(&self) -> &str {
        if self.view != View::Home && !self.title.is_empty() {
            &self.title
        } else {
            "Kinora"
        }
    }

    pub fn window_title(&self) -> String {
        if self.view != View::Home && !self.title.is_empty() {
            format!("{} - Kinora", self.title)
        } else {
            "Kinora".into()
        }
    }

    pub fn iced_theme(&self) -> iced::Theme {
        self.iced_theme.clone()
    }

    // ---- helpers ---------------------------------------------------------------------------

    fn poke(&mut self) {
        let n = Instant::now();
        self.now = n;
        self.last_activity = n;
    }

    fn cmd(&mut self, c: Command) {
        self.engine.command(c);
        self.sync_engine();
    }

    fn read_position(&mut self) {
        if let Some(info) = &self.info {
            self.position = self
                .engine
                .position()
                .min(info.duration.unwrap_or(Micros::MAX));
        }
    }

    /// Pull any newer frame, position and events from the engine.
    fn sync_engine(&mut self) {
        if self.frame_size.is_none()
            && let (_, Some(f)) = self.engine.frames().snapshot()
        {
            tracing::info!(pts_us = f.pts, width = f.width, height = f.height, format = ?f.format, "first video frame ready");
            self.frame_size = Some((f.width, f.height));
        }
        self.read_position();
        if let Some(buffered) = self.engine.buffered() {
            self.buffered = buffered;
        }
        let mut evs = std::mem::take(&mut self.events);
        self.engine.poll_events(&mut evs);
        for e in evs.drain(..) {
            match e {
                CoreEvent::Opened(info) => {
                    if let Some(title) = &info.title {
                        self.title.clone_from(title);
                    }
                    self.selected_audio = info
                        .tracks
                        .iter()
                        .find(|track| track.kind == kinora_core::TrackKind::Audio)
                        .map(|track| track.id);
                    let d = info.duration.unwrap_or(0);
                    self.chapter_starts = info
                        .chapters
                        .iter()
                        .map(|c| c.start)
                        .filter(|&s| s > 0 && s < d)
                        .collect();
                    self.chapter_starts.sort_unstable();
                    self.chapter_starts.dedup();
                    self.info = Some(info);
                    self.subs_on_opened();
                    self.together_on_opened();
                    if let Some(p) = self.pending_resume.take() {
                        self.apply_resume(p);
                    }
                    if self.tg.tier.hold_until.is_none() {
                        self.engine.command(Command::Play);
                    }
                }
                CoreEvent::StateChanged(s) => {
                    if s == PlaybackState::Paused {
                        self.extra_on_paused();
                    }
                    self.state = s;
                }
                CoreEvent::Error(m) => {
                    tracing::warn!(error = %m, "playback error");
                    if self.tier_open_failed() {
                        // The tier chosen at join did not open; the original is tried instead.
                        continue;
                    }
                    let m = friendly_error(&m, self.current.as_deref());
                    self.home_error = Some(m.clone());
                    self.toast = Some((m, Instant::now()));
                }
                CoreEvent::EndOfStream => {
                    tracing::info!("end of stream");
                    self.extra_on_end();
                }
                CoreEvent::Buffered { until } => self.buffered = until,
                CoreEvent::Position(_) => {}
            }
        }
        self.events = evs;
        self.subs_sync();
        self.extra_on_sync();
        self.refresh_timecode();
    }

    pub(crate) fn save_config(&self) -> Task<Message> {
        let cfg = self.cfg.clone();
        Task::perform(async move { cfg.save() }, |_| Message::Noop)
    }

    fn save_recents(&mut self) -> Task<Message> {
        let Some(cur) = &self.current else {
            return Task::none();
        };
        if self.together_is_remote() {
            // A friend's stream is never remembered on this computer.
            return Task::none();
        }
        let (pos, dur) = (self.position, self.duration());
        // Do not resume at the very start or the very end.
        let pos = if pos < 5_000_000 || pos > dur - 10_000_000 {
            0
        } else {
            pos
        };
        let entry = Recent {
            path: cur.clone(),
            title: self.title.clone(),
            pos,
            duration: dur,
        };
        self.recents.retain(|r| r.path != *cur);
        self.recents.insert(0, entry);
        self.recents.truncate(config::MAX_RECENT);
        let list = self.recents.clone();
        Task::perform(async move { config::save_recent(&list) }, |_| Message::Noop)
    }

    fn store_geometry(&mut self, pip: bool) {
        let g = Geometry {
            w: self.win_size.width,
            h: self.win_size.height,
            x: self.win_pos.map(|p| p.x),
            y: self.win_pos.map(|p| p.y),
        };
        if self.fullscreen {
            return;
        }
        if pip {
            if self.layout().window.remember_geometry {
                self.cfg.mini_window = Some(g);
            }
        } else {
            self.cfg.window = Some(g);
        }
    }

    fn set_level(&self) -> Task<Message> {
        match self.win {
            Some(id) => window::set_level(id, level_for(self.is_pinned())),
            None => Task::none(),
        }
    }

    fn apply_layout(&mut self, was_frameless: bool) -> Task<Message> {
        let Some(id) = self.win else {
            return Task::none();
        };
        let l = self.layout().clone();
        let frameless = l.window.borderless;
        let mut tasks = Vec::new();
        let want_dec = l.window.title_bar == TitleBar::System && !frameless;
        if want_dec != self.decorated {
            tasks.push(window::toggle_decorations(id));
            self.decorated = want_dec;
        }
        tasks.push(window::set_min_size(
            id,
            Some(Size::new(
                l.window.min_width as f32,
                l.window.min_height as f32,
            )),
        ));
        tasks.push(window::set_level(id, level_for(self.cfg.always_on_top)));
        if frameless != was_frameless {
            // Entering Mini keeps the current window unless Mini has its own remembered geometry;
            // leaving it restores the full player's.
            let geo = if frameless {
                self.cfg.mini_window.filter(|_| l.window.remember_geometry)
            } else {
                self.cfg.window
            };
            if let Some(g) = geo {
                let size = Size::new(g.w, g.h);
                self.win_size = size;
                tasks.push(window::resize(id, size));
                if let (Some(x), Some(y)) = (g.x, g.y) {
                    tasks.push(window::move_to(id, Point::new(x, y)));
                }
            }
            self.menu = Menu::None;
        }
        Task::batch(tasks)
    }

    pub fn decoder_failed(&self) -> bool {
        #[cfg(feature = "ffmpeg")]
        if self.view == View::Player && self.state == PlaybackState::Error {
            return self.home_error.as_deref() == Some(kinora_media::remote::DECODER_STOPPED);
        }
        false
    }

    fn open_media(&mut self, path: PathBuf) -> Task<Message> {
        let synthetic = path.to_string_lossy().starts_with("synthetic://");
        let remote = crate::urls::is_url(&path);
        if !synthetic && !remote && crate::urls::looks_like_uri(&path) {
            let msg = "That kind of link isn't supported. Use http, https, rtsp, rtmp or srt."
                .to_string();
            self.home_error = Some(msg.clone());
            self.toast = Some((msg, Instant::now()));
            return Task::none();
        }
        if !synthetic && !remote && !path.is_file() {
            let msg = format!(
                "Can't find {}. Check the path and try again.",
                path.display()
            );
            self.home_error = Some(msg.clone());
            self.toast = Some((msg, Instant::now()));
            return Task::none();
        }
        let save = Task::batch([self.save_recents(), self.extra_before_open()]);
        self.home_error = None;
        self.toast = None;
        self.close_photo();
        self.current = Some(path.clone());
        self.info = None;
        self.selected_audio = None;
        self.hover_seek = None;
        self.seek_focus = false;
        self.scrubbing = false;
        self.over_chrome = false;
        self.menu = Menu::None;
        self.frame_size = None;
        self.video_opened_at = None;
        self.chapter_starts.clear();
        self.position = 0;
        self.buffered = 0;
        self.refresh_timecode();
        self.settings_open = false;
        self.poke();
        if media_kind(&path) == Some(MediaKind::Photo) {
            self.engine.close();
            self.state = PlaybackState::Idle;
            self.view = View::Photo;
            #[cfg(debug_assertions)]
            if self.screenshot_view.as_deref() == Some("photo") {
                self.ph.info_open = true;
            }
            let photo = self.photo_open(path);
            return Task::batch([save, photo]);
        }
        self.pending_resume = None;
        let extra = self.extra_begin_media(&path);
        self.state = PlaybackState::Loading;
        self.view = View::Player;
        self.video_opened_at = Some(Instant::now());
        let scan = self.subs_on_open(&path);
        self.together_engine_open(&path);
        self.title = if remote {
            crate::urls::display_title(&path.to_string_lossy())
        } else {
            path.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        self.sync_engine();
        #[cfg(debug_assertions)]
        match self.screenshot_view.as_deref() {
            Some("cinema") => self.menu = Menu::Quick,
            Some("together") => self.together_open = true,
            Some("playlist") => self.sidebar_open = true,
            _ => {}
        }
        Task::batch([save, scan, extra])
    }

    fn queue_index(&self) -> Option<usize> {
        let cur = self.current.as_ref()?;
        self.queue.iter().position(|p| p == cur)
    }

    fn goto_chapter(&mut self, forward: bool) {
        let Some(info) = &self.info else { return };
        let pos = self.position;
        let target = if forward {
            info.chapters
                .iter()
                .map(|c| c.start)
                .find(|s| *s > pos + 1_000_000)
        } else {
            info.chapters
                .iter()
                .map(|c| c.start)
                .rev()
                .find(|s| *s < pos - 3_000_000)
        };
        let to = target.unwrap_or(if forward { self.duration() } else { 0 });
        self.cmd(Command::Seek { to, exact: true });
    }

    fn seek_frac(&mut self, f: f32, exact: bool) {
        let to = (f.clamp(0.0, 1.0) as f64 * self.duration() as f64) as Micros;
        self.cmd(Command::Seek { to, exact });
    }

    fn set_volume(&mut self, v: f32) {
        self.cfg.volume = v.clamp(0.0, 1.0);
        if self.cfg.volume > 0.0 {
            self.cfg.muted = false;
        }
        self.engine.command(Command::SetVolume(self.cfg.volume));
        self.engine.command(Command::SetMuted(self.cfg.muted));
    }

    fn toggle_fullscreen(&mut self) -> Task<Message> {
        let Some(id) = self.win else {
            return Task::none();
        };
        if !self.fullscreen {
            self.store_geometry(self.frameless());
        }
        self.fullscreen = !self.fullscreen;
        self.poke();
        window::set_mode(
            id,
            if self.fullscreen {
                window::Mode::Fullscreen
            } else {
                window::Mode::Windowed
            },
        )
    }

    /// Which shortcut scope the current view uses.
    pub(crate) fn key_scope(&self) -> Scope {
        match self.view {
            View::Home => Scope::Home,
            View::Player => Scope::Player,
            View::Photo => Scope::Photo,
        }
    }

    fn key(&mut self, key: Key, mods: Modifiers) -> Task<Message> {
        self.poke();
        // Recording a new shortcut: the key belongs to the editor, nothing else fires.
        if self.kb_recording() {
            return self.kb_key(&key, mods);
        }
        if key == Key::Named(Named::Tab) {
            self.seek_focus = !mods.shift()
                && self.view == View::Player
                && !self.settings_open
                && self.seekable();
            return if mods.shift() {
                iced::widget::operation::focus_previous()
            } else {
                iced::widget::operation::focus_next()
            };
        }
        let action = self.keymap.lookup(self.key_scope(), &key, mods);
        if let Some(task) = self.rt_key(&key, mods) {
            return task;
        }
        if let Some(task) = action.and_then(|a| self.rt_action(a)) {
            return task;
        }
        if let Some(task) = self.subs_key(action) {
            return task;
        }
        if let Some(task) = self.extra_key(&key, action) {
            return task;
        }
        if let Some(task) = self.photo_key(&key, action) {
            return task;
        }
        let Some(action) = action else {
            return Task::none();
        };
        let player = self.view == View::Player;
        match action {
            Action::PlayPause if player => self.cmd(Command::TogglePause),
            Action::SeekBack if player => self.cmd(Command::SeekRelative(-5_000_000)),
            Action::SeekForward if player => self.cmd(Command::SeekRelative(5_000_000)),
            Action::SeekBackLarge if player => self.cmd(Command::SeekRelative(-60_000_000)),
            Action::SeekForwardLarge if player => self.cmd(Command::SeekRelative(60_000_000)),
            Action::FrameBack if player => self.cmd(Command::FrameStep { forward: false }),
            Action::FrameForward if player => self.cmd(Command::FrameStep { forward: true }),
            Action::VolumeUp => {
                let v = self.cfg.volume + 0.05;
                self.set_volume(v);
            }
            Action::VolumeDown => {
                let v = self.cfg.volume - 0.05;
                self.set_volume(v);
            }
            Action::Mute => {
                self.cfg.muted = !self.cfg.muted;
                self.engine.command(Command::SetMuted(self.cfg.muted));
            }
            Action::Fullscreen => return self.toggle_fullscreen(),
            Action::AlwaysOnTop => return self.update(Message::TogglePin),
            Action::OpenFile => return self.update(Message::PickFile),
            Action::OpenSettings => return self.update(Message::OpenSettings(!self.settings_open)),
            Action::ToggleTogether => return self.update(Message::ToggleTogether),
            Action::CycleLayout => return self.update(Message::CycleLayout),
            Action::Back => {
                if self.settings_open {
                    self.settings_open = false;
                } else if self.subs.search.open {
                    self.subs.search.open = false;
                } else if self.menu != Menu::None {
                    self.menu = Menu::None;
                } else if self.rt.tile_menu.is_some() {
                    self.rt.tile_menu = None;
                } else if self.rt.settings_open {
                    self.rt.settings_open = false;
                } else if self.together_open {
                    self.together_open = false;
                } else if self.ph.info_open && self.view == View::Photo {
                    self.ph.info_open = false;
                } else if self.fullscreen {
                    return self.toggle_fullscreen();
                }
            }
            _ => {}
        }
        Task::none()
    }

    // ---- update ------------------------------------------------------------------------------

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        self.now = Instant::now();
        if self.together_gate(&msg) {
            return Task::none();
        }
        // Controls and shortcuts need the current clock even after the hidden timeline stopped ticking.
        if self.playing() && self.view == View::Player {
            self.read_position();
            self.refresh_timecode();
        }
        let task = self.handle_message(msg);
        let follow = self.subs_followup();
        let extra = self.extra_post();
        let together = self.together_post();
        self.rt_post();
        self.refresh_chrome();
        let video_visible = self.view == View::Player && !self.settings_open;
        let timeline_active = (video_visible && self.chrome_alpha() > 0.0)
            || self.subs.active()
            || self.ex.ab.range().is_some()
            || self.tg.room.active();
        self.engine
            .frames()
            .set_ui_activity(video_visible, timeline_active);
        Task::batch([task, follow, extra, together])
    }

    fn handle_message(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::WindowId(id) => {
                self.win = id;
                self.startup.phase("window ready");
                // Apply persisted level/decorations quirks that cannot be set before the window exists.
                return Task::batch([
                    self.set_level(),
                    id.map_or(Task::none(), |id| {
                        window::is_maximized(id).map(Message::WinMaximized)
                    }),
                ]);
            }
            Message::Frame(now) => {
                if self.first_window_frame {
                    self.first_window_frame = false;
                    self.startup.phase("first window paint");
                    return self.after_first_paint();
                }
                self.prewarm_video = false;
                if self.frame_size.is_some()
                    && let Some(opened) = self.video_opened_at.take()
                {
                    tracing::info!(
                        elapsed_ms = opened.elapsed().as_secs_f64() * 1_000.0,
                        "first video paint"
                    );
                    return self.extra_after_first_frame();
                }
                self.now = now;
                #[cfg(debug_assertions)]
                if let Some(task) = self.capture_screenshot() {
                    return task;
                }
            }
            Message::MediaReady => match self.view {
                View::Home => {}
                View::Player => self.sync_engine(),
                View::Photo => self.sync_photo(),
            },
            Message::Photo(msg) => return self.update_photo(msg),
            Message::FontLoaded(loaded) => {
                self.fonts_pending = self.fonts_pending.saturating_sub(1);
                if !loaded {
                    tracing::warn!("Manrope font could not be loaded");
                }
            }
            Message::Tick(now) => {
                self.now = now;
                if let Some((_, at)) = &self.toast
                    && now.saturating_duration_since(*at) > Duration::from_secs(4)
                {
                    self.toast = None;
                }
            }
            Message::Key(k, m) => return self.key(k, m),
            Message::KeyUp(k, m) => self.rt_key_up(&k, m),
            Message::Keybinds(m) => return self.update_keybinds(m),
            Message::WinResized(s) => {
                self.win_size = s;
                self.photo_resized();
            }
            Message::WinMaximized(maximized) => self.maximized = maximized,
            Message::WinFocused(focused) => {
                self.window_focused = focused;
                if !focused {
                    self.seek_focus = false;
                    self.scrubbing = false;
                }
            }
            Message::WinMoved(p) => {
                self.win_pos = Some(p);
            }
            Message::FileHover(h) => self.file_hover = h,
            Message::FileDropped(p) => {
                self.file_hover = false;
                return self.extra_dropped(p);
            }
            Message::CloseRequested => {
                let frameless = self.frameless();
                self.store_geometry(frameless);
                self.cfg.save();
                self.extra_close();
                self.together_close();
                if self.current.is_some() {
                    let _ = self.save_recents();
                    config::save_recent(&self.recents);
                }
                return iced::exit();
            }
            Message::CatalogLoaded(b) => {
                let (cat, _warnings) = *b;
                self.catalog = cat;
                if let Some(t) = self.catalog.theme(&self.cfg.theme) {
                    self.tokens = crate::appearance::tokens(t, &self.cfg);
                    self.iced_theme = self.tokens.iced_theme();
                }
            }
            Message::RecentsLoaded(r) => {
                self.recents = r;
                self.recents_ready = true;
                let paths = self.recents.iter().map(|r| r.path.clone()).collect();
                return Task::perform(
                    crate::bg::run(move || crate::poster::PosterCache::scan(paths)),
                    |posters| Message::PostersLoaded(posters.unwrap_or_default()),
                );
            }
            Message::PostersLoaded(found) => {
                self.posters.insert_all(found);
                self.posters_ready = true;
            }
            Message::ClearRecent => {
                self.recents.clear();
                return Task::perform(async { config::save_recent(&[]) }, |_| Message::Noop);
            }
            Message::PickFile => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .add_filter(
                                "Media",
                                &[
                                    "m3u", "m3u8", "mp4", "mkv", "webm", "mov", "avi", "m4v", "ts",
                                    "flv", "wmv", "mp3", "flac", "ogg", "wav", "m4a", "opus",
                                ],
                            )
                            .add_filter(
                                "Photos",
                                &[
                                    "jpg", "jpeg", "png", "apng", "gif", "webp", "avif", "jxl",
                                    "bmp", "tif", "tiff", "ico", "qoi", "heic", "heif",
                                ],
                            )
                            .add_filter("All files", &["*"])
                            .pick_file()
                            .await
                            .map(|f| vec![f.path().to_path_buf()])
                            .unwrap_or_default()
                    },
                    Message::PickedFiles,
                );
            }
            Message::AddFiles => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .pick_files()
                            .await
                            .map(|v| v.into_iter().map(|f| f.path().to_path_buf()).collect())
                            .unwrap_or_default()
                    },
                    |v: Vec<PathBuf>| Message::Extra(ExtraMsg::Append(v)),
                );
            }
            Message::PickedFiles(v) => return self.extra_picked(v),
            Message::Open(p) => return self.open(p),
            Message::RetryDecoder => {
                if self.decoder_failed()
                    && let Some(path) = self.current.clone()
                {
                    return self.open_media(path);
                }
            }
            Message::OpenRecent(i) => {
                if let Some(r) = self.recents.get(i) {
                    let p = r.path.clone();
                    return self.open(p);
                }
            }
            Message::QueuePlay(i) => {
                if let Some(p) = self.queue.get(i).cloned() {
                    return self.open(p);
                }
            }
            Message::TogglePause => {
                self.poke();
                self.cmd(Command::TogglePause);
            }
            Message::SeekStart(f) => {
                self.scrubbing = true;
                self.hover_seek = Some(f);
                self.extra_seek_hover();
            }
            Message::SeekDrag(f) => {
                self.hover_seek = Some(f);
                self.extra_seek_hover();
            }
            Message::SeekEnd(f, hover) => {
                self.hover_seek = hover;
                self.scrubbing = false;
                self.poke();
                self.seek_frac(f, true);
            }
            Message::SeekHover(h) => {
                self.hover_seek = h;
                self.extra_seek_hover();
            }
            Message::SeekFocus(focused) => self.seek_focus = focused,
            Message::SeekChapter(to) => {
                self.menu = Menu::None;
                self.cmd(Command::Seek { to, exact: true });
            }
            Message::SelectAudio(id) => self.select_audio_track(id),
            Message::Sub(m) => return self.sub_update(m),
            Message::Net(m) => return self.net_update(m),
            Message::SeekBy(s) => {
                self.poke();
                self.cmd(Command::SeekRelative(s * 1_000_000));
            }
            Message::Next => {
                if self.view == View::Photo {
                    return self.move_photo(true);
                }
                self.poke();
                if let Some(i) = self.queue_index().filter(|i| i + 1 < self.queue.len()) {
                    let p = self.queue[i + 1].clone();
                    return self.open(p);
                }
                self.goto_chapter(true);
            }
            Message::Prev => {
                if self.view == View::Photo {
                    return self.move_photo(false);
                }
                self.poke();
                if self.position > 3_000_000 {
                    self.cmd(Command::Seek { to: 0, exact: true });
                } else if let Some(i) = self.queue_index().filter(|i| *i > 0) {
                    let p = self.queue[i - 1].clone();
                    return self.open(p);
                } else {
                    self.goto_chapter(false);
                }
            }
            Message::VolumeWheel(delta) => {
                let notches = match delta {
                    iced::mouse::ScrollDelta::Lines { y, .. } => y,
                    iced::mouse::ScrollDelta::Pixels { y, .. } => y / 40.0,
                };
                if notches != 0.0 {
                    let v = self.cfg.volume + notches.clamp(-3.0, 3.0) * 0.05;
                    self.set_volume(v);
                    self.toast(format!("Volume {:.0}%", self.cfg.volume * 100.0));
                    return self.save_config_debounced();
                }
            }
            Message::SetVolume(v) => {
                self.set_volume(v);
                return self.save_config_debounced();
            }
            Message::ToggleMute => {
                self.cfg.muted = !self.cfg.muted;
                self.engine.command(Command::SetMuted(self.cfg.muted));
            }
            Message::SetRate(r) => {
                self.set_speed(r);
            }
            Message::ToggleFullscreen => return self.toggle_fullscreen(),
            Message::TogglePin => {
                self.cfg.always_on_top = !self.cfg.always_on_top;
                return Task::batch([self.set_level(), self.save_config()]);
            }
            Message::ToggleRemaining => self.show_remaining = !self.show_remaining,
            Message::ToggleMenu(m) => {
                self.poke();
                self.menu = if self.menu == m { Menu::None } else { m };
            }
            Message::CloseMenus => self.menu = Menu::None,
            Message::SetTheme(id) => {
                if let Some(t) = self.catalog.theme(&id) {
                    self.tokens = crate::appearance::tokens(t, &self.cfg);
                    self.iced_theme = self.tokens.iced_theme();
                    self.cfg.theme = id;
                    return self.save_config();
                }
            }
            Message::SetLayout(id) => {
                if self.catalog.layout(&id).is_none() || id == self.cfg.layout {
                    self.menu = Menu::None;
                    return Task::none();
                }
                let was_frameless = self.frameless();
                self.store_geometry(was_frameless);
                self.cfg.layout = id;
                self.menu = Menu::None;
                self.sidebar_open = self.layout().sidebar.enabled;
                self.hover_seek = None;
                self.seek_focus = false;
                self.over_chrome = false;
                let t = self.apply_layout(was_frameless);
                return Task::batch([t, self.save_config()]);
            }
            Message::CycleLayout => {
                let layouts = &self.catalog.layouts;
                let at = layouts
                    .iter()
                    .position(|l| l.meta.id == self.cfg.layout)
                    .unwrap_or(0);
                let next = layouts[(at + 1) % layouts.len()].meta.id.clone();
                return self.update(Message::SetLayout(next));
            }
            Message::ToggleTogether => {
                self.together_open = !self.together_open;
                self.menu = Menu::None;
            }
            Message::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Message::OpenSettings(o) => {
                self.kb.cancel();
                self.poke();
                self.seek_focus = false;
                self.settings_open = o;
                self.menu = Menu::None;
            }
            Message::SettingsTab(t) => {
                self.kb.cancel();
                self.tab = t;
                self.settings_open = true;
                self.menu = Menu::None;
            }
            Message::ToggleReducedMotion => {
                self.cfg.reduced_motion = match self.cfg.reduced_motion {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                return self.save_config();
            }
            Message::SystemReducedMotion(reduced) => self.system_reduced_motion = reduced,
            Message::ChatChanged(value) => self.chat_input = crate::room::cap_chat(&value),
            Message::SetBicubic(b) => {
                self.cfg.bicubic = b;
                return self.save_config();
            }
            Message::WinMinimize => {
                if let Some(id) = self.win {
                    return window::minimize(id, true);
                }
            }
            Message::WinMaximize => {
                if let Some(id) = self.win {
                    return window::toggle_maximize(id)
                        .chain(window::is_maximized(id).map(Message::WinMaximized));
                }
            }
            Message::WinClose => return self.update(Message::CloseRequested),
            Message::WinDrag => {
                if let Some(id) = self.win {
                    return window::drag(id);
                }
            }
            Message::WinResize(d) => {
                if let Some(id) = self.win {
                    return window::drag_resize(id, d);
                }
            }
            Message::OverChrome(over) => {
                self.poke();
                self.over_chrome = over;
            }
            Message::VideoDown => self.video_press = Some(self.cursor),
            Message::VideoUp => {
                if self.video_press.take().is_some() {
                    return self.update(Message::TogglePause);
                }
            }
            Message::CursorMoved(p) => {
                self.cursor = p;
                self.poke();
                if let Some(start) = self.video_press
                    && (p.x - start.x).hypot(p.y - start.y) > 4.0
                {
                    self.video_press = None;
                    if let Some(id) = self.win {
                        return window::drag(id);
                    }
                }
            }
            Message::Toast(s) => self.toast = (!s.is_empty()).then(|| (s, Instant::now())),
            Message::Noop => {}
            Message::Appearance(m) => return self.update_appearance(m),
            Message::Extra(m) => return self.update_extra(m),
            Message::Together(m) => return self.update_together(m),
            Message::Rt(m) => return self.update_rt(m),
            #[cfg(debug_assertions)]
            Message::ScreenshotSaved(result) => match result {
                Ok(path) => tracing::info!(?path, "screenshot saved"),
                Err(error) => tracing::error!(error, "screenshot failed"),
            },
        }
        Task::none()
    }

    fn save_config_debounced(&self) -> Task<Message> {
        // Volume drags are frequent; the config is written on close and on other settings changes.
        Task::none()
    }

    #[cfg(debug_assertions)]
    fn screenshot_ready(&self) -> bool {
        self.screenshot.is_some()
            && self.win.is_some()
            && self.fonts_pending == 0
            && self.recents_ready
            && self.posters_ready
            && self.debug_shot_ready()
            && self.tg.shot_ready()
            && match self.view {
                View::Home => std::env::args_os().nth(1).is_none(),
                View::Player => self.frame_size.is_some() || self.home_error.is_some(),
                View::Photo => self.photo_screenshot_ready(),
            }
    }

    #[cfg(not(debug_assertions))]
    fn screenshot_ready(&self) -> bool {
        false
    }

    #[cfg(debug_assertions)]
    fn capture_screenshot(&mut self) -> Option<Task<Message>> {
        if !self.screenshot_ready() || (self.view == View::Photo && !self.photo_texture_resident())
        {
            return None;
        }
        let id = self.win?;
        let path = self.screenshot.take()?;
        Some(window::screenshot(id).then(move |shot| {
            let path = path.clone();
            Task::perform(
                async move {
                    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    }
                    image::save_buffer_with_format(
                        &path,
                        &shot.rgba,
                        shot.size.width,
                        shot.size.height,
                        image::ColorType::Rgba8,
                        image::ImageFormat::Png,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(path)
                },
                Message::ScreenshotSaved,
            )
        }))
    }

    // ---- subscriptions -----------------------------------------------------------------------

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            event::listen_with(map_event),
            window::close_requests().map(|_| Message::CloseRequested),
            Subscription::run_with(self.wake.clone(), |wake| {
                wake.0.clone().map(|()| Message::MediaReady)
            }),
        ];
        let capture_ready = self.screenshot_ready();
        if self.first_window_frame
            || self.prewarm_video
            || capture_ready
            || (self.video_opened_at.is_some() && self.frame_size.is_some())
        {
            subs.push(window::frames().map(Message::Frame));
        }
        let animating =
            self.view == View::Player && !self.settings_open && self.chrome.moving(self.now);
        // One-shot deadline for hiding the chrome: no periodic ticking while idle or paused.
        let hide_in = (self.view == View::Player
            && !self.settings_open
            && self.playing()
            && self.chrome.to > 0.0
            && self.chrome_hold_free()
            && self.autohide())
        .then(|| {
            let deadline =
                self.last_activity + Duration::from_millis(self.tokens.autohide_ms.into());
            deadline
                .saturating_duration_since(self.now)
                .max(Duration::from_millis(1))
        });
        if let Some(delay) = hide_in {
            subs.push(iced::time::every(delay).map(Message::Tick));
        }
        if let Some(delay) = self.subs_deadline() {
            subs.push(iced::time::every(delay).map(|_| Message::Sub(crate::subs::SubMsg::Tick)));
        }
        if animating || self.toast.is_some() {
            let delay = if animating { 16 } else { 100 };
            subs.push(iced::time::every(Duration::from_millis(delay)).map(Message::Tick));
        }
        subs.extend(self.extra_subscription());
        subs.extend(self.together_subscription());
        subs.extend(self.rt_subscription());
        subs.extend(self.photo_subscriptions());
        Subscription::batch(subs)
    }
}

fn map_event(event: iced::Event, status: event::Status, _id: window::Id) -> Option<Message> {
    use iced::Event;
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })
            if status == event::Status::Ignored =>
        {
            Some(Message::Key(key, modifiers))
        }
        Event::Keyboard(keyboard::Event::KeyReleased { key, modifiers, .. }) => {
            Some(Message::KeyUp(key, modifiers))
        }
        Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
            Some(Message::CursorMoved(position))
        }
        Event::Window(window::Event::Resized(s)) => Some(Message::WinResized(s)),
        Event::Window(window::Event::Focused) => Some(Message::WinFocused(true)),
        Event::Window(window::Event::Unfocused) => Some(Message::WinFocused(false)),
        Event::Window(window::Event::Moved(p)) => Some(Message::WinMoved(p)),
        Event::Window(window::Event::FileHovered(_)) => Some(Message::FileHover(true)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FileHover(false)),
        Event::Window(window::Event::FileDropped(p)) => Some(Message::FileDropped(p)),
        _ => None,
    }
}

/// Turns a decoder error such as `cannot open media: /path/file.mp4: Invalid data ...` into a
/// sentence a person can act on. The raw text still goes to the log.
fn friendly_error(raw: &str, current: Option<&std::path::Path>) -> String {
    if raw.starts_with("cannot open media") {
        let name = current
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        return match name {
            Some(name) => format!(
                "Can't play {name}. The file may be damaged or in a format Kinora doesn't support."
            ),
            None => {
                "Can't play this file. It may be damaged or in a format Kinora doesn't support."
                    .to_owned()
            }
        };
    }
    raw.to_owned()
}
