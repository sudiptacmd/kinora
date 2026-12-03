//! Photo viewer state machine: folder list, decode tiers, prefetch, filmstrip thumbnails,
//! slideshow, animation, trash and keyboard shortcuts.
//!
//! Display pipeline for the selected photo (nothing here blocks the UI thread):
//! 1. a cache hit shows the display-size decode immediately (prefetched neighbours are instant);
//! 2. otherwise the embedded EXIF thumbnail is shown within a few ms while
//! 3. the display-size decode runs on the pool; zooming past that resolution requests
//! 4. the full-resolution decode (capped), swapped in without changing the on-screen scale.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::keyboard::{Key, key::Named};

use crate::keymap::Action;
use iced::widget::image::Handle;
use iced::{Size, Subscription, Task};
use kinora_image::{
    CacheConfig, DecodeOptions, Image, ImageInfo, MediaKind, PhotoCache, image_info, list_media,
    media_kind, quick_preview, thumbnail,
};

use super::anim::Anim;
use super::{Mode, ViewState, clip};
use crate::app::{App, Message, View};
use crate::bg;

/// Filmstrip thumbnail box (displayed at 112x75 logical, 2x for sharpness).
const THUMB: (u32, u32) = (224, 150);
/// Horizontal distance between filmstrip items (thumbnail width + gap).
pub const STRIDE: f32 = 124.0;
/// Largest texture requested when zooming past the display tier (~144 MiB RGBA).
const FULL_BOX: (u32, u32) = (6144, 6144);
const MIN_INTERVAL: u32 = 1;
const MAX_INTERVAL: u32 = 60;

#[derive(Debug, Clone)]
pub enum Msg {
    Folder(PathBuf, Vec<PathBuf>),
    Info(PathBuf, Box<Option<ImageInfo>>),
    Preview(PathBuf, Option<Arc<Image>>),
    Select(usize),
    Scroll {
        first: usize,
        count: usize,
    },
    /// Wheel zoom performed by the widget (already applied there).
    Zoomed(f32),
    /// Effective scale reported by the widget for the label.
    Scale(f32),
    /// Drag started: counts as interaction for the slideshow.
    Interact,
    ToggleActual,
    ZoomStep(f32),
    Fit,
    Cycle,
    Actual,
    Rotate(bool),
    InfoToggle,
    RevealGps,
    SlideshowToggle,
    SlideshowTick(Instant),
    SlideshowInterval(i32),
    AnimTick,
    CopyImage,
    Copied(PathBuf, Result<(), String>),
    AskTrash,
    TrashCancel,
    TrashConfirm,
    Trashed(PathBuf, Result<(), String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Preview,
    Display,
    Full,
}

pub struct PhotoState {
    cache: Option<PhotoCache>,
    thumb_cache: Option<PhotoCache>,
    pub paths: Vec<PathBuf>,
    pub index: usize,
    /// Texture currently on screen and which file it shows.
    pub handle: Option<Handle>,
    handle_for: Option<PathBuf>,
    pub tier: Tier,
    /// Size of the texture on screen (after orientation).
    pub decoded: (u32, u32),
    pub info: Option<ImageInfo>,
    pub error: Option<String>,
    pub view: ViewState,
    pub info_open: bool,
    pub gps_shown: bool,
    pub thumbs: HashMap<usize, Handle>,
    /// Filmstrip window as last reported by the scrollable: first visible index, visible count.
    pub strip: (usize, usize),
    /// Slideshow deadline for the next photo; `None` = not running (and no timer exists).
    pub slideshow: Option<Instant>,
    pub trash_confirm: Option<usize>,
    anim: Option<Anim>,
    anim_started: bool,
    boxed: (u32, u32),
    full_requested: bool,
    /// Debug screenshots only: when the current main texture was handed to the renderer.
    #[cfg(debug_assertions)]
    shown_at: Option<Instant>,
}

impl std::fmt::Debug for PhotoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhotoState")
            .field("index", &self.index)
            .field("count", &self.paths.len())
            .finish_non_exhaustive()
    }
}

impl Default for PhotoState {
    fn default() -> Self {
        Self {
            cache: None,
            thumb_cache: None,
            paths: Vec::new(),
            index: 0,
            handle: None,
            handle_for: None,
            tier: Tier::Preview,
            decoded: (0, 0),
            info: None,
            error: None,
            view: ViewState::default(),
            info_open: false,
            gps_shown: false,
            thumbs: HashMap::new(),
            strip: (0, 10),
            slideshow: None,
            trash_confirm: None,
            anim: None,
            anim_started: false,
            boxed: (1280, 768),
            full_requested: false,
            #[cfg(debug_assertions)]
            shown_at: None,
        }
    }
}

/// Zero-copy pixel owner so building a texture handle never clones the decoded buffer.
struct Pixels(Arc<Image>);

impl AsRef<[u8]> for Pixels {
    fn as_ref(&self) -> &[u8] {
        &self.0.rgba
    }
}

pub fn handle_of(img: &Arc<Image>) -> Handle {
    Handle::from_rgba(
        img.width,
        img.height,
        bytes::Bytes::from_owner(Pixels(Arc::clone(img))),
    )
}

/// Decode box for the display tier: ~1.5x the window, in 256 px steps so resizes do not churn.
pub fn display_box(win: Size) -> (u32, u32) {
    let step = |v: f32, lo: f32| ((v * 1.5 / 256.0).ceil() * 256.0).clamp(lo, 4096.0) as u32;
    (step(win.width, 1280.0), step(win.height, 768.0))
}

impl PhotoState {
    pub fn current(&self) -> Option<&Path> {
        self.paths.get(self.index).map(PathBuf::as_path)
    }

    pub fn is_video(&self, i: usize) -> bool {
        self.paths
            .get(i)
            .is_some_and(|p| media_kind(p) == Some(MediaKind::Video))
    }

    /// Original photo size after orientation (falls back to the texture size until EXIF is in).
    pub fn orig(&self) -> (u32, u32) {
        match (&self.info, &self.handle_for, self.current()) {
            (Some(info), Some(shown), Some(cur)) if shown == cur => info.display_size(),
            _ => self.decoded,
        }
    }

    pub fn interval(&self, cfg: &crate::config::Config) -> Duration {
        Duration::from_secs(u64::from(
            cfg.photo_slideshow_secs.clamp(MIN_INTERVAL, MAX_INTERVAL),
        ))
    }

    fn set_image(&mut self, path: &Path, img: &Arc<Image>, tier: Tier) {
        self.handle = Some(handle_of(img));
        self.handle_for = Some(path.to_owned());
        self.decoded = (img.width, img.height);
        self.tier = tier;
        self.error = None;
        #[cfg(debug_assertions)]
        {
            self.shown_at = Some(Instant::now());
        }
    }

    /// True once the current photo is fully presentable (used to time debug screenshots).
    #[cfg(debug_assertions)]
    pub fn settled(&self) -> bool {
        self.error.is_some()
            || (self.handle.is_some()
                && self.tier >= Tier::Display
                && self.info.is_some()
                && self.visible_thumbs_ready())
    }

    #[cfg(debug_assertions)]
    fn visible_thumbs_ready(&self) -> bool {
        let (first, count) = self.strip;
        (first..(first + count).min(self.paths.len()))
            .all(|i| self.thumbs.contains_key(&i) || self.is_video(i))
    }
}

impl App {
    fn photo_caches(&mut self) {
        if self.ph.cache.is_none() {
            let cache = PhotoCache::new(CacheConfig::auto());
            let wake = self.wake_tx.clone();
            cache.set_notify(move || {
                let _ = wake.try_send(());
            });
            self.ph.cache = Some(cache);
        }
        if self.ph.thumb_cache.is_none() {
            let cache = PhotoCache::with_decoder(
                CacheConfig {
                    max_bytes: 8 << 20,
                    threads: 1,
                },
                Arc::new(|path: &Path, opts: &DecodeOptions| {
                    thumbnail(path, opts.max_size.unwrap_or(THUMB))
                }),
            );
            let wake = self.wake_tx.clone();
            cache.set_notify(move || {
                let _ = wake.try_send(());
            });
            self.ph.thumb_cache = Some(cache);
        }
    }

    /// Entry point from `open_media` for a photo path: show it now, list its folder in the background.
    pub(crate) fn photo_open(&mut self, path: PathBuf) -> Task<Message> {
        self.ph.paths = vec![path.clone()];
        self.ph.thumbs.clear();
        self.ph.index = 0;
        self.ph.strip = (0, ((self.win_size.width / STRIDE).ceil() as usize).max(1));
        self.ph.handle = None;
        self.ph.handle_for = None;
        let show = self.photo_show();
        let folder = Task::perform(
            bg::run(move || {
                let parent = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let list: Vec<PathBuf> = list_media(parent)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.path)
                    .collect();
                (path, list)
            }),
            |r| {
                r.map_or(Message::Noop, |(path, list)| {
                    Message::Photo(Msg::Folder(path, list))
                })
            },
        );
        Task::batch([show, folder])
    }

    pub(crate) fn close_photo(&mut self) {
        let cache = self.ph.cache.take();
        let thumbs = self.ph.thumb_cache.take();
        let keep_info = self.ph.info_open;
        self.ph = PhotoState {
            info_open: keep_info,
            ..Default::default()
        };
        if cache.is_some() || thumbs.is_some() {
            // A non-cancellable codec may be finishing a decode. Release the session's
            // caches without joining their workers on the UI thread.
            let _ = std::thread::Builder::new()
                .name("kinora-photo-close".into())
                .spawn(move || drop((cache, thumbs)));
        }
    }

    /// Display `paths[index]`: reset per-photo state, then request pixels, info and neighbours.
    fn photo_show(&mut self) -> Task<Message> {
        let Some(path) = self.ph.current().map(Path::to_owned) else {
            return Task::none();
        };
        self.photo_caches();
        self.title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        self.current = Some(path.clone());
        self.toast = None;
        self.home_error = None;
        let ph = &mut self.ph;
        ph.info = None;
        ph.error = None;
        ph.gps_shown = false;
        ph.anim = None;
        ph.anim_started = false;
        ph.full_requested = false;
        ph.trash_confirm = None;
        ph.view.reset();
        ph.boxed = display_box(self.win_size);

        let boxed = Some(ph.boxed);
        let cache = ph.cache.as_ref().expect("created above");
        let generation = cache.advance_generation();
        let hit = cache.request(&path, boxed, generation);
        cache.prefetch_neighbours(&ph.paths, ph.index, 2, boxed, generation);
        let mut tasks = Vec::new();
        match hit {
            Some(img) => {
                tracing::debug!(path = %path.display(), "prefetched photo ready");
                ph.set_image(&path, &img, Tier::Display);
            }
            None => {
                // First pixels: the embedded EXIF thumbnail, while the real decode runs.
                let p = path.clone();
                let done = path.clone();
                tasks.push(Task::perform(
                    bg::run(move || quick_preview(&p).map(Arc::new)),
                    move |r| Message::Photo(Msg::Preview(done.clone(), r.flatten())),
                ));
            }
        }
        let p = path.clone();
        tasks.push(Task::perform(
            bg::run(move || (image_info(&p).ok(), p)),
            |r| match r {
                Some((info, path)) => Message::Photo(Msg::Info(path, Box::new(info))),
                None => Message::Noop,
            },
        ));
        self.request_thumbs();
        Task::batch(tasks)
    }

    /// Request thumbnails around the visible filmstrip window (cancelling stale queued ones).
    fn request_thumbs(&mut self) {
        let ph = &mut self.ph;
        let Some(cache) = &ph.thumb_cache else { return };
        let (first, count) = ph.strip;
        let start = first.saturating_sub(3);
        let end = (first + count + 3).min(ph.paths.len());
        ph.thumbs.retain(|i, _| (start..end).contains(i));
        let generation = cache.advance_generation();
        // Farthest first: the pool serves the most recent (nearest the cursor) request first.
        let mut want: Vec<usize> = (start..end)
            .filter(|i| !ph.thumbs.contains_key(i) && !ph.is_video(*i))
            .collect();
        let centre = first + count / 2;
        want.sort_by_key(|&i| std::cmp::Reverse(i.abs_diff(centre)));
        for i in want {
            if let Some(img) = cache.request(&ph.paths[i], Some(THUMB), generation) {
                ph.thumbs.insert(i, handle_of(&img));
            }
        }
    }

    /// Drain finished decodes (called when a worker wakes the UI).
    pub(crate) fn sync_photo(&mut self) {
        let Some(current) = self.ph.current().map(Path::to_owned) else {
            return;
        };
        if let Some(cache) = self.ph.cache.as_ref() {
            for done in cache.poll() {
                if done.key.path != current {
                    continue;
                }
                let tier = match done.key.max_size {
                    Some(b) if b == self.ph.boxed => Tier::Display,
                    Some(b) if b == FULL_BOX => Tier::Full,
                    _ => continue,
                };
                match done.result {
                    Ok(img) if !self.ph.anim_started && tier >= self.ph.tier => {
                        tracing::info!(path = %current.display(), width = img.width, height = img.height, ?tier, "photo ready");
                        self.ph.set_image(&current, &img, tier);
                    }
                    Ok(_) => {}
                    Err(error)
                        if self.ph.handle.is_none()
                            || self.ph.handle_for.as_deref() != Some(&current) =>
                    {
                        self.ph.handle = None;
                        self.ph.error = Some(error);
                    }
                    Err(error) => tracing::warn!(error, "photo decode failed"),
                }
            }
        }
        if let Some(cache) = self.ph.thumb_cache.as_ref() {
            for done in cache.poll() {
                if let Ok(img) = done.result
                    && let Some(i) = self.ph.paths.iter().position(|p| *p == done.key.path)
                {
                    self.ph.thumbs.insert(i, handle_of(&img));
                }
            }
        }
        // First animation frame arrives: switch from the still to the animation.
        if !self.ph.anim_started
            && let Some(anim) = &self.ph.anim
            && let Some((img, _)) = anim.frame(0)
        {
            self.ph.handle = Some(handle_of(&img));
            self.ph.decoded = (img.width, img.height);
            self.ph.tier = Tier::Full; // later still-image decodes must not replace the animation
            self.ph.anim_started = true;
        }
    }

    pub(crate) fn photo_resized(&mut self) {
        if self.view != View::Photo {
            return;
        }
        let nb = display_box(self.win_size);
        self.ph.strip.1 = ((self.win_size.width / STRIDE).ceil() as usize).max(1);
        self.request_thumbs();
        if nb != self.ph.boxed
            && nb.0 * nb.1 > self.ph.boxed.0 * self.ph.boxed.1
            && self.ph.anim.is_none()
        {
            self.ph.boxed = nb;
            let (Some(cache), Some(path)) = (
                self.ph.cache.as_ref(),
                self.ph.current().map(Path::to_owned),
            ) else {
                return;
            };
            let generation = cache.generation();
            if let Some(img) = cache.request(&path, Some(nb), generation) {
                self.ph.set_image(&path, &img, Tier::Display);
            }
        }
    }

    fn maybe_request_full(&mut self) {
        let ph = &mut self.ph;
        let orig = ph.orig();
        if ph.tier != Tier::Display
            || ph.full_requested
            || ph.anim.is_some()
            || orig.0 == 0
            || ph.decoded.0 >= orig.0
        {
            return;
        }
        // Rotated photos keep decoded/orig in the same orientation, so comparing widths is enough.
        let have = ph.decoded.0 as f32 / orig.0 as f32;
        if ph.view.shown <= have * 1.05 {
            return;
        }
        let (Some(cache), Some(path)) = (ph.cache.as_ref(), ph.current().map(Path::to_owned))
        else {
            return;
        };
        ph.full_requested = true;
        let generation = cache.generation();
        if let Some(img) = cache.request(&path, Some(FULL_BOX), generation) {
            ph.set_image(&path, &img, Tier::Full);
        }
    }

    pub(crate) fn move_photo(&mut self, forward: bool) -> Task<Message> {
        let index = if forward {
            self.ph.index.checked_add(1)
        } else {
            self.ph.index.checked_sub(1)
        };
        index.map_or(Task::none(), |i| self.select_photo(i, false))
    }

    fn select_photo(&mut self, index: usize, force: bool) -> Task<Message> {
        let Some(path) = self.ph.paths.get(index).cloned() else {
            return Task::none();
        };
        if index == self.ph.index && !force {
            return Task::none();
        }
        if self.ph.is_video(index) {
            // Mixed folder: a video opens in the player.
            return Task::done(Message::Open(path));
        }
        self.ph.index = index;
        let (first, count) = self.ph.strip;
        let scroll = if index < first || index >= first + count {
            let new_first = index.saturating_sub(count / 2);
            self.ph.strip = (new_first, count);
            iced::widget::operation::scroll_to(
                iced::widget::Id::new("photo-filmstrip"),
                iced::widget::scrollable::AbsoluteOffset {
                    x: new_first as f32 * STRIDE,
                    y: 0.0,
                },
            )
        } else {
            Task::none()
        };
        Task::batch([self.photo_show(), scroll])
    }

    fn next_photo_index(&self) -> Option<usize> {
        let n = self.ph.paths.len();
        (1..n)
            .map(|d| (self.ph.index + d) % n)
            .find(|&i| !self.ph.is_video(i))
    }

    fn touch_slideshow(&mut self) {
        if self.ph.slideshow.is_some() {
            self.ph.slideshow = Some(self.now + self.ph.interval(&self.cfg));
        }
    }

    pub(crate) fn update_photo(&mut self, msg: Msg) -> Task<Message> {
        match msg {
            Msg::Folder(path, mut list) => {
                if self.view == View::Photo && self.current.as_ref() == Some(&path) {
                    if let Some(entry) = list.iter_mut().find(|e| e.file_name() == path.file_name())
                    {
                        entry.clone_from(&path);
                    } else {
                        list.push(path.clone());
                        list.sort_by(|a, b| kinora_image::natural_cmp_path(a, b));
                    }
                    self.ph.index = list.iter().position(|e| *e == path).unwrap_or_default();
                    self.ph.thumbs.clear();
                    self.ph.paths = list;
                    let count = self.ph.strip.1;
                    let new_first = self.ph.index.saturating_sub(count / 2);
                    self.ph.strip = (new_first, count);
                    self.photo_caches();
                    if let Some(cache) = &self.ph.cache {
                        let boxed = Some(self.ph.boxed);
                        cache.prefetch_neighbours(
                            &self.ph.paths,
                            self.ph.index,
                            2,
                            boxed,
                            cache.generation(),
                        );
                    }
                    self.request_thumbs();
                    if new_first > 0 {
                        return iced::widget::operation::scroll_to(
                            iced::widget::Id::new("photo-filmstrip"),
                            iced::widget::scrollable::AbsoluteOffset {
                                x: new_first as f32 * STRIDE,
                                y: 0.0,
                            },
                        );
                    }
                }
            }
            Msg::Info(path, info) => {
                if self.view == View::Photo && self.current.as_ref() == Some(&path) {
                    let animated = info.as_ref().as_ref().is_some_and(|i| i.animated);
                    self.ph.info = *info;
                    if animated && self.ph.anim.is_none() {
                        let boxed = self.ph.boxed;
                        self.ph.anim = Some(Anim::start(&path, boxed, self.wake_tx.clone()));
                    }
                    self.maybe_request_full();
                }
            }
            Msg::Preview(path, img) => {
                if self.view == View::Photo
                    && self.current.as_ref() == Some(&path)
                    && self.ph.tier < Tier::Display
                    && let Some(img) = img
                    && (self.ph.handle.is_none() || self.ph.handle_for.as_ref() != Some(&path))
                {
                    self.ph.set_image(&path, &img, Tier::Preview);
                }
            }
            Msg::Select(i) => {
                self.touch_slideshow();
                return self.select_photo(i, false);
            }
            Msg::Scroll { first, count } => {
                if self.ph.strip != (first, count) {
                    self.ph.strip = (first, count);
                    self.request_thumbs();
                }
            }
            Msg::Zoomed(scale) => {
                self.touch_slideshow();
                self.ph.view.mode = Mode::Custom(scale);
                self.ph.view.shown = scale;
                self.maybe_request_full();
            }
            Msg::Scale(scale) => {
                self.ph.view.shown = scale;
                self.maybe_request_full();
            }
            Msg::Interact => self.touch_slideshow(),
            Msg::ToggleActual => {
                self.touch_slideshow();
                let to = if self.ph.view.mode == Mode::Actual {
                    Mode::Fit
                } else {
                    Mode::Actual
                };
                self.ph.view.set(to);
                if to == Mode::Actual {
                    self.ph.view.shown = 1.0;
                    self.maybe_request_full();
                }
            }
            Msg::ZoomStep(f) => {
                self.touch_slideshow();
                self.ph.view.zoom_step(f);
                self.ph.view.shown = match self.ph.view.mode {
                    Mode::Custom(s) => s,
                    _ => self.ph.view.shown,
                };
                self.maybe_request_full();
            }
            Msg::Fit => {
                self.touch_slideshow();
                self.ph.view.set(Mode::Fit);
            }
            Msg::Cycle => {
                self.touch_slideshow();
                self.ph.view.cycle();
                if self.ph.view.mode == Mode::Actual {
                    self.ph.view.shown = 1.0;
                    self.maybe_request_full();
                }
            }
            Msg::Actual => {
                self.touch_slideshow();
                self.ph.view.set(Mode::Actual);
                self.ph.view.shown = 1.0;
                self.maybe_request_full();
            }
            Msg::Rotate(cw) => {
                self.touch_slideshow();
                self.ph.view.rotate(cw);
            }
            Msg::InfoToggle => self.ph.info_open = !self.ph.info_open,
            Msg::RevealGps => self.ph.gps_shown = true,
            Msg::SlideshowToggle => {
                self.ph.slideshow = match self.ph.slideshow {
                    Some(_) => None,
                    None => Some(self.now + self.ph.interval(&self.cfg)),
                };
            }
            Msg::SlideshowTick(now) => {
                self.now = now;
                if self.ph.slideshow.is_some_and(|at| now >= at) {
                    self.ph.slideshow = Some(now + self.ph.interval(&self.cfg));
                    if let Some(next) = self.next_photo_index() {
                        return self.select_photo(next, false);
                    }
                }
            }
            Msg::SlideshowInterval(delta) => {
                let secs = (self.cfg.photo_slideshow_secs as i32 + delta)
                    .clamp(MIN_INTERVAL as i32, MAX_INTERVAL as i32);
                self.cfg.photo_slideshow_secs = secs as u32;
                self.touch_slideshow();
                let cfg = self.cfg.clone();
                return Task::perform(bg::run(move || cfg.save()), |_| Message::Noop);
            }
            Msg::AnimTick => {
                if let Some(anim) = &mut self.ph.anim
                    && let Some((img, _)) = anim.step()
                {
                    self.ph.handle = Some(handle_of(&img));
                    self.ph.decoded = (img.width, img.height);
                }
            }
            Msg::CopyImage => {
                let Some(path) = self.ph.current().map(Path::to_owned) else {
                    return Task::none();
                };
                self.toast = Some(("Copying image…".into(), Instant::now()));
                let p = path.clone();
                return Task::perform(bg::run(move || clip::copy_image(&p)), move |r| {
                    Message::Photo(Msg::Copied(
                        path.clone(),
                        r.unwrap_or_else(|| Err("could not start".into())),
                    ))
                });
            }
            Msg::Copied(path, result) => match result {
                Ok(()) => {
                    self.toast = Some(("Image copied to the clipboard".into(), Instant::now()))
                }
                Err(error) => {
                    tracing::warn!(
                        error,
                        "image clipboard unavailable, copying the path instead"
                    );
                    self.toast = Some((
                        "Couldn't copy the image (needs wl-clipboard or xclip); copied the file path instead".into(),
                        Instant::now(),
                    ));
                    return iced::clipboard::write(path.to_string_lossy().into_owned());
                }
            },
            Msg::AskTrash => {
                if self.ph.current().is_some() {
                    self.ph.trash_confirm = Some(self.ph.index);
                }
            }
            Msg::TrashCancel => self.ph.trash_confirm = None,
            Msg::TrashConfirm => {
                let Some(i) = self.ph.trash_confirm.take() else {
                    return Task::none();
                };
                let Some(path) = self.ph.paths.get(i).cloned() else {
                    return Task::none();
                };
                let p = path.clone();
                return Task::perform(bg::run(move || clip::trash(&p)), move |r| {
                    Message::Photo(Msg::Trashed(
                        path.clone(),
                        r.unwrap_or_else(|| Err("could not start".into())),
                    ))
                });
            }
            Msg::Trashed(path, result) => {
                if let Err(error) = result {
                    self.toast = Some((format!("Couldn't move to Trash: {error}"), Instant::now()));
                    return Task::none();
                }
                let Some(pos) = self.ph.paths.iter().position(|p| *p == path) else {
                    return Task::none();
                };
                for cache in [&self.ph.cache, &self.ph.thumb_cache].into_iter().flatten() {
                    cache.invalidate(&path);
                }
                self.ph.paths.remove(pos);
                self.ph.thumbs.clear();
                self.toast = Some(("Moved to Trash".into(), Instant::now()));
                if self.ph.paths.is_empty() {
                    self.close_photo();
                    self.view = View::Home;
                    self.current = None;
                    self.title.clear();
                    return Task::none();
                }
                // Deleting the current photo shows its successor (or the new last one).
                let next = if pos < self.ph.index {
                    self.ph.index - 1
                } else {
                    self.ph.index
                };
                let next = next.min(self.ph.paths.len() - 1);
                let toast = self.toast.take();
                let task = self.select_photo(next, true);
                self.toast = toast;
                return task;
            }
        }
        Task::none()
    }

    pub(crate) fn photo_key(&mut self, key: &Key, action: Option<Action>) -> Option<Task<Message>> {
        if self.view != View::Photo || self.settings_open {
            return None;
        }
        if self.ph.trash_confirm.is_some() {
            return Some(match key.as_ref() {
                Key::Named(Named::Enter) => self.update_photo(Msg::TrashConfirm),
                Key::Named(Named::Escape) => self.update_photo(Msg::TrashCancel),
                _ => Task::none(),
            });
        }
        let msg = match action? {
            Action::PhotoSlideshow => Msg::SlideshowToggle,
            Action::PhotoTrash => Msg::AskTrash,
            Action::PhotoPrev => return Some(self.photo_nav(false)),
            Action::PhotoNext => return Some(self.photo_nav(true)),
            Action::PhotoFirst => return Some(self.photo_jump(0)),
            Action::PhotoLast => {
                return Some(self.photo_jump(self.ph.paths.len().saturating_sub(1)));
            }
            Action::PhotoFit => Msg::Fit,
            Action::PhotoActual => Msg::Actual,
            Action::PhotoCycleZoom => Msg::Cycle,
            Action::PhotoRotateCw => Msg::Rotate(true),
            Action::PhotoRotateCcw => Msg::Rotate(false),
            Action::PhotoInfo => Msg::InfoToggle,
            Action::PhotoZoomIn => Msg::ZoomStep(1.25),
            Action::PhotoZoomOut => Msg::ZoomStep(0.8),
            Action::PhotoCopy => Msg::CopyImage,
            _ => return None,
        };
        Some(self.update_photo(msg))
    }

    fn photo_nav(&mut self, forward: bool) -> Task<Message> {
        self.touch_slideshow();
        self.move_photo(forward)
    }

    fn photo_jump(&mut self, index: usize) -> Task<Message> {
        self.touch_slideshow();
        self.select_photo(index, false)
    }

    pub(crate) fn photo_subscriptions(&self) -> Vec<Subscription<Message>> {
        let mut subs = Vec::new();
        if self.view != View::Photo {
            return subs;
        }
        // Timers exist only while a slideshow or a multi-frame animation is actually running.
        if let Some(at) = self.ph.slideshow
            && self.ph.trash_confirm.is_none()
        {
            let wait = at
                .saturating_duration_since(self.now)
                .max(Duration::from_millis(1));
            subs.push(iced::time::every(wait).map(|now| Message::Photo(Msg::SlideshowTick(now))));
        }
        if let Some(anim) = &self.ph.anim
            && anim.len() > 1
        {
            subs.push(iced::time::every(anim.delay()).map(|_| Message::Photo(Msg::AnimTick)));
        }
        subs
    }

    #[cfg(debug_assertions)]
    pub(crate) fn photo_screenshot_ready(&self) -> bool {
        self.home_error.is_some() || self.ph.settled()
    }

    /// iced_wgpu uploads raster images of 2 MiB or more on a worker thread and draws nothing
    /// until that finishes (then it requests a redraw), so a screenshot taken straight after the
    /// texture appears would show a blank photo. Give the upload time to land first.
    #[cfg(debug_assertions)]
    pub(crate) fn photo_texture_resident(&self) -> bool {
        const UPLOAD_GRACE: Duration = Duration::from_millis(600);
        self.home_error.is_some()
            || self
                .ph
                .shown_at
                .is_some_and(|at| at.elapsed() >= UPLOAD_GRACE)
    }
}
