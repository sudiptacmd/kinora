//! Application state, messages, update logic and subscriptions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::futures::StreamExt;
use iced::{Point, Size, Subscription, Task, event, window};
use iced::widget::image::Handle;
use kinora_core::{Command, Event as CoreEvent, MediaInfo, Micros, PlaybackState, VideoFrame};
use kinora_image::{ImageInfo, MediaKind, PhotoCache, image_info, list_photos, media_kind, natural_cmp_path};
use kinora_theme::{Catalog, Layout, TitleBar};

use crate::config::{self, Config, Geometry, Recent};
use crate::engine::{Engine, RealEngine, Wake};
use crate::photo::PhotoTransform;
use crate::style::Tokens;

mod extra;
pub use extra::{Msg as ExtraMsg, URL_INPUT_ID};

const PHOTO_DECODE_SIZE: Option<(u32, u32)> = Some((4096, 4096));
const THUMB_SIZE: Option<(u32, u32)> = Some((224, 150));
const FONT_FACES: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Manrope-Medium.ttf"),
    include_bytes!("../assets/fonts/Manrope-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Manrope-Bold.ttf"),
];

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Appearance,
    Playback,
    Shortcuts,
    Subtitles,
    Together,
    Privacy,
}

#[derive(Debug, Clone)]
pub enum Message {
    RetryDecoder,
    WindowId(Option<window::Id>),
    Frame(Instant),
    MediaReady,
    PhotoFolder(PathBuf, Vec<PathBuf>),
    PhotoInfo(PathBuf, Box<Option<ImageInfo>>),
    PhotoSelect(usize),
    PhotoScroll { first: usize, count: usize },
    PhotoZoom(f32),
    PhotoFit,
    PhotoRotate,
    PhotoInfoToggle,
    PhotoSlideshow,
    FontLoaded(bool),
    Tick(Instant),
    Key(Key, Modifiers),
    Poke,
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
    ToggleMute,
    SetRate(f64),
    ToggleFullscreen,
    TogglePin,
    ToggleRemaining,
    ToggleMenu(Menu),
    CloseMenus,
    SetTheme(String),
    SetLayout(String),
    BackToFull,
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
    MiniHover(bool),
    Toast(String),
    MonitorSize(Option<Size>),
    Noop,
    Sub(crate::subs::SubMsg),
    Extra(extra::Msg),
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
    pub prev_layout: String,

    pub engine: Box<dyn Engine>,
    pub info: Option<MediaInfo>,
    pub title: String,
    pub current: Option<PathBuf>,
    pub state: PlaybackState,
    pub position: Micros,
    pub buffered: Micros,
    pub frame: Option<Arc<VideoFrame>>,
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
    wake_tx: async_channel::Sender<()>,
    started: Instant,
    first_window_frame: bool,
    photo_cache: Option<PhotoCache>,
    pub photo: Option<Handle>,
    pub photo_info: Option<ImageInfo>,
    pub photo_pixels: (u32, u32),
    pub photo_transform: PhotoTransform,
    pub photo_info_open: bool,
    pub photo_thumbs: Vec<Option<Handle>>,
    photo_strip: (usize, usize),
    slideshow_at: Option<Instant>,
    pub photo_paths: Vec<PathBuf>,
    pub photo_index: usize,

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
    pub mini_hover: bool,
    pub chat_input: String,
    window_focused: bool,
    mini_keyboard: bool,
    chrome: Chrome,
    system_reduced_motion: bool,
    fonts_pending: usize,
    recents_ready: bool,
    posters_ready: bool,
    pub posters: crate::poster::PosterCache,
    pub ex: extra::State,
    #[cfg(debug_assertions)]
    screenshot: Option<PathBuf>,
    #[cfg(debug_assertions)]
    screenshot_view: Option<String>,
    snap_deadline: Option<Instant>,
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
        let ratio = (now.saturating_duration_since(self.start).as_secs_f32() / self.duration.as_secs_f32()).min(1.0);
        self.from + (self.to - self.from) * ratio
    }

    fn moving(&self, now: Instant) -> bool {
        self.from != self.to && now.saturating_duration_since(self.start) < self.duration
    }
}

pub fn window_settings(cfg: &Config, layout: &Layout) -> window::Settings {
    let pip = layout.window.borderless;
    let geo = if pip { cfg.mini.filter(|_| remembers_pip(layout)) } else { cfg.window };
    let (dw, dh) = if pip {
        (layout.window.default_width.unwrap_or(400), layout.window.default_height.unwrap_or(225))
    } else {
        (1100, 650)
    };
    let size = geo.map_or(Size::new(dw as f32, dh as f32), |g| Size::new(g.w, g.h));
    let position = match geo {
        Some(Geometry { x: Some(x), y: Some(y), .. }) => window::Position::Specific(Point::new(x, y)),
        _ => window::Position::Centered,
    };
    window::Settings {
        size,
        position,
        min_size: Some(Size::new(layout.window.min_width as f32, layout.window.min_height as f32)),
        decorations: layout.window.title_bar == TitleBar::System && !pip,
        transparent: true,
        icon: window::icon::from_rgba(include_bytes!(concat!(env!("OUT_DIR"), "/logo.rgba")).to_vec(), 64, 64).ok(),
        level: level_for(pinned(cfg, layout)),
        exit_on_close_request: false,
        ..Default::default()
    }
}

fn remembers_pip(layout: &Layout) -> bool {
    layout.window.remember_geometry || layout.window.hover_controls
}

fn pinned(cfg: &Config, layout: &Layout) -> bool {
    if layout.window.borderless { cfg.mini_always_on_top } else { cfg.always_on_top }
}

fn level_for(pinned: bool) -> window::Level {
    if pinned { window::Level::AlwaysOnTop } else { window::Level::Normal }
}

pub fn fmt_time(us: Micros) -> String {
    let s = (us.max(0) / 1_000_000) as u64;
    let (h, m, sec) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m:02}:{sec:02}") }
}

impl App {
    pub fn boot(cfg: Config, started: Instant) -> (Self, Task<Message>) {
        let catalog = Catalog::builtin();
        let theme = catalog.theme(&cfg.theme).unwrap_or(&catalog.themes[0]);
        let tokens = Tokens::new(theme);
        let layout = catalog.layout(&cfg.layout).unwrap_or(&catalog.layouts[0]).clone();
        let ws = window_settings(&cfg, &layout);
        let now = Instant::now();
        let (wake_tx, wake_rx) = async_channel::bounded(1);
        let mut engine = Box::new(RealEngine::new(wake_tx.clone()));
        engine.command(Command::SetVolume(cfg.volume));
        engine.command(Command::SetMuted(cfg.muted));
        let subs = crate::subs::Subs::new(&cfg);
        let mut app = App {
            decorated: ws.decorations,
            win_size: ws.size,
            win_pos: None,
            fullscreen: false,
            maximized: false,
            prev_layout: if layout.window.borderless { kinora_theme::DEFAULT_LAYOUT.into() } else { layout.meta.id.clone() },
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
            frame: None,
            chapter_starts: Vec::new(),
            rate: 1.0,
            timecode: [fmt_time(0), fmt_time(0), fmt_time(0)],
            timecode_secs: [0; 3],
            selected_audio: None,
            subs,
            pending_resume: None,
            events: Vec::new(),
            wake: Wake(wake_rx),
            ex: extra::State::new(wake_tx.clone()),
            wake_tx,
            started,
            first_window_frame: true,
            photo_cache: None,
            photo: None,
            photo_info: None,
            photo_pixels: (0, 0),
            photo_transform: PhotoTransform::default(),
            photo_info_open: false,
            photo_thumbs: Vec::new(),
            photo_strip: (0, 10),
            slideshow_at: None,
            photo_paths: Vec::new(),
            photo_index: 0,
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
            mini_hover: false,
            chat_input: String::new(),
            window_focused: true,
            mini_keyboard: false,
            chrome: Chrome { from: 1.0, to: 1.0, start: now, duration: Duration::ZERO },
            system_reduced_motion: false,
            fonts_pending: FONT_FACES.len(),
            recents_ready: false,
            posters_ready: false,
            posters: crate::poster::PosterCache::default(),
            #[cfg(debug_assertions)]
            screenshot: std::env::var_os("KINORA_SCREENSHOT").map(PathBuf::from),
            #[cfg(debug_assertions)]
            screenshot_view: None,
            snap_deadline: None,
        };
        #[cfg(debug_assertions)]
        if app.screenshot.is_some() {
            app.screenshot_view = std::env::var("KINORA_SCREENSHOT_VIEW").ok();
            app.settings_open = app.screenshot_view.as_deref() == Some("settings");
        }
        app.refresh_chrome();
        let mut tasks = vec![
            window::oldest().map(Message::WindowId),
            Task::perform(async { config::load_recent() }, Message::RecentsLoaded),
            Task::perform(async { config::system_reduced_motion() }, Message::SystemReducedMotion),
            app.extra_boot_task(),
            Task::perform(
                async {
                    match config::config_dir() {
                        Some(d) => Catalog::with_user_dir(&d),
                        None => (Catalog::builtin(), Vec::new()),
                    }
                },
                |r| Message::CatalogLoaded(Box::new(r)),
            ),
        ];
        tasks.extend(FONT_FACES.iter().map(|&bytes| iced::font::load(bytes).map(|result| Message::FontLoaded(result.is_ok()))));
        if let Some(p) = std::env::args_os().nth(1) {
            tasks.push(Task::done(Message::Open(PathBuf::from(p))));
        }
        (app, Task::batch(tasks))
    }

    // ---- derived state -------------------------------------------------------------------

    pub fn layout(&self) -> &Layout {
        self.catalog.layout(&self.cfg.layout).unwrap_or(&self.catalog.layouts[0])
    }

    pub fn pip(&self) -> bool {
        self.layout().window.borderless
    }

    pub fn is_pinned(&self) -> bool {
        pinned(&self.cfg, self.layout())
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

    fn autohide(&self) -> bool {
        self.fullscreen || self.layout().controls.auto_hide
    }

    pub fn chrome_alpha(&self) -> f32 {
        self.chrome.at(self.now)
    }

    fn chrome_hold_free(&self) -> bool {
        !(self.over_chrome || self.scrubbing || self.menu != Menu::None || self.seek_focus || self.subs.search.open)
    }

    /// Auto-hide by inactivity applies (full layouts and fullscreen; PiP uses hover instead).
    fn autohide_applies(&self) -> bool {
        self.autohide() && !(self.pip() && !self.fullscreen)
    }

    fn refresh_chrome(&mut self) {
        let hold = !self.chrome_hold_free();
        let show = if self.pip() && !self.fullscreen {
            let layout = self.layout();
            !layout.controls.auto_hide
                || !(layout.controls.hover_controls || layout.window.hover_controls)
                || self.mini_hover || hold || (self.window_focused && self.mini_keyboard)
        } else {
            !self.autohide() || !self.playing() || hold
                || self.now.saturating_duration_since(self.last_activity) < Duration::from_millis(self.tokens.autohide_ms.into())
        };
        let target = f32::from(show);
        let duration = if self.cfg.reduced_motion.unwrap_or(self.system_reduced_motion) || self.view != View::Player || self.settings_open {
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
        self.info.as_ref()?.chapters.iter().rev().find(|c| c.start <= at).map(|c| c.title.as_str())
    }

    pub fn slideshow_running(&self) -> bool {
        self.slideshow_at.is_some()
    }

    pub fn motion_label(&self) -> &'static str {
        match self.cfg.reduced_motion {
            None => "Follow system",
            Some(true) => "On",
            Some(false) => "Off",
        }
    }

    pub fn seekable(&self) -> bool {
        self.info.as_ref().is_some_and(|i| i.seekable && self.duration() > 0)
    }

    fn refresh_timecode(&mut self) {
        let duration = self.duration();
        let times = [self.position, duration, duration.saturating_sub(self.position)];
        for ((label, second), us) in self.timecode.iter_mut().zip(&mut self.timecode_secs).zip(times) {
            let next = us.max(0) / 1_000_000;
            if next != *second {
                *second = next;
                *label = fmt_time(us);
            }
        }
    }

    pub fn aspect(&self) -> f32 {
        match &self.frame {
            Some(f) if f.height > 0 => f.width as f32 / f.height as f32,
            _ => self
                .info
                .as_ref()
                .filter(|i| i.height > 0)
                .map_or(16.0 / 9.0, |i| i.width as f32 / i.height as f32),
        }
    }

    pub fn title_text(&self) -> &str {
        if self.view != View::Home && !self.title.is_empty() { &self.title } else { "Kinora" }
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

    /// Pull any newer frame, position and events from the engine.
    fn sync_engine(&mut self) {
        if self.frame.is_none()
            && let (_, Some(f)) = self.engine.frames().snapshot()
        {
            tracing::info!(pts_us = f.pts, width = f.width, height = f.height, format = ?f.format, "first video frame ready");
            self.frame = Some(f);
        }
        if let Some(info) = &self.info {
            self.position = self.engine.position().min(info.duration.unwrap_or(Micros::MAX));
        }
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
                    self.selected_audio = info.tracks.iter().find(|track| track.kind == kinora_core::TrackKind::Audio).map(|track| track.id);
                    let d = info.duration.unwrap_or(0);
                    self.chapter_starts = info.chapters.iter().map(|c| c.start).filter(|&s| s > 0 && s < d).collect();
                    self.chapter_starts.sort_unstable();
                    self.chapter_starts.dedup();
                    self.info = Some(info);
                    self.subs_on_opened();
                    self.extra_on_opened();
                    if let Some(p) = self.pending_resume.take() {
                        self.apply_resume(p);
                    }
                    self.engine.command(Command::Play);
                }
                CoreEvent::StateChanged(s) => {
                    if s == PlaybackState::Paused {
                        self.extra_on_paused();
                    }
                    self.state = s;
                }
                CoreEvent::Error(m) => {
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

    fn save_config(&self) -> Task<Message> {
        let cfg = self.cfg.clone();
        Task::perform(async move { cfg.save() }, |_| Message::Noop)
    }

    fn save_recents(&mut self) -> Task<Message> {
        let Some(cur) = &self.current else { return Task::none() };
        let (pos, dur) = (self.position, self.duration());
        // Do not resume at the very start or the very end.
        let pos = if pos < 5_000_000 || pos > dur - 10_000_000 { 0 } else { pos };
        let entry = Recent { path: cur.clone(), title: self.title.clone(), pos, duration: dur };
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
            if remembers_pip(self.layout()) {
                self.cfg.mini = Some(g);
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

    fn apply_layout(&mut self, was_pip: bool) -> Task<Message> {
        let Some(id) = self.win else { return Task::none() };
        let l = self.layout().clone();
        let pip = l.window.borderless;
        let mut tasks = Vec::new();
        let want_dec = l.window.title_bar == TitleBar::System && !pip;
        if want_dec != self.decorated {
            tasks.push(window::toggle_decorations(id));
            self.decorated = want_dec;
        }
        tasks.push(window::set_min_size(id, Some(Size::new(l.window.min_width as f32, l.window.min_height as f32))));
        tasks.push(window::set_level(id, level_for(pinned(&self.cfg, &l))));
        if pip != was_pip {
            let geo = if pip { self.cfg.mini.filter(|_| remembers_pip(&l)) } else { self.cfg.window };
            let (dw, dh) = if pip {
                (l.window.default_width.unwrap_or(400) as f32, l.window.default_height.unwrap_or(225) as f32)
            } else {
                (1100.0, 650.0)
            };
            let size = geo.map_or(Size::new(dw, dh), |g| Size::new(g.w, g.h));
            self.win_size = size;
            tasks.push(window::resize(id, size));
            if let Some(Geometry { x: Some(x), y: Some(y), .. }) = geo {
                tasks.push(window::move_to(id, Point::new(x, y)));
            }
            self.mini_hover = false;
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
            let msg = "That kind of link isn't supported. Use http, https, rtsp, rtmp or srt.".to_string();
            self.home_error = Some(msg.clone());
            self.toast = Some((msg, Instant::now()));
            return Task::none();
        }
        if !synthetic && !remote && !path.is_file() {
            let msg = format!("Can't find {}. Check the path and try again.", path.display());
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
        self.frame = None;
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
            self.photo_paths = vec![path.clone()];
            self.photo_thumbs = vec![None];
            self.photo_index = 0;
            #[cfg(debug_assertions)]
            if self.screenshot_view.as_deref() == Some("photo") {
                self.photo_info_open = true;
            }
            let photo = self.request_photo(&path);
            let folder = Task::perform(
                async move {
                    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
                    let paths = list_photos(parent).unwrap_or_default();
                    (path, paths)
                },
                |(path, paths)| Message::PhotoFolder(path, paths),
            );
            return Task::batch([save, folder, photo]);
        }
        self.pending_resume = None;
        let extra = self.extra_begin_media(&path);
        self.state = PlaybackState::Loading;
        self.view = View::Player;
        let scan = self.subs_on_open(&path);
        self.engine.open(&path);
        self.title = if remote {
            crate::urls::display_title(&path.to_string_lossy())
        } else {
            path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        };
        self.sync_engine();
        #[cfg(debug_assertions)]
        match self.screenshot_view.as_deref() {
            Some("cinema") => self.menu = Menu::Quick,
            Some("mini") => self.mini_hover = true,
            Some("together") => self.together_open = true,
            Some("playlist") => self.sidebar_open = true,
            _ => {}
        }
        Task::batch([save, scan, extra])
    }

    fn close_photo(&mut self) {
        if let Some(cache) = &self.photo_cache {
            cache.advance_generation();
        }
        self.photo = None;
        self.photo_paths.clear();
        self.photo_thumbs.clear();
        self.photo_strip = (0, 10);
        self.slideshow_at = None;
    }

    fn request_photo(&mut self, path: &Path) -> Task<Message> {
        let cache = self.photo_cache.get_or_insert_with(|| {
            let cache = PhotoCache::new(Default::default());
            let wake = self.wake_tx.clone();
            cache.set_notify(move || { let _ = wake.try_send(()); });
            cache
        });
        self.title = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        self.toast = None;
        self.home_error = None;
        self.photo_info = None;
        self.photo_pixels = (0, 0);
        self.photo_transform = PhotoTransform::default();
        let generation = cache.advance_generation();
        let cached = cache.request(path, PHOTO_DECODE_SIZE, generation);
        cache.prefetch_neighbours(&self.photo_paths, self.photo_index, 2, PHOTO_DECODE_SIZE, generation);
        self.photo = cached.as_deref().map(photo_handle);
        if let Some(image) = cached {
            self.photo_pixels = (image.width, image.height);
        }
        self.request_thumbs();
        let path = path.to_owned();
        Task::perform(async move {
            let info = image_info(&path).ok();
            (path, Box::new(info))
        }, |(path, info)| Message::PhotoInfo(path, info))
    }

    fn request_thumbs(&mut self) {
        let Some(cache) = &self.photo_cache else { return };
        let (first, count) = self.photo_strip;
        let start = first.saturating_sub(3);
        let end = (first + count + 3).min(self.photo_paths.len());
        for i in start..end {
            if self.photo_thumbs[i].is_none() {
                self.photo_thumbs[i] = cache.request(&self.photo_paths[i], THUMB_SIZE, cache.generation())
                    .as_deref().map(photo_handle);
            }
        }
    }

    fn sync_photo(&mut self) {
        let Some(cache) = &self.photo_cache else { return };
        for photo in cache.poll() {
            if photo.key.max_size == THUMB_SIZE {
                if let Ok(image) = photo.result
                    && let Ok(index) = self.photo_paths.binary_search_by(|p| natural_cmp_path(p, &photo.key.path))
                {
                    self.photo_thumbs[index] = Some(photo_handle(&image));
                }
                continue;
            }
            match photo.result {
                Ok(image) => {
                    tracing::info!(path = %photo.key.path.display(), width = image.width, height = image.height, "photo ready");
                    self.photo = Some(photo_handle(&image));
                    self.photo_pixels = (image.width, image.height);
                }
                Err(error) => self.home_error = Some(error),
            }
        }
    }

    fn move_photo(&mut self, forward: bool) -> Task<Message> {
        let index = if forward { self.photo_index.checked_add(1) } else { self.photo_index.checked_sub(1) };
        index.map_or(Task::none(), |i| self.select_photo(i))
    }

    fn select_photo(&mut self, index: usize) -> Task<Message> {
        let Some(path) = self.photo_paths.get(index).cloned() else { return Task::none() };
        if index == self.photo_index {
            return Task::none();
        }
        self.photo_index = index;
        self.current = Some(path.clone());
        let width = self.win_size.width;
        let count = (width / 124.0).ceil().max(1.0) as usize;
        let first = index.saturating_sub(count / 2);
        let scroll = if index < self.photo_strip.0 || index >= self.photo_strip.0 + self.photo_strip.1 {
            self.photo_strip = (first, count);
            iced::widget::operation::scroll_to(
                iced::widget::Id::new("photo-filmstrip"),
                scrollable_offset(first as f32 * 124.0),
            )
        } else {
            Task::none()
        };
        Task::batch([self.request_photo(&path), scroll])
    }

    fn queue_index(&self) -> Option<usize> {
        let cur = self.current.as_ref()?;
        self.queue.iter().position(|p| p == cur)
    }

    fn goto_chapter(&mut self, forward: bool) {
        let Some(info) = &self.info else { return };
        let pos = self.position;
        let target = if forward {
            info.chapters.iter().map(|c| c.start).find(|s| *s > pos + 1_000_000)
        } else {
            info.chapters.iter().map(|c| c.start).rev().find(|s| *s < pos - 3_000_000)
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
        let Some(id) = self.win else { return Task::none() };
        if !self.fullscreen {
            self.store_geometry(self.pip());
        }
        self.fullscreen = !self.fullscreen;
        self.poke();
        window::set_mode(id, if self.fullscreen { window::Mode::Fullscreen } else { window::Mode::Windowed })
    }

    fn key(&mut self, key: Key, mods: Modifiers) -> Task<Message> {
        self.poke();
        if self.pip() && !self.fullscreen {
            self.mini_keyboard = true;
        }
        if key == Key::Named(Named::Tab) {
            self.seek_focus = !mods.shift() && self.view == View::Player && !self.settings_open && self.seekable();
            return if mods.shift() {
                iced::widget::operation::focus_previous()
            } else {
                iced::widget::operation::focus_next()
            };
        }
        if let Some(task) = self.subs_key(&key, mods) {
            return task;
        }
        if let Some(task) = self.extra_key(&key, mods) {
            return task;
        }
        let big = mods.shift();
        match key.as_ref() {
            Key::Named(Named::ArrowLeft) if self.view == View::Photo && !self.settings_open => return self.move_photo(false),
            Key::Named(Named::ArrowRight) if self.view == View::Photo && !self.settings_open => return self.move_photo(true),
            Key::Named(Named::Space) if self.view == View::Player => {
                self.cmd(Command::TogglePause);
            }
            Key::Named(Named::ArrowLeft) if self.view == View::Player => {
                self.cmd(Command::SeekRelative(if big { -60_000_000 } else { -5_000_000 }));
            }
            Key::Named(Named::ArrowRight) if self.view == View::Player => {
                self.cmd(Command::SeekRelative(if big { 60_000_000 } else { 5_000_000 }));
            }
            Key::Named(Named::ArrowUp) => {
                let v = self.cfg.volume + 0.05;
                self.set_volume(v);
            }
            Key::Named(Named::ArrowDown) => {
                let v = self.cfg.volume - 0.05;
                self.set_volume(v);
            }
            Key::Named(Named::Escape) => {
                if self.settings_open {
                    self.settings_open = false;
                } else if self.subs.search.open {
                    self.subs.search.open = false;
                } else if self.menu != Menu::None {
                    self.menu = Menu::None;
                } else if self.together_open {
                    self.together_open = false;
                } else if self.photo_info_open && self.view == View::Photo {
                    self.photo_info_open = false;
                } else if self.fullscreen {
                    return self.toggle_fullscreen();
                }
            }
            Key::Character(s) => {
                let s = s.to_ascii_lowercase();
                match s.as_str() {
                    "t" if mods.command() => return self.update(Message::TogglePin),
                    "f" => return self.toggle_fullscreen(),
                    "m" => {
                        self.cfg.muted = !self.cfg.muted;
                        self.engine.command(Command::SetMuted(self.cfg.muted));
                    }
                    "," if self.view == View::Player => self.cmd(Command::FrameStep { forward: false }),
                    "." if self.view == View::Player => self.cmd(Command::FrameStep { forward: true }),
                    _ => {}
                }
            }
            _ => {}
        }
        Task::none()
    }

    fn snap(&mut self, monitor: Size) -> Task<Message> {
        let (Some(id), Some(pos)) = (self.win, self.win_pos) else { return Task::none() };
        if !self.pip() || self.fullscreen {
            return Task::none();
        }
        let margin = self.layout().window.snap_margin as f32;
        let taskbar = if cfg!(windows) { 48.0 } else { 0.0 };
        let s = self.win_size;
        let xs = [margin, monitor.width - s.width - margin];
        let ys = [margin, monitor.height - s.height - margin - taskbar];
        let nearest = |v: f32, c: [f32; 2]| if (v - c[0]).abs() <= (v - c[1]).abs() { c[0] } else { c[1] };
        let (tx, ty) = (nearest(pos.x, xs), nearest(pos.y, ys));
        let near = (pos.x - tx).abs() <= 24.0 && (pos.y - ty).abs() <= 24.0;
        if near && ((pos.x - tx).abs() > 0.5 || (pos.y - ty).abs() > 0.5) {
            self.win_pos = Some(Point::new(tx, ty));
            return window::move_to(id, Point::new(tx, ty));
        }
        Task::none()
    }

    // ---- update ------------------------------------------------------------------------------

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        self.now = Instant::now();
        let task = self.handle_message(msg);
        let follow = self.subs_followup();
        let extra = self.extra_post();
        self.refresh_chrome();
        Task::batch([task, follow, extra])
    }

    fn handle_message(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::WindowId(id) => {
                self.win = id;
                // Apply persisted level/decorations quirks that cannot be set before the window exists.
                return Task::batch([
                    self.set_level(),
                    id.map_or(Task::none(), |id| window::is_maximized(id).map(Message::WinMaximized)),
                ]);
            }
            Message::Frame(now) => {
                if self.first_window_frame {
                    self.first_window_frame = false;
                    tracing::info!(elapsed_ms = self.started.elapsed().as_secs_f64() * 1_000.0, "first window redraw");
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
            Message::PhotoFolder(path, mut paths) => {
                if self.view == View::Photo && self.current.as_ref() == Some(&path) {
                    if let Some(entry) = paths.iter_mut().find(|entry| entry.file_name() == path.file_name()) {
                        entry.clone_from(&path);
                    } else {
                        paths.push(path.clone());
                        paths.sort_by(|a, b| natural_cmp_path(a, b));
                    }
                    self.photo_index = paths.iter().position(|entry| *entry == path).unwrap_or_default();
                    self.photo_paths = paths;
                    self.photo_thumbs.resize(self.photo_paths.len(), None);
                    self.photo_thumbs.fill(None);
                    self.request_thumbs();
                    if let Some(cache) = &self.photo_cache {
                        cache.prefetch_neighbours(&self.photo_paths, self.photo_index, 2, PHOTO_DECODE_SIZE, cache.generation());
                    }
                }
            }
            Message::PhotoInfo(path, info) => {
                if self.view == View::Photo && self.current.as_ref() == Some(&path) {
                    self.photo_info = *info;
                }
            }
            Message::PhotoSelect(i) => return self.select_photo(i),
            Message::PhotoScroll { first, count } => {
                if self.photo_strip != (first, count) {
                    self.photo_strip = (first, count);
                    self.request_thumbs();
                }
            }
            Message::PhotoZoom(by) => self.photo_transform.zoom_by(by),
            Message::PhotoFit => self.photo_transform.fit(),
            Message::PhotoRotate => self.photo_transform.rotate(),
            Message::PhotoInfoToggle => self.photo_info_open = !self.photo_info_open,
            Message::PhotoSlideshow => {
                self.slideshow_at = self.slideshow_at.is_none().then(|| self.now + Duration::from_secs(4));
            }
            Message::FontLoaded(loaded) => {
                self.fonts_pending = self.fonts_pending.saturating_sub(1);
                if !loaded {
                    tracing::warn!("Manrope font could not be loaded");
                }
            }
            Message::Tick(now) => {
                self.now = now;
                if self.slideshow_at.is_some_and(|at| now >= at) {
                    let next = self.photo_index + 1;
                    self.slideshow_at = (next < self.photo_paths.len()).then(|| now + Duration::from_secs(4));
                    return self.select_photo(next);
                }
                if let Some((_, at)) = &self.toast
                    && now.saturating_duration_since(*at) > Duration::from_secs(4)
                {
                    self.toast = None;
                }
                if let Some(d) = self.snap_deadline
                    && now >= d
                {
                    self.snap_deadline = None;
                    if let Some(id) = self.win {
                        return window::monitor_size(id).map(Message::MonitorSize);
                    }
                }
            }
            Message::MonitorSize(m) => {
                if let Some(m) = m {
                    return self.snap(m);
                }
            }
            Message::Key(k, m) => return self.key(k, m),
            Message::Poke => self.poke(),
            Message::WinResized(s) => {
                self.win_size = s;
                if self.view == View::Photo {
                    self.photo_strip.1 = (s.width / 124.0).ceil() as usize;
                    self.request_thumbs();
                }
                let l = self.layout();
                if l.window.borderless && l.window.lock_aspect && !self.fullscreen {
                    let target_h = (s.width / self.aspect()).round();
                    if (s.height - target_h).abs() > 1.5
                        && let Some(id) = self.win
                    {
                        let ns = Size::new(s.width, target_h);
                        self.win_size = ns;
                        return window::resize(id, ns);
                    }
                }
            }
            Message::WinMaximized(maximized) => self.maximized = maximized,
            Message::WinFocused(focused) => {
                self.window_focused = focused;
                if !focused {
                    self.mini_keyboard = false;
                    self.seek_focus = false;
                    self.scrubbing = false;
                }
            }
            Message::WinMoved(p) => {
                self.win_pos = Some(p);
                let l = self.layout();
                if l.window.borderless && l.window.snap_to_corners && !self.fullscreen {
                    self.snap_deadline = Some(Instant::now() + Duration::from_millis(300));
                }
            }
            Message::FileHover(h) => self.file_hover = h,
            Message::FileDropped(p) => {
                self.file_hover = false;
                return self.extra_dropped(p);
            }
            Message::CloseRequested => {
                let pip = self.pip();
                self.store_geometry(pip);
                self.cfg.save();
                self.extra_close();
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
                    self.tokens = Tokens::new(t);
                    self.iced_theme = self.tokens.iced_theme();
                }
            }
            Message::RecentsLoaded(r) => {
                self.recents = r;
                self.recents_ready = true;
                let paths = self.recents.iter().map(|r| r.path.clone()).collect();
                return Task::perform(async move { crate::poster::PosterCache::scan(paths) }, Message::PostersLoaded);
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
                            .add_filter("Media", &["m3u", "m3u8", "mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "flv", "wmv", "mp3", "flac", "ogg", "wav", "m4a", "opus"])
                            .add_filter("Photos", &["jpg", "jpeg", "png", "apng", "gif", "webp", "avif", "jxl", "bmp", "tif", "tiff", "ico", "qoi", "heic", "heif"])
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
                if self.decoder_failed() && let Some(path) = self.current.clone() {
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
                if self.pip() {
                    self.cfg.mini_always_on_top = !self.cfg.mini_always_on_top;
                } else {
                    self.cfg.always_on_top = !self.cfg.always_on_top;
                }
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
                    self.tokens = Tokens::new(t);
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
                let was_pip = self.pip();
                self.store_geometry(was_pip);
                if !was_pip {
                    self.prev_layout.clone_from(&self.cfg.layout);
                }
                self.cfg.layout = id;
                self.menu = Menu::None;
                self.sidebar_open = self.layout().sidebar.enabled;
                self.hover_seek = None;
                self.seek_focus = false;
                self.over_chrome = false;
                let t = self.apply_layout(was_pip);
                return Task::batch([t, self.save_config()]);
            }
            Message::BackToFull => {
                let id = self.prev_layout.clone();
                return self.update(Message::SetLayout(id));
            }
            Message::ToggleTogether => {
                if self.pip() {
                    self.toast = Some(("Watch Together opens in the full player.".into(), Instant::now()));
                } else {
                    self.together_open = !self.together_open;
                    self.menu = Menu::None;
                }
            }
            Message::ToggleSidebar => self.sidebar_open = !self.sidebar_open,
            Message::OpenSettings(o) => {
                self.poke();
                self.seek_focus = false;
                self.settings_open = o;
                self.menu = Menu::None;
            }
            Message::SettingsTab(t) => {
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
            Message::ChatChanged(value) => self.chat_input = value,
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
                    return window::toggle_maximize(id).chain(window::is_maximized(id).map(Message::WinMaximized));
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
            Message::MiniHover(hover) => {
                self.mini_hover = hover;
                if !hover {
                    self.mini_keyboard = false;
                }
            }
            Message::Toast(s) => self.toast = (!s.is_empty()).then(|| (s, Instant::now())),
            Message::Noop => {}
            Message::Extra(m) => return self.update_extra(m),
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
        self.screenshot.is_some() && self.win.is_some() && self.fonts_pending == 0 && self.recents_ready
            && self.posters_ready
            && self.debug_shot_ready()
            && match self.view {
                View::Home => std::env::args_os().nth(1).is_none(),
                View::Player => self.frame.is_some() || self.home_error.is_some(),
                View::Photo => self.home_error.is_some() || (self.photo.is_some()
                    && (self.screenshot_view.as_deref() != Some("photo") || self.photo_info.is_some())),
            }
    }

    #[cfg(not(debug_assertions))]
    fn screenshot_ready(&self) -> bool { false }

    #[cfg(debug_assertions)]
    fn capture_screenshot(&mut self) -> Option<Task<Message>> {
        if !self.screenshot_ready() {
            return None;
        }
        let id = self.win?;
        let path = self.screenshot.take()?;
        Some(window::screenshot(id).then(move |shot| {
            let path = path.clone();
            Task::perform(async move {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                image::save_buffer_with_format(
                    &path, &shot.rgba, shot.size.width, shot.size.height,
                    image::ColorType::Rgba8, image::ImageFormat::Png,
                ).map_err(|e| e.to_string())?;
                Ok(path)
            }, Message::ScreenshotSaved)
        }))
    }

    pub fn room_preview(&self) -> bool {
        #[cfg(debug_assertions)]
        {
            self.screenshot_view.as_deref() == Some("together")
        }
        #[cfg(not(debug_assertions))]
        {
            false
        }
    }

    // ---- subscriptions -----------------------------------------------------------------------

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            event::listen_with(map_event),
            window::close_requests().map(|_| Message::CloseRequested),
            Subscription::run_with(self.wake.clone(), |wake| wake.0.clone().map(|()| Message::MediaReady)),
        ];
        let capture_ready = self.screenshot_ready();
        if self.first_window_frame || capture_ready {
            subs.push(window::frames().map(Message::Frame));
        }
        let animating = self.view == View::Player && !self.settings_open && self.chrome.moving(self.now);
        // One-shot deadline for hiding the chrome: no periodic ticking while idle or paused.
        let hide_in = (self.view == View::Player && !self.settings_open && self.playing() && self.chrome.to > 0.0
            && self.chrome_hold_free() && self.autohide_applies())
            .then(|| {
                let deadline = self.last_activity + Duration::from_millis(self.tokens.autohide_ms.into());
                deadline.saturating_duration_since(self.now).max(Duration::from_millis(1))
            });
        if let Some(delay) = hide_in {
            subs.push(iced::time::every(delay).map(Message::Tick));
        }
        if let Some(delay) = self.subs_deadline() {
            subs.push(iced::time::every(delay).map(|_| Message::Sub(crate::subs::SubMsg::Tick)));
        }
        if animating || self.toast.is_some() || self.snap_deadline.is_some() || self.slideshow_at.is_some() {
            let delay = if animating { 16 } else { 100 };
            subs.push(iced::time::every(Duration::from_millis(delay)).map(Message::Tick));
        }
        subs.extend(self.extra_subscription());
        Subscription::batch(subs)
    }
}

fn photo_handle(photo: &kinora_image::Image) -> iced::widget::image::Handle {
    iced::widget::image::Handle::from_rgba(photo.width, photo.height, photo.rgba.clone())
}

fn map_event(event: iced::Event, status: event::Status, _id: window::Id) -> Option<Message> {
    use iced::Event;
    match event {
        Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) if status == event::Status::Ignored => {
            Some(Message::Key(key, modifiers))
        }
        Event::Mouse(iced::mouse::Event::CursorMoved { .. }) => Some(Message::Poke),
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

fn scrollable_offset(x: f32) -> iced::widget::scrollable::AbsoluteOffset {
    iced::widget::scrollable::AbsoluteOffset { x, y: 0.0 }
}
