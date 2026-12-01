//! Application state, messages, update logic and subscriptions.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::futures::StreamExt;
use iced::{Point, Size, Subscription, Task, event, window};
use kinora_core::{Command, Event as CoreEvent, MediaInfo, Micros, PlaybackState, VideoFrame};
use kinora_image::{MediaKind, PhotoCache, list_photos, media_kind, natural_cmp_path};
use kinora_theme::{Catalog, Layout, TitleBar};

use crate::config::{self, Config, Geometry, Recent};
use crate::engine::{Engine, RealEngine, Wake};
use crate::style::Tokens;

const PHOTO_DECODE_SIZE: Option<(u32, u32)> = Some((4096, 4096));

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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Appearance,
    Playback,
    Shortcuts,
}

#[derive(Debug, Clone)]
pub enum Message {
    WindowId(Option<window::Id>),
    Frame(Instant),
    MediaReady,
    PhotoFolder(PathBuf, Vec<PathBuf>),
    Tick(Instant),
    Key(Key, Modifiers),
    Poke,
    WinResized(Size),
    WinMoved(Point),
    FileHover(bool),
    FileDropped(PathBuf),
    CloseRequested,
    CatalogLoaded(Box<(Catalog, Vec<String>)>),
    RecentsLoaded(Vec<Recent>),
    PickFile,
    PickedFiles(Vec<PathBuf>),
    AddFiles,
    Open(PathBuf),
    OpenRecent(usize),
    QueuePlay(usize),
    TogglePause,
    SeekStart(f32),
    SeekDrag(f32),
    SeekEnd(f32),
    SeekHover(Option<f32>),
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
}

#[derive(Debug)]
pub struct App {
    pub cfg: Config,
    pub catalog: Catalog,
    pub tokens: Tokens,
    pub view: View,
    pub win: Option<window::Id>,
    pub win_size: Size,
    pub win_pos: Option<Point>,
    pub decorated: bool,
    pub fullscreen: bool,
    pub prev_layout: String,

    pub engine: Box<dyn Engine>,
    pub info: Option<MediaInfo>,
    pub title: String,
    pub current: Option<PathBuf>,
    pub state: PlaybackState,
    pub position: Micros,
    pub buffered: Micros,
    pub frame: Option<Arc<VideoFrame>>,
    pub frame_serial: u64,
    pub chapter_fracs: Vec<f32>,
    pub rate: f64,
    pub pending_resume: Option<Micros>,
    events: Vec<CoreEvent>,
    wake: Wake,
    wake_tx: async_channel::Sender<()>,
    started: Instant,
    first_window_frame: bool,
    photo_cache: Option<PhotoCache>,
    pub photo: Option<iced::widget::image::Handle>,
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
    pub show_remaining: bool,
    pub menu: Menu,
    pub sidebar_open: bool,
    pub together_open: bool,
    pub settings_open: bool,
    pub tab: Tab,
    pub file_hover: bool,
    pub toast: Option<(String, Instant)>,
    pub mini_hover: bool,
    snap_deadline: Option<Instant>,
}

pub fn window_settings(cfg: &Config, layout: &Layout) -> window::Settings {
    let pip = layout.window.borderless;
    let geo = if pip { cfg.mini } else { cfg.window };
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
        level: level_for(pinned(cfg, layout)),
        exit_on_close_request: false,
        ..Default::default()
    }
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
        let app = App {
            decorated: ws.decorations,
            win_size: ws.size,
            win_pos: None,
            fullscreen: false,
            prev_layout: if layout.window.borderless { kinora_theme::DEFAULT_LAYOUT.into() } else { layout.meta.id.clone() },
            cfg,
            catalog,
            tokens,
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
            frame_serial: 0,
            chapter_fracs: Vec::new(),
            rate: 1.0,
            pending_resume: None,
            events: Vec::new(),
            wake: Wake(wake_rx),
            wake_tx,
            started,
            first_window_frame: true,
            photo_cache: None,
            photo: None,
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
            show_remaining: false,
            menu: Menu::None,
            sidebar_open: false,
            together_open: false,
            settings_open: false,
            tab: Tab::Appearance,
            file_hover: false,
            toast: None,
            mini_hover: false,
            snap_deadline: None,
        };
        let mut tasks = vec![
            window::oldest().map(Message::WindowId),
            Task::perform(async { config::load_recent() }, Message::RecentsLoaded),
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

    /// 0 = hidden, 1 = fully visible.
    pub fn chrome_alpha(&self) -> f32 {
        let hold = !self.autohide()
            || self.state != PlaybackState::Playing
            || self.over_chrome
            || self.scrubbing
            || self.menu != Menu::None
            || self.settings_open;
        if hold {
            return 1.0;
        }
        let idle = self.now.saturating_duration_since(self.last_activity);
        let delay = Duration::from_millis(self.tokens.autohide_ms as u64);
        if idle <= delay {
            return 1.0;
        }
        if self.cfg.reduced_motion {
            return 0.0;
        }
        let t = (idle - delay).as_secs_f32() / (self.tokens.normal_ms.max(1) as f32 / 1000.0);
        (1.0 - t).clamp(0.0, 1.0)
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

    pub fn title_text(&self) -> String {
        if self.view != View::Home && !self.title.is_empty() { self.title.clone() } else { "Kinora".into() }
    }

    pub fn window_title(&self) -> String {
        if self.view != View::Home && !self.title.is_empty() {
            format!("{} - Kinora", self.title)
        } else {
            "Kinora".into()
        }
    }

    pub fn iced_theme(&self) -> iced::Theme {
        self.tokens.iced_theme()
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
        if let Some(f) = self.engine.poll_frame() {
            if self.frame.is_none() {
                tracing::info!(pts_us = f.pts, width = f.width, height = f.height, format = ?f.format, "first video frame ready");
            }
            self.frame = Some(f);
            self.frame_serial += 1;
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
                    self.title = info.title.clone().unwrap_or_default();
                    let d = info.duration.unwrap_or(0).max(1) as f32;
                    self.chapter_fracs = info.chapters.iter().map(|c| c.start as f32 / d).collect();
                    self.info = Some(info);
                    if let Some(p) = self.pending_resume.take() {
                        self.engine.command(Command::Seek { to: p, exact: true });
                    }
                    self.engine.command(Command::Play);
                }
                CoreEvent::StateChanged(s) => self.state = s,
                CoreEvent::Error(m) => {
                    self.home_error = Some(m.clone());
                    self.toast = Some((m, Instant::now()));
                }
                CoreEvent::EndOfStream => tracing::info!("end of stream"),
                CoreEvent::Buffered { until } => self.buffered = until,
                CoreEvent::Position(_) => {}
            }
        }
        self.events = evs;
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
        if pip { self.cfg.mini = Some(g) } else { self.cfg.window = Some(g) }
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
            self.store_geometry(was_pip);
            let geo = if pip { self.cfg.mini } else { self.cfg.window };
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

    fn open(&mut self, path: PathBuf) -> Task<Message> {
        let synthetic = path.to_string_lossy().starts_with("synthetic://");
        if !synthetic && !path.is_file() {
            let msg = format!("Can't find {}. Check the path and try again.", path.display());
            self.home_error = Some(msg.clone());
            self.toast = Some((msg, Instant::now()));
            return Task::none();
        }
        let save = self.save_recents();
        self.home_error = None;
        self.close_photo();
        self.current = Some(path.clone());
        self.info = None;
        self.frame = None;
        self.chapter_fracs.clear();
        self.position = 0;
        self.buffered = 0;
        self.settings_open = false;
        self.poke();
        if media_kind(&path) == Some(MediaKind::Photo) {
            self.engine.close();
            self.state = PlaybackState::Idle;
            self.view = View::Photo;
            self.photo_paths = vec![path.clone()];
            self.photo_index = 0;
            self.request_photo(&path);
            let folder = Task::perform(
                async move {
                    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
                    let paths = list_photos(parent).unwrap_or_default();
                    (path, paths)
                },
                |(path, paths)| Message::PhotoFolder(path, paths),
            );
            return Task::batch([save, folder]);
        }
        self.pending_resume = self.recents.iter().find(|r| r.path == path).map(|r| r.pos).filter(|p| *p > 0);
        if !self.queue.contains(&path) {
            self.queue.push(path.clone());
        }
        self.state = PlaybackState::Loading;
        self.view = View::Player;
        self.engine.open(&path);
        self.title = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        self.sync_engine();
        save
    }

    fn close_photo(&mut self) {
        if let Some(cache) = &self.photo_cache {
            cache.advance_generation();
        }
        self.photo = None;
        self.photo_paths.clear();
    }

    fn request_photo(&mut self, path: &Path) {
        let cache = self.photo_cache.get_or_insert_with(|| {
            let cache = PhotoCache::new(Default::default());
            let wake = self.wake_tx.clone();
            cache.set_notify(move || { let _ = wake.try_send(()); });
            cache
        });
        self.title = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        self.toast = None;
        self.home_error = None;
        let generation = cache.advance_generation();
        self.photo = cache.request(path, PHOTO_DECODE_SIZE, generation).as_deref().map(photo_handle);
        cache.prefetch_neighbours(&self.photo_paths, self.photo_index, 2, PHOTO_DECODE_SIZE, generation);
    }

    fn sync_photo(&mut self) {
        let Some(cache) = &self.photo_cache else { return };
        for photo in cache.poll() {
            match photo.result {
                Ok(image) => {
                    tracing::info!(path = %photo.key.path.display(), width = image.width, height = image.height, "photo ready");
                    self.photo = Some(photo_handle(&image));
                }
                Err(error) => self.home_error = Some(error),
            }
        }
    }

    fn move_photo(&mut self, forward: bool) -> Task<Message> {
        let index = if forward { self.photo_index.checked_add(1) } else { self.photo_index.checked_sub(1) };
        if let Some((index, path)) = index.and_then(|index| self.photo_paths.get(index).cloned().map(|path| (index, path))) {
            self.photo_index = index;
            self.current = Some(path.clone());
            self.request_photo(&path);
        }
        Task::none()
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
                } else if self.menu != Menu::None {
                    self.menu = Menu::None;
                } else if self.together_open {
                    self.together_open = false;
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
        const MARGIN: f32 = 16.0;
        let taskbar = if cfg!(windows) { 48.0 } else { 0.0 };
        let s = self.win_size;
        let xs = [MARGIN, monitor.width - s.width - MARGIN];
        let ys = [MARGIN, monitor.height - s.height - MARGIN - taskbar];
        let nearest = |v: f32, c: [f32; 2]| if (v - c[0]).abs() <= (v - c[1]).abs() { c[0] } else { c[1] };
        let (tx, ty) = (nearest(pos.x, xs), nearest(pos.y, ys));
        let near = (pos.x - tx).abs() < 96.0 && (pos.y - ty).abs() < 96.0;
        if near && ((pos.x - tx).abs() > 0.5 || (pos.y - ty).abs() > 0.5) {
            self.win_pos = Some(Point::new(tx, ty));
            return window::move_to(id, Point::new(tx, ty));
        }
        Task::none()
    }

    // ---- update ------------------------------------------------------------------------------

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::WindowId(id) => {
                self.win = id;
                // Apply persisted level/decorations quirks that cannot be set before the window exists.
                return self.set_level();
            }
            Message::Frame(now) => {
                if self.first_window_frame {
                    self.first_window_frame = false;
                    tracing::info!(elapsed_ms = self.started.elapsed().as_secs_f64() * 1_000.0, "first window redraw");
                }
                self.now = now;
                if self.view == View::Player {
                    self.sync_engine();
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
                    if let Some(cache) = &self.photo_cache {
                        cache.prefetch_neighbours(&self.photo_paths, self.photo_index, 2, PHOTO_DECODE_SIZE, cache.generation());
                    }
                }
            }
            Message::Tick(now) => {
                self.now = now;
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
                return self.open(p);
            }
            Message::CloseRequested => {
                let pip = self.pip();
                self.store_geometry(pip);
                self.cfg.save();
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
                }
            }
            Message::RecentsLoaded(r) => self.recents = r,
            Message::PickFile => {
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .add_filter("Media", &["mp4", "mkv", "webm", "mov", "avi", "m4v", "ts", "flv", "wmv", "mp3", "flac", "ogg", "wav", "m4a", "opus"])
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
                    |v: Vec<PathBuf>| Message::PickedFiles(v),
                );
            }
            Message::PickedFiles(v) => {
                let mut it = v.into_iter();
                if let Some(first) = it.next() {
                    for p in it {
                        if !self.queue.contains(&p) {
                            self.queue.push(p);
                        }
                    }
                    return self.open(first);
                }
            }
            Message::Open(p) => return self.open(p),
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
                self.seek_frac(f, false);
            }
            Message::SeekDrag(f) => {
                self.hover_seek = Some(f);
                self.seek_frac(f, false);
            }
            Message::SeekEnd(f) => {
                self.scrubbing = false;
                self.poke();
                self.seek_frac(f, true);
            }
            Message::SeekHover(h) => self.hover_seek = h,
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
                self.rate = r;
                self.menu = Menu::None;
                self.cmd(Command::SetRate(r));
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
            Message::ToggleMenu(m) => self.menu = if self.menu == m { Menu::None } else { m },
            Message::CloseMenus => self.menu = Menu::None,
            Message::SetTheme(id) => {
                if let Some(t) = self.catalog.theme(&id) {
                    self.tokens = Tokens::new(t);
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
                if !was_pip {
                    self.prev_layout = self.cfg.layout.clone();
                }
                self.cfg.layout = id;
                self.menu = Menu::None;
                self.sidebar_open = self.layout().sidebar.enabled;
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
                self.settings_open = o;
                self.menu = Menu::None;
            }
            Message::SettingsTab(t) => self.tab = t,
            Message::ToggleReducedMotion => {
                self.cfg.reduced_motion = !self.cfg.reduced_motion;
                return self.save_config();
            }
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
                    return window::toggle_maximize(id);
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
            Message::OverChrome(o) => self.over_chrome = o,
            Message::MiniHover(h) => self.mini_hover = h,
            Message::Toast(s) => self.toast = (!s.is_empty()).then(|| (s, Instant::now())),
            Message::Noop => {}
        }
        Task::none()
    }

    fn save_config_debounced(&self) -> Task<Message> {
        // Volume drags are frequent; the config is written on close and on other settings changes.
        Task::none()
    }

    // ---- subscriptions -----------------------------------------------------------------------

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            event::listen_with(map_event),
            window::close_requests().map(|_| Message::CloseRequested),
            Subscription::run_with(self.wake.clone(), |wake| wake.0.clone().map(|()| Message::MediaReady)),
        ];
        // Only while playing do we ask for frames: idle and paused cost nothing.
        if self.first_window_frame || self.playing() {
            subs.push(window::frames().map(Message::Frame));
        }
        if self.toast.is_some() || self.snap_deadline.is_some() {
            subs.push(iced::time::every(Duration::from_millis(100)).map(Message::Tick));
        }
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
        Event::Window(window::Event::Moved(p)) => Some(Message::WinMoved(p)),
        Event::Window(window::Event::FileHovered(_)) => Some(Message::FileHover(true)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FileHover(false)),
        Event::Window(window::Event::FileDropped(p)) => Some(Message::FileDropped(p)),
        _ => None,
    }
}
