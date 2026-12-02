//! Wave 2B: queue and folder playback, per-file resume, seek thumbnails, A-B loop, screenshots,
//! open-URL dialog and the glue that keeps them out of `app.rs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use iced::keyboard::{Key, Modifiers, key::Named};
use iced::{Subscription, Task};
use kinora_core::{Command, Micros};

use super::{App, Message, View};
use crate::abloop::{AbLoop, Step};
use crate::resume::{self, ResumeStore};
use crate::thumbs::Thumbs;
use crate::{bg, capture, config, playlist, thumbs, urls};

/// How long the "Resumed at ..." toast stays up.
const RESUME_TOAST: Duration = Duration::from_secs(8);
/// Files dropped within this window of each other count as one multi-file drop.
const DROP_BATCH: Duration = Duration::from_millis(400);
/// While playing, resume positions are saved this often.
const RESUME_INTERVAL: Duration = Duration::from_secs(30);
/// Minimum gap between two A-B loop seeks.
const LOOP_DEBOUNCE: Duration = Duration::from_millis(250);

pub const URL_INPUT_ID: &str = "url-input";

#[derive(Debug, Clone)]
pub enum Msg {
    FolderScanned(PathBuf, Vec<PathBuf>),
    PlaylistLoaded(PathBuf, Result<playlist::M3u, String>),
    Append(Vec<PathBuf>),
    QueueRemove(usize),
    ResumeLoaded(ResumeStore),
    ResumeKey(PathBuf, Option<String>),
    ResumeTick,
    ResumeStartOver,
    ResumeDismiss,
    Expire(Instant),
    LoopTick,
    ChapterPrev,
    ChapterNext,
    AbLoop,
    Screenshot,
    ShotDone(Result<PathBuf, String>),
    ShowUrl,
    UrlInput(String),
    UrlSubmit,
    UrlCancel,
}

#[derive(Debug, Default)]
pub struct UrlDialog {
    pub input: String,
    pub error: Option<&'static str>,
}

#[derive(Debug)]
pub struct State {
    pub queue_scan: Option<PathBuf>,
    drop_at: Option<Instant>,
    advance: bool,
    resume: ResumeStore,
    resume_loaded: bool,
    resume_version: u64,
    resume_key: Option<String>,
    /// A saved position was looked up and (if any) applied, so saving the current position is safe.
    resume_armed: bool,
    resume_dirty: bool,
    pub resume_toast: Option<(Micros, Instant)>,
    pub ab: AbLoop,
    loop_seek_at: Option<Instant>,
    pub thumbs: Thumbs,
    poster_interrupt: kinora_media::InterruptHandle,
    pub buffering: bool,
    pub url_dialog: Option<UrlDialog>,
}

impl State {
    pub fn new(wake: async_channel::Sender<()>) -> Self {
        Self {
            queue_scan: None,
            drop_at: None,
            advance: false,
            resume: ResumeStore::default(),
            resume_loaded: false,
            resume_version: 0,
            resume_key: None,
            resume_armed: false,
            resume_dirty: false,
            resume_toast: None,
            ab: AbLoop::default(),
            loop_seek_at: None,
            thumbs: Thumbs::new(wake),
            poster_interrupt: kinora_media::InterruptHandle::new(),
            buffering: false,
            url_dialog: None,
        }
    }
}

fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    map: impl Fn(Option<T>) -> Message + Send + 'static,
) -> Task<Message> {
    Task::perform(bg::run(work), map)
}

impl App {
    // ---- boot / open / close hooks -------------------------------------------------------------

    pub(super) fn extra_boot_task(&self) -> Task<Message> {
        blocking(
            || {
                config::config_dir()
                    .map(|d| ResumeStore::load(&d))
                    .unwrap_or_default()
            },
            |store| store.map_or(Message::Noop, |s| Message::Extra(Msg::ResumeLoaded(s))),
        )
    }

    /// Entry point for every open request: playlist files are expanded, everything else plays.
    pub(super) fn open(&mut self, path: PathBuf) -> Task<Message> {
        if self.together_block_open() {
            return Task::none();
        }
        if playlist::is_m3u(&path) && !urls::is_url(&path) {
            let p = path.clone();
            return blocking(
                move || (p.clone(), playlist::load_m3u(&p)),
                |r| {
                    r.map_or(Message::Noop, |(p, list)| {
                        Message::Extra(Msg::PlaylistLoaded(p, list))
                    })
                },
            );
        }
        self.open_media(path)
    }

    /// Saves the outgoing file's resume position and clears per-media state.
    pub(super) fn extra_before_open(&mut self) -> Task<Message> {
        let save = self.resume_snapshot();
        self.ex.resume_key = None;
        self.ex.resume_armed = false;
        self.ex.resume_toast = None;
        self.ex.ab.clear();
        self.ex.buffering = false;
        self.ex.thumbs.set_source(None);
        self.ex.poster_interrupt.interrupt();
        save.unwrap_or_else(Task::none)
    }

    /// Start queue and resume lookups while the engine opens the file.
    pub(super) fn extra_begin_media(&mut self, path: &Path) -> Task<Message> {
        let mut tasks = vec![self.prepare_queue(path)];
        let local = !urls::is_url(path) && !path.to_string_lossy().starts_with("synthetic://");
        if local {
            let p = path.to_owned();
            tasks.push(blocking(
                move || (p.clone(), resume::compute_key(&p)),
                |r| {
                    r.map_or(Message::Noop, |(p, key)| {
                        Message::Extra(Msg::ResumeKey(p, key))
                    })
                },
            ));
        } else {
            self.ex.resume_armed = false;
        }
        Task::batch(tasks)
    }

    /// Window is closing: persist the position synchronously (the process is about to exit).
    pub(super) fn extra_close(&mut self) {
        self.ex.poster_interrupt.interrupt();
        self.ex.thumbs.set_source(None);
        if self.resume_snapshot().is_some()
            && let Some(dir) = config::config_dir()
        {
            self.ex.resume_version += 1;
            resume::save_atomic(&dir, &self.ex.resume, self.ex.resume_version);
        }
    }

    pub(super) fn extra_after_first_frame(&mut self) -> Task<Message> {
        let Some(path) = self
            .current
            .as_ref()
            .filter(|p| !urls::is_url(p) && p.is_file())
            .cloned()
        else {
            return Task::none();
        };
        if self.seekable() {
            self.ex.thumbs.set_source(Some(path.clone()));
            self.ex.thumbs.set_duration(self.duration());
            self.extra_seek_hover();
        }
        let (_, Some(frame)) = self.engine.frames().snapshot() else {
            return Task::none();
        };
        self.ex.poster_interrupt = kinora_media::InterruptHandle::new();
        let interrupt = self.ex.poster_interrupt.clone();
        blocking(
            move || thumbs::generate_poster(&path, frame, interrupt),
            |r| {
                r.flatten()
                    .map_or(Message::Noop, |found| Message::PostersLoaded(vec![found]))
            },
        )
    }

    pub(super) fn extra_on_end(&mut self) {
        self.ex.resume_dirty = true;
        self.ex.advance = true;
    }

    pub(super) fn extra_on_paused(&mut self) {
        self.ex.resume_dirty = true;
    }

    /// Runs after every sync with the engine: thumbnails, buffering state, A-B looping.
    pub(super) fn extra_on_sync(&mut self) {
        self.ex.thumbs.poll();
        self.ex.buffering = self.engine.buffering();
        if self.playing()
            && let Some(to) = self.ex.ab.jump_target(self.position)
            && self
                .ex
                .loop_seek_at
                .is_none_or(|at| at.elapsed() >= LOOP_DEBOUNCE)
        {
            self.ex.loop_seek_at = Some(Instant::now());
            self.engine.command(Command::Seek { to, exact: true });
            self.position = to;
        }
    }

    /// Follow-ups that cannot be returned from `sync_engine`: auto-advance and resume saves.
    pub(super) fn extra_post(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        if std::mem::take(&mut self.ex.resume_dirty)
            && let Some(task) = self.resume_snapshot()
        {
            tasks.push(task);
        }
        if std::mem::take(&mut self.ex.advance)
            && let Some(next) = self
                .queue_index()
                .and_then(|i| self.queue.get(i + 1))
                .cloned()
        {
            tasks.push(self.open(next));
        }
        if tasks.is_empty() {
            Task::none()
        } else {
            Task::batch(tasks)
        }
    }

    pub(super) fn extra_seek_hover(&mut self) {
        match self.hover_seek {
            Some(f) if self.seekable() => {
                let at = (f as f64 * self.duration() as f64) as Micros;
                self.ex.thumbs.hover(at);
            }
            _ => self.ex.thumbs.clear_view(),
        }
    }

    pub(super) fn apply_resume(&mut self, pos: Micros) {
        if resume::storable(pos, self.duration()).is_some() {
            self.engine.command(Command::Seek {
                to: pos,
                exact: true,
            });
            self.position = pos;
            self.ex.resume_toast = Some((pos, Instant::now()));
        }
        self.ex.resume_armed = true;
    }

    // ---- queue ---------------------------------------------------------------------------------

    /// Starts a fresh queue from `path`'s folder unless `path` is already queued.
    fn prepare_queue(&mut self, path: &Path) -> Task<Message> {
        if self.queue.iter().any(|p| p == path) {
            return Task::none();
        }
        self.queue = vec![path.to_owned()];
        self.ex.queue_scan = None;
        if urls::is_url(path) || !playlist::is_queueable(path) {
            return Task::none();
        }
        self.ex.queue_scan = Some(path.to_owned());
        let p = path.to_owned();
        blocking(
            move || (p.clone(), playlist::folder_queue(&p)),
            |r| {
                r.map_or(Message::Noop, |(p, list)| {
                    Message::Extra(Msg::FolderScanned(p, list))
                })
            },
        )
    }

    pub(super) fn extra_dropped(&mut self, path: PathBuf) -> Task<Message> {
        let now = Instant::now();
        let batch = self
            .ex
            .drop_at
            .is_some_and(|at| now.saturating_duration_since(at) < DROP_BATCH);
        self.ex.drop_at = Some(now);
        if batch && self.view != View::Home {
            self.ex.queue_scan = None;
            if playlist::is_queueable(&path) && !self.queue.contains(&path) {
                self.queue.push(path);
            }
            return Task::none();
        }
        self.open(path)
    }

    pub(super) fn extra_picked(&mut self, files: Vec<PathBuf>) -> Task<Message> {
        let mut files = files.into_iter();
        let Some(first) = files.next() else {
            return Task::none();
        };
        let rest: Vec<PathBuf> = files.filter(|p| playlist::is_queueable(p)).collect();
        if !rest.is_empty() && playlist::is_queueable(&first) {
            let mut queue = vec![first.clone()];
            queue.extend(rest.into_iter().filter(|p| *p != first));
            self.queue = queue;
            self.ex.queue_scan = None;
        }
        self.open(first)
    }

    fn remove_from_queue(&mut self, index: usize) -> Task<Message> {
        if index >= self.queue.len() {
            return Task::none();
        }
        let was_current = self.queue_index() == Some(index);
        self.queue.remove(index);
        self.ex.queue_scan = None;
        if was_current && let Some(next) = self.queue.get(index).cloned() {
            return self.open(next);
        }
        Task::none()
    }

    // ---- resume --------------------------------------------------------------------------------

    /// Applies the save rules to the current position; returns the write task when the table changed.
    fn resume_snapshot(&mut self) -> Option<Task<Message>> {
        let key = self
            .ex
            .resume_key
            .clone()
            .filter(|_| self.ex.resume_armed && self.ex.resume_loaded)?;
        self.info.as_ref()?;
        let (position, duration) = (self.position, self.duration());
        self.ex
            .resume
            .update(&key, position, duration)
            .then(|| self.write_resume())
    }

    fn write_resume(&mut self) -> Task<Message> {
        let Some(dir) = config::config_dir() else {
            return Task::none();
        };
        self.ex.resume_version += 1;
        let version = self.ex.resume_version;
        let store = self.ex.resume.clone();
        blocking(
            move || resume::save_atomic(&dir, &store, version),
            |_| Message::Noop,
        )
    }

    // ---- keys ----------------------------------------------------------------------------------

    pub(super) fn extra_key(&mut self, key: &Key, mods: Modifiers) -> Option<Task<Message>> {
        if self.ex.url_dialog.is_some() {
            if *key == Key::Named(Named::Escape) {
                self.ex.url_dialog = None;
            }
            return Some(Task::none());
        }
        let player = self.view == View::Player && !self.settings_open;
        let send = |m: Msg| Some(Task::done(Message::Extra(m)));
        match key.as_ref() {
            Key::Character(s) if mods.command() && s.eq_ignore_ascii_case("u") => {
                send(Msg::ShowUrl)
            }
            Key::Named(Named::PageDown) if player => {
                if mods.shift() {
                    send(Msg::ChapterNext)
                } else {
                    Some(Task::done(Message::Next))
                }
            }
            Key::Named(Named::PageUp) if player => {
                if mods.shift() {
                    send(Msg::ChapterPrev)
                } else {
                    Some(Task::done(Message::Prev))
                }
            }
            Key::Named(Named::ArrowRight) if player && mods.command() => send(Msg::ChapterNext),
            Key::Named(Named::ArrowLeft) if player && mods.command() => send(Msg::ChapterPrev),
            Key::Character(s) if player && !mods.command() && !mods.alt() => {
                match s.to_ascii_lowercase().as_str() {
                    "n" => Some(Task::done(Message::Next)),
                    "p" => Some(Task::done(Message::Prev)),
                    "l" => send(Msg::AbLoop),
                    "s" => send(Msg::Screenshot),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    // ---- subscriptions -------------------------------------------------------------------------

    pub(super) fn extra_subscription(&self) -> Vec<Subscription<Message>> {
        let mut subs = Vec::new();
        if self.playing() && self.ex.resume_armed && self.ex.resume_key.is_some() {
            subs.push(iced::time::every(RESUME_INTERVAL).map(|_| Message::Extra(Msg::ResumeTick)));
        }
        if self.ex.resume_toast.is_some() {
            subs.push(
                iced::time::every(Duration::from_millis(500))
                    .map(|now| Message::Extra(Msg::Expire(now))),
            );
        }
        // A precise wake-up for the last stretch before B so the loop does not overshoot.
        if self.playing()
            && let Some((_, b)) = self.ex.ab.range()
            && b > self.position
            && b - self.position < 400_000
        {
            let rate = self.rate.max(0.25);
            let wait = Duration::from_micros(((b - self.position) as f64 / rate) as u64)
                .max(Duration::from_millis(4));
            subs.push(iced::time::every(wait).map(|_| Message::Extra(Msg::LoopTick)));
        }
        subs
    }

    // ---- messages ------------------------------------------------------------------------------

    pub(super) fn update_extra(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::FolderScanned(path, list) => {
                if self.ex.queue_scan.as_ref() == Some(&path) && self.queue == [path.clone()] {
                    self.queue = list;
                }
                self.ex.queue_scan = None;
            }
            Msg::PlaylistLoaded(path, result) => match result {
                Ok(list) if list.hls => return self.open_media(path),
                Ok(list) if list.items.is_empty() => {
                    self.toast("That playlist has nothing playable in it.")
                }
                Ok(list) => {
                    let first = list.items[0].clone();
                    self.queue = list.items;
                    self.ex.queue_scan = None;
                    return self.open(first);
                }
                Err(error) => self.toast(error),
            },
            Msg::Append(files) => {
                let mut first_new = None;
                for file in files
                    .into_iter()
                    .filter(|p| playlist::is_queueable(p) || urls::is_url(p))
                {
                    if !self.queue.contains(&file) {
                        first_new.get_or_insert_with(|| file.clone());
                        self.queue.push(file);
                    }
                }
                self.ex.queue_scan = None;
                if self.view == View::Home
                    && let Some(first) = first_new
                {
                    return self.open(first);
                }
            }
            Msg::QueueRemove(i) => return self.remove_from_queue(i),
            Msg::ResumeLoaded(store) => {
                self.ex.resume = store;
                self.ex.resume_loaded = true;
                return self.lookup_resume();
            }
            Msg::ResumeKey(path, key) => {
                if self.current.as_ref() == Some(&path) {
                    self.ex.resume_key = key;
                    return self.lookup_resume();
                }
            }
            Msg::ResumeTick => {
                self.ex.resume_dirty = true;
            }
            Msg::ResumeStartOver => {
                self.ex.resume_toast = None;
                self.cmd(Command::Seek { to: 0, exact: true });
            }
            Msg::ResumeDismiss => self.ex.resume_toast = None,
            Msg::Expire(now) => {
                if self
                    .ex
                    .resume_toast
                    .is_some_and(|(_, at)| now.saturating_duration_since(at) > RESUME_TOAST)
                {
                    self.ex.resume_toast = None;
                }
            }
            Msg::LoopTick => self.sync_engine(),
            Msg::ChapterPrev => self.goto_chapter(false),
            Msg::ChapterNext => self.goto_chapter(true),
            Msg::AbLoop => {
                let text = match self.ex.ab.press(self.position) {
                    Step::SetA(at) => format!("Loop start set at {}", super::fmt_time(at)),
                    Step::SetB(at) => {
                        format!("Looping to {}. Press L to clear.", super::fmt_time(at))
                    }
                    Step::Cleared => "Loop cleared".into(),
                    Step::TooClose => "Pick a point further along for the end of the loop.".into(),
                };
                self.toast(text);
            }
            Msg::Screenshot => return self.screenshot(),
            Msg::ShotDone(result) => match result {
                Ok(path) => self.toast(format!("Screenshot saved to {}", path.display())),
                Err(error) => self.toast(error),
            },
            Msg::ShowUrl => {
                self.menu = super::Menu::None;
                self.ex.url_dialog = Some(UrlDialog::default());
                return iced::widget::operation::focus(iced::widget::Id::new(URL_INPUT_ID));
            }
            Msg::UrlInput(text) => {
                if let Some(dialog) = &mut self.ex.url_dialog {
                    dialog.input = text;
                    dialog.error = None;
                }
            }
            Msg::UrlSubmit => {
                let Some(dialog) = &mut self.ex.url_dialog else {
                    return Task::none();
                };
                match urls::validate(&dialog.input) {
                    Ok(url) => {
                        self.ex.url_dialog = None;
                        self.settings_open = false;
                        return self.open(PathBuf::from(url));
                    }
                    Err(error) => dialog.error = Some(error),
                }
            }
            Msg::UrlCancel => self.ex.url_dialog = None,
        }
        Task::none()
    }

    fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), Instant::now()));
    }

    /// Looks up the stored position for the current file (needs both the store and the key).
    fn lookup_resume(&mut self) -> Task<Message> {
        let (true, Some(key)) = (self.ex.resume_loaded, self.ex.resume_key.clone()) else {
            return Task::none();
        };
        match self.ex.resume.get(&key) {
            Some(pos) if self.info.is_some() => self.apply_resume(pos),
            Some(pos) => {
                self.pending_resume = Some(pos);
            }
            None => self.ex.resume_armed = true,
        }
        Task::none()
    }

    fn screenshot(&mut self) -> Task<Message> {
        let Some(frame) = self.engine.frames().snapshot().1 else {
            self.toast("Nothing to capture yet.");
            return Task::none();
        };
        let title = self.title.clone();
        blocking(
            move || {
                let image = kinora_media::frame_to_rgba(&frame);
                capture::save_screenshot(&image, &title, frame.pts)
            },
            |r| {
                Message::Extra(Msg::ShotDone(
                    r.unwrap_or_else(|| Err("Couldn't start the screenshot.".into())),
                ))
            },
        )
    }
}
