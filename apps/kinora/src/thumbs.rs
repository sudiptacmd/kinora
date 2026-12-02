//! Seek-bar hover thumbnails and poster generation.
//!
//! A dedicated worker thread owns a preview extractor (its own demuxer and
//! decoder, independent of playback). Hover requests are coalesced: only the newest wanted bucket is
//! ever processed ("latest wins"). Finished images are cached in a small LRU at 10 s granularity.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};

use iced::widget::image::Handle;
use kinora_core::{Micros, RgbaImage, VideoFrame};
use kinora_media::InterruptHandle;

/// Thumbnail granularity: one image per 10 s of media.
pub const BUCKET_US: Micros = 10_000_000;
/// Cached thumbnails (240 px wide RGBA: about 2 MiB at the cap for 16:9 video).
pub const CACHE_CAP: usize = 16;
/// Thumbnail width in pixels.
pub const THUMB_WIDTH: u32 = 240;

pub fn bucket_of(t: Micros) -> i64 {
    (t.max(0) + BUCKET_US / 2) / BUCKET_US
}

pub fn bucket_time(bucket: i64, duration: Micros) -> Micros {
    (bucket * BUCKET_US).min(duration.max(0))
}

/// Small LRU keyed by bucket index.
#[derive(Debug)]
pub struct ThumbCache<V> {
    cap: usize,
    map: HashMap<i64, V>,
    order: VecDeque<i64>,
}

impl<V> ThumbCache<V> {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&mut self, bucket: i64) -> Option<&V> {
        if self.map.contains_key(&bucket) {
            self.order.retain(|b| *b != bucket);
            self.order.push_back(bucket);
        }
        self.map.get(&bucket)
    }

    pub fn insert(&mut self, bucket: i64, value: V) {
        self.order.retain(|b| *b != bucket);
        self.order.push_back(bucket);
        self.map.insert(bucket, value);
        while self.order.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

struct Job {
    generation: u64,
    bucket: i64,
    at: Micros,
}

#[derive(Default)]
struct Shared {
    /// New media to read from: `(generation, uri)`.
    source: Option<(u64, PathBuf)>,
    /// Newest hover request (older ones are overwritten).
    want: Option<Job>,
    quit: bool,
}

struct Done {
    generation: u64,
    bucket: i64,
    image: Option<RgbaImage>,
}

struct Worker {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    done: Receiver<Done>,
    interrupt: InterruptHandle,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn spawn(wake: async_channel::Sender<()>) -> Option<Self> {
        let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let (tx, done) = mpsc::channel();
        let state = Arc::clone(&shared);
        let interrupt = InterruptHandle::new();
        let worker_interrupt = interrupt.clone();
        let join = std::thread::Builder::new()
            .name("kinora-thumbs".into())
            .spawn(move || run_worker(&state, &tx, &wake, worker_interrupt))
            .ok()?;
        Some(Self {
            shared,
            done,
            interrupt,
            join: Some(join),
        })
    }

    fn update(&self, f: impl FnOnce(&mut Shared)) {
        let (lock, cv) = &*self.shared;
        f(&mut lock.lock().unwrap_or_else(|e| e.into_inner()));
        cv.notify_one();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.interrupt.interrupt();
        self.update(|s| s.quit = true);
        // Decoder cleanup runs on the background worker so the UI can return immediately.
        drop(self.join.take());
    }
}

#[cfg(feature = "ffmpeg")]
enum Preview {
    Sandboxed(kinora_media::remote::SandboxedThumbnail),
    InProcess(Box<kinora_media::ffmpeg::ThumbnailExtractor>),
}

#[cfg(feature = "ffmpeg")]
impl Preview {
    fn open(path: &Path, width: u32, interrupt: InterruptHandle) -> kinora_media::Result<Self> {
        if kinora_media::remote::enabled() {
            kinora_media::remote::SandboxedThumbnail::open_file(path, width, interrupt)
                .map(Self::Sandboxed)
        } else {
            kinora_media::ffmpeg::ThumbnailExtractor::open_with(
                &path.to_string_lossy(),
                width,
                &Default::default(),
            )
            .map(Box::new)
            .map(Self::InProcess)
        }
    }

    fn thumbnail_at(&mut self, at: Micros) -> kinora_media::Result<RgbaImage> {
        match self {
            Self::Sandboxed(extractor) => extractor.thumbnail_at(at),
            Self::InProcess(extractor) => extractor.thumbnail_at(at),
        }
    }
}

#[cfg(feature = "ffmpeg")]
fn run_worker(
    state: &(Mutex<Shared>, Condvar),
    tx: &mpsc::Sender<Done>,
    wake: &async_channel::Sender<()>,
    interrupt: InterruptHandle,
) {
    let (lock, cv) = state;
    let mut current: Option<(u64, PathBuf)> = None;
    let mut extractor: Option<Preview> = None;
    let mut failed = false;
    loop {
        let job = {
            let mut shared = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !shared.quit && shared.source.is_none() && shared.want.is_none() {
                shared = cv.wait(shared).unwrap_or_else(|e| e.into_inner());
            }
            if shared.quit {
                return;
            }
            if let Some(source) = shared.source.take() {
                current = Some(source);
                extractor = None;
                failed = false;
            }
            shared.want.take()
        };
        let Some(job) = job else { continue };
        let Some((generation, uri)) = current.as_ref().filter(|(g, _)| *g == job.generation) else {
            continue;
        };
        if extractor.is_none() && !failed {
            match Preview::open(uri, THUMB_WIDTH, interrupt.clone()) {
                Ok(ex) => extractor = Some(ex),
                Err(error) => {
                    tracing::debug!(%error, "thumbnails unavailable");
                    failed = true;
                }
            }
        }
        let image = extractor
            .as_mut()
            .and_then(|ex| match ex.thumbnail_at(job.at) {
                Ok(image) => Some(image),
                Err(error) => {
                    tracing::debug!(%error, at = job.at, "thumbnail failed");
                    None
                }
            });
        let _ = tx.send(Done {
            generation: *generation,
            bucket: job.bucket,
            image,
        });
        let _ = wake.try_send(());
    }
}

#[cfg(not(feature = "ffmpeg"))]
fn run_worker(
    state: &(Mutex<Shared>, Condvar),
    _: &mpsc::Sender<Done>,
    _: &async_channel::Sender<()>,
    _: InterruptHandle,
) {
    let (lock, cv) = state;
    let mut shared = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !shared.quit {
        shared = cv.wait(shared).unwrap_or_else(|e| e.into_inner());
    }
}

/// UI-side handle: cache, current image and the lazily started worker.
pub struct Thumbs {
    wake: async_channel::Sender<()>,
    worker: Option<Worker>,
    generation: u64,
    uri: Option<PathBuf>,
    duration: Micros,
    cache: ThumbCache<Handle>,
    requested: Option<i64>,
    shown: Option<(i64, Handle)>,
}

impl std::fmt::Debug for Thumbs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbs")
            .field("generation", &self.generation)
            .field("cached", &self.cache.len())
            .finish_non_exhaustive()
    }
}

impl Thumbs {
    pub fn new(wake: async_channel::Sender<()>) -> Self {
        Self {
            wake,
            worker: None,
            generation: 0,
            uri: None,
            duration: 0,
            cache: ThumbCache::new(CACHE_CAP),
            requested: None,
            shown: None,
        }
    }

    /// Points the worker at new media (`None` disables thumbnails, e.g. for streams and audio).
    pub fn set_source(&mut self, uri: Option<PathBuf>) {
        self.generation += 1;
        self.cache.clear();
        self.requested = None;
        self.shown = None;
        self.duration = 0;
        self.uri = uri;
        self.worker = None;
    }

    pub fn set_duration(&mut self, duration: Micros) {
        self.duration = duration;
    }

    pub fn enabled(&self) -> bool {
        self.uri.is_some() && self.duration > 0
    }

    /// The pointer is over `at`: queue the bucket unless cached or already asked for.
    pub fn hover(&mut self, at: Micros) {
        if !self.enabled() {
            return;
        }
        let bucket = bucket_of(at);
        if let Some(handle) = self.cache.get(bucket) {
            self.shown = Some((bucket, handle.clone()));
            return;
        }
        if self.requested == Some(bucket) {
            return;
        }
        let Some(uri) = self.uri.clone() else { return };
        if self.worker.is_none() {
            self.worker = Worker::spawn(self.wake.clone());
            if let Some(worker) = &self.worker {
                let generation = self.generation;
                worker.update(|s| s.source = Some((generation, uri)));
            }
        }
        let Some(worker) = &self.worker else { return };
        self.requested = Some(bucket);
        let job = Job {
            generation: self.generation,
            bucket,
            at: bucket_time(bucket, self.duration),
        };
        worker.update(|s| s.want = Some(job));
    }

    /// Collects finished images; returns whether the displayed thumbnail changed.
    pub fn poll(&mut self) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        let mut changed = false;
        while let Ok(done) = worker.done.try_recv() {
            if done.generation != self.generation {
                continue;
            }
            if let Some(image) = done.image {
                let handle = Handle::from_rgba(image.width, image.height, image.data);
                self.cache.insert(done.bucket, handle.clone());
                if self.requested == Some(done.bucket) || self.shown.is_none() {
                    self.shown = Some((done.bucket, handle));
                    changed = true;
                }
            }
        }
        changed
    }

    /// Most recent thumbnail to show above the hover time (kept while the next one loads).
    pub fn shown(&self) -> Option<&Handle> {
        self.shown.as_ref().map(|(_, h)| h)
    }

    pub fn clear_view(&mut self) {
        self.requested = None;
    }
}

// ---- posters ----------------------------------------------------------------------------------

/// Posters kept in the cache directory before the oldest are pruned.
pub const MAX_POSTERS: usize = 300;

/// Makes a poster for `media` if none exists (blocking: decodes video; run on a background thread).
/// Returns the media path and a handle to the PNG.
#[cfg(feature = "ffmpeg")]
pub fn generate_poster(
    media: &Path,
    frame: Arc<VideoFrame>,
    interrupt: InterruptHandle,
) -> Option<(PathBuf, Handle)> {
    let cache = crate::poster::cache_dir()?;
    let target = crate::poster::poster_path(&cache, media);
    if !target.is_file() {
        let image = kinora_media::frame_to_rgba_width(&frame, 320);
        drop(frame);
        let image = if !kinora_media::ffmpeg::is_mostly_black(&image) {
            image
        } else if kinora_media::remote::enabled() {
            kinora_media::remote::SandboxedThumbnail::open_file(media, 320, interrupt)
                .and_then(|mut ex| ex.poster())
                .ok()?
        } else {
            kinora_media::ffmpeg::poster_frame(&media.to_string_lossy(), 320).ok()?
        };
        let dir = target.parent()?;
        std::fs::create_dir_all(dir).ok()?;
        let tmp = dir.join(format!(".poster.{}.tmp", std::process::id()));
        let written =
            kinora_media::save_png(&image, &tmp).is_ok() && std::fs::rename(&tmp, &target).is_ok();
        if !written {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        prune_posters(&cache.join("posters"), MAX_POSTERS);
    }
    Some((media.to_owned(), Handle::from_path(target)))
}

#[cfg(not(feature = "ffmpeg"))]
pub fn generate_poster(
    _: &Path,
    _: Arc<VideoFrame>,
    _: InterruptHandle,
) -> Option<(PathBuf, Handle)> {
    None
}

/// Deletes the least recently modified poster folders beyond `keep`.
pub fn prune_posters(root: &std::path::Path, keep: usize) {
    let Ok(read) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<_> = read
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if dirs.len() <= keep {
        return;
    }
    dirs.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in dirs.into_iter().skip(keep) {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_round_to_ten_seconds() {
        assert_eq!(bucket_of(0), 0);
        assert_eq!(bucket_of(4_999_999), 0);
        assert_eq!(bucket_of(5_000_000), 1);
        assert_eq!(bucket_of(94_000_000), 9);
        assert_eq!(bucket_of(-5), 0);
        assert_eq!(bucket_time(9, 60_000_000), 60_000_000);
        assert_eq!(bucket_time(2, 600_000_000), 20_000_000);
    }

    #[test]
    fn lru_evicts_least_recently_used() {
        let mut cache = ThumbCache::new(3);
        for i in 0..3 {
            cache.insert(i, i * 10);
        }
        assert_eq!(cache.get(0), Some(&0)); // touch 0
        cache.insert(3, 30); // evicts 1
        assert!(cache.get(1).is_none());
        assert!(cache.get(0).is_some() && cache.get(2).is_some() && cache.get(3).is_some());
        assert_eq!(cache.len(), 3);
        cache.insert(3, 31);
        assert_eq!(cache.get(3), Some(&31));
        assert_eq!(cache.len(), 3);
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn cache_cap_is_respected_under_load() {
        let mut cache = ThumbCache::new(CACHE_CAP);
        for i in 0..1_000 {
            cache.insert(i, ());
        }
        assert_eq!(cache.len(), CACHE_CAP);
        assert!(cache.get(999).is_some() && cache.get(0).is_none());
    }

    #[test]
    fn prune_keeps_newest() {
        let root = std::env::temp_dir().join(format!("kinora-posters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for i in 0..5 {
            let dir = root.join(format!("p{i}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("poster.png"), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        prune_posters(&root, 2);
        let mut left: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["p3", "p4"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
