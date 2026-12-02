//! Background decode pool with a byte-bounded LRU cache and generation-tagged requests.
//!
//! Usage pattern in a viewer:
//! 1. User navigates: `let g = cache.advance_generation();` (queued work for older generations is
//!    cancelled, and results still in flight for them are cached but never delivered).
//! 2. `cache.request(path, max_size, g)` for the photo to show: returns pixels immediately on a hit,
//!    otherwise queues a high-priority decode and `poll()` later returns a [`Completed`].
//! 3. `cache.prefetch_neighbours(&list, idx, 2, max_size, g)` warms the cache around the cursor.

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crate::decode::{DecodeOptions, decode};
use crate::error::Result;
use crate::format::{MediaKind, media_kind};
use crate::image::Image;

/// Identity of a cached decode: file plus requested bounding box.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    /// File path.
    pub path: PathBuf,
    /// Requested bounding box (`None` = full resolution).
    pub max_size: Option<(u32, u32)>,
}

/// Cache sizing.
#[derive(Debug, Clone, Copy)]
pub struct CacheConfig {
    /// Maximum bytes of decoded pixels kept (LRU eviction beyond this).
    pub max_bytes: usize,
    /// Decode worker threads.
    pub threads: usize,
}

impl CacheConfig {
    /// Budget for decoded pixels: a sixteenth of available RAM, clamped to 64–256 MiB
    /// (128 MiB when available RAM cannot be determined).
    pub fn auto() -> Self {
        let max_bytes = available_memory_bytes().map_or(128 << 20, |avail| {
            usize::try_from(avail / 16)
                .unwrap_or(usize::MAX)
                .clamp(64 << 20, 256 << 20)
        });
        Self {
            max_bytes,
            ..Self::default()
        }
    }
}

/// Free RAM in bytes (`MemAvailable` on Linux); `None` where there is no cheap safe query.
pub fn available_memory_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kib: u64 = text
            .lines()
            .find_map(|l| l.strip_prefix("MemAvailable:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        kib.checked_mul(1024)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

impl Default for CacheConfig {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        Self {
            max_bytes: 512 << 20,
            threads: (cpus / 2).clamp(1, 4),
        }
    }
}

/// Result delivered by [`PhotoCache::poll`].
#[derive(Debug, Clone)]
pub struct Completed {
    /// What was decoded.
    pub key: CacheKey,
    /// Generation the request was made under.
    pub generation: u64,
    /// Pixels, or a human-readable error.
    pub result: std::result::Result<Arc<Image>, String>,
}

/// Decode function used by the pool (injectable for tests).
pub type DecodeFn = dyn Fn(&Path, &DecodeOptions) -> Result<Image> + Send + Sync;

/// Least-recently-used map bounded by total pixel bytes.
#[derive(Debug)]
pub struct LruBytes<K> {
    map: HashMap<K, (Arc<Image>, u64)>,
    bytes: usize,
    max_bytes: usize,
    tick: u64,
}

impl<K: std::hash::Hash + Eq + Clone> LruBytes<K> {
    /// New empty cache with the given budget.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            map: HashMap::new(),
            bytes: 0,
            max_bytes,
            tick: 0,
        }
    }

    /// Fetch and mark as most recently used.
    pub fn get(&mut self, k: &K) -> Option<Arc<Image>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(k).map(|e| {
            e.1 = t;
            Arc::clone(&e.0)
        })
    }

    /// Whether `k` is present (does not touch recency).
    pub fn contains(&self, k: &K) -> bool {
        self.map.contains_key(k)
    }

    /// Insert, evicting least-recently-used entries until within budget. An image larger than the
    /// whole budget is not stored. Returns the number of evicted entries.
    pub fn insert(&mut self, k: K, img: Arc<Image>) -> usize {
        self.remove(&k);
        let sz = img.byte_len();
        if sz > self.max_bytes {
            return 0;
        }
        let mut evicted = 0;
        while self.bytes + sz > self.max_bytes {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, v)| v.1)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.remove(&oldest);
            evicted += 1;
        }
        self.tick += 1;
        self.bytes += sz;
        self.map.insert(k, (img, self.tick));
        evicted
    }

    /// Remove one entry.
    pub fn remove(&mut self, k: &K) -> Option<Arc<Image>> {
        let (img, _) = self.map.remove(k)?;
        self.bytes -= img.byte_len();
        Some(img)
    }

    /// Drop entries matching the predicate.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        let drop_keys: Vec<K> = self.map.keys().filter(|k| !keep(k)).cloned().collect();
        for k in drop_keys {
            self.remove(&k);
        }
    }

    /// Bytes currently held.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Snapshot of cache state for diagnostics/UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    /// Decoded images held.
    pub entries: usize,
    /// Bytes held.
    pub bytes: usize,
    /// Jobs waiting for a worker.
    pub queued: usize,
    /// Jobs queued or decoding.
    pub in_flight: usize,
}

#[derive(Debug, Clone, Copy)]
struct Wanted {
    generation: u64,
    deliver: bool,
}

struct Job {
    key: CacheKey,
}

struct State {
    lru: LruBytes<CacheKey>,
    queue: VecDeque<Job>,
    inflight: HashMap<CacheKey, Wanted>,
    /// Keys currently being decoded by a worker (subset of `inflight`).
    running: HashSet<CacheKey>,
    done: VecDeque<Completed>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake_workers: Condvar,
    generation: AtomicU64,
    decoder: Arc<DecodeFn>,
    notify: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// Background-decoding, byte-bounded LRU photo cache. Dropping it stops and joins the workers.
pub struct PhotoCache {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for PhotoCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PhotoCache")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl PhotoCache {
    /// Start a cache using the real decoder.
    pub fn new(config: CacheConfig) -> Self {
        Self::with_decoder(config, Arc::new(|p: &Path, o: &DecodeOptions| decode(p, o)))
    }

    /// Start a cache with a custom decode function (tests, or wrapping with extra processing).
    pub fn with_decoder(config: CacheConfig, decoder: Arc<DecodeFn>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                lru: LruBytes::new(config.max_bytes),
                queue: VecDeque::new(),
                inflight: HashMap::new(),
                running: HashSet::new(),
                done: VecDeque::new(),
                shutdown: false,
            }),
            wake_workers: Condvar::new(),
            generation: AtomicU64::new(0),
            decoder,
            notify: Mutex::new(None),
        });
        let workers = (0..config.threads.max(1))
            .filter_map(|i| {
                let s = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name(format!("kinora-photo-{i}"))
                    .spawn(move || worker(s))
                    .ok()
            })
            .collect();
        Self { shared, workers }
    }

    /// Register a callback invoked (from a worker thread) whenever a result becomes available for
    /// [`poll`](Self::poll), e.g. to wake the UI event loop.
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.shared.notify.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::new(f));
    }

    /// Current generation.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// Start a new generation (call on every navigation). Queued jobs of older generations are
    /// cancelled; decodes already running finish into the cache but are not delivered.
    pub fn advance_generation(&self) -> u64 {
        let g = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mut st = self.shared.lock();
        let st = &mut *st;
        let inflight = &mut st.inflight;
        st.queue.retain(|j| match inflight.get(&j.key) {
            Some(w) if w.generation >= g => true,
            _ => {
                inflight.remove(&j.key);
                false
            }
        });
        st.done.retain(|c| c.generation >= g);
        g
    }

    /// Cached pixels, if present (marks as recently used).
    pub fn get(&self, path: &Path, max_size: Option<(u32, u32)>) -> Option<Arc<Image>> {
        self.shared.lock().lru.get(&CacheKey {
            path: path.to_path_buf(),
            max_size,
        })
    }

    /// Foreground request. Returns pixels on a cache hit; otherwise queues a high-priority decode
    /// (ahead of prefetches) whose result arrives via [`poll`](Self::poll) if `generation` is
    /// still current by then.
    pub fn request(
        &self,
        path: &Path,
        max_size: Option<(u32, u32)>,
        generation: u64,
    ) -> Option<Arc<Image>> {
        let key = CacheKey {
            path: path.to_path_buf(),
            max_size,
        };
        let mut st = self.shared.lock();
        if let Some(img) = st.lru.get(&key) {
            return Some(img);
        }
        self.enqueue(&mut st, key, generation, true, true);
        None
    }

    /// Low-priority decode into the cache; nothing is delivered through `poll`.
    pub fn prefetch(&self, path: &Path, max_size: Option<(u32, u32)>, generation: u64) {
        let key = CacheKey {
            path: path.to_path_buf(),
            max_size,
        };
        let mut st = self.shared.lock();
        if st.lru.contains(&key) {
            return;
        }
        self.enqueue(&mut st, key, generation, false, false);
    }

    /// Prefetch photos within `radius` of `current` in `list` (nearest first, forward before
    /// backward). Videos in the list are skipped.
    pub fn prefetch_neighbours(
        &self,
        list: &[PathBuf],
        current: usize,
        radius: usize,
        max_size: Option<(u32, u32)>,
        generation: u64,
    ) {
        for d in 1..=radius {
            for idx in [current.checked_add(d), current.checked_sub(d)]
                .into_iter()
                .flatten()
            {
                if let Some(p) = list.get(idx)
                    && media_kind(p) == Some(MediaKind::Photo)
                {
                    self.prefetch(p, max_size, generation);
                }
            }
        }
    }

    fn enqueue(&self, st: &mut State, key: CacheKey, generation: u64, deliver: bool, front: bool) {
        match st.inflight.get_mut(&key) {
            Some(w) => {
                w.generation = w.generation.max(generation);
                w.deliver |= deliver;
                if front && let Some(pos) = st.queue.iter().position(|j| j.key == key) {
                    let job = st.queue.remove(pos).expect("position is valid");
                    st.queue.push_front(job);
                }
            }
            None => {
                st.inflight.insert(
                    key.clone(),
                    Wanted {
                        generation,
                        deliver,
                    },
                );
                let job = Job { key };
                if front {
                    st.queue.push_front(job)
                } else {
                    st.queue.push_back(job)
                }
                self.shared.wake_workers.notify_one();
            }
        }
    }

    /// Drain finished foreground requests whose generation is still current.
    pub fn poll(&self) -> Vec<Completed> {
        let g = self.generation();
        let mut st = self.shared.lock();
        st.done.drain(..).filter(|c| c.generation >= g).collect()
    }

    /// Forget everything cached for `path` (call when a file changes or is deleted).
    pub fn invalidate(&self, path: &Path) {
        self.shared.lock().lru.retain(|k| k.path != path);
    }

    /// Drop all cached pixels (queued work is unaffected).
    pub fn clear(&self) {
        self.shared.lock().lru.retain(|_| false);
    }

    /// Diagnostics snapshot.
    pub fn stats(&self) -> CacheStats {
        let st = self.shared.lock();
        CacheStats {
            entries: st.lru.len(),
            bytes: st.lru.bytes(),
            queued: st.queue.len(),
            in_flight: st.inflight.len(),
        }
    }
}

impl Drop for PhotoCache {
    fn drop(&mut self) {
        self.shared.lock().shutdown = true;
        self.shared.wake_workers.notify_all();
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

fn worker(shared: Arc<Shared>) {
    loop {
        // Take the next job that is still wanted.
        let key = {
            let mut st = shared.lock();
            loop {
                if st.shutdown {
                    return;
                }
                let cur = shared.generation.load(Ordering::Acquire);
                let Some(job) = st.queue.pop_front() else {
                    st = shared
                        .wake_workers
                        .wait(st)
                        .unwrap_or_else(|p| p.into_inner());
                    continue;
                };
                match st.inflight.get(&job.key) {
                    Some(w) if w.generation >= cur => {
                        st.running.insert(job.key.clone());
                        break job.key;
                    }
                    _ => {
                        st.inflight.remove(&job.key); // stale: cancelled before it started
                    }
                }
            }
        };

        let opts = DecodeOptions {
            max_size: key.max_size,
            ..Default::default()
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| (shared.decoder)(&key.path, &opts)))
            .unwrap_or_else(|_| Err(crate::error::Error::Decode("decoder panicked".into())));

        let mut notify = false;
        {
            let mut st = shared.lock();
            st.running.remove(&key);
            let wanted = st.inflight.remove(&key);
            let result = match outcome {
                Ok(img) => {
                    let img = Arc::new(img);
                    st.lru.insert(key.clone(), Arc::clone(&img)); // useful even if stale
                    Ok(img)
                }
                Err(e) => Err(e.to_string()),
            };
            if let Some(w) = wanted
                && w.deliver
                && w.generation >= shared.generation.load(Ordering::Acquire)
            {
                st.done.push_back(Completed {
                    key,
                    generation: w.generation,
                    result,
                });
                notify = true;
            }
        }
        if notify {
            let cb = shared
                .notify
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if let Some(cb) = cb {
                cb();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    fn img(bytes: usize) -> Arc<Image> {
        Arc::new(Image::new((bytes / 4) as u32, 1, vec![0; bytes]).unwrap())
    }

    fn key(n: &str) -> CacheKey {
        CacheKey {
            path: n.into(),
            max_size: None,
        }
    }

    #[test]
    fn lru_evicts_least_recent_by_bytes() {
        let mut c = LruBytes::new(1000);
        c.insert(key("a"), img(400));
        c.insert(key("b"), img(400));
        assert!(c.get(&key("a")).is_some()); // a is now most recent
        let ev = c.insert(key("c"), img(400)); // needs room: evicts b
        assert_eq!(ev, 1);
        assert!(c.contains(&key("a")) && c.contains(&key("c")) && !c.contains(&key("b")));
        assert_eq!(c.bytes(), 800);
        // Oversized entries are not stored and do not flush the cache.
        c.insert(key("huge"), img(5000));
        assert!(!c.contains(&key("huge")));
        assert_eq!(c.len(), 2);
        // Re-inserting the same key replaces accounting.
        c.insert(key("a"), img(100));
        assert_eq!(c.bytes(), 500);
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    fn fake(delay_ms: u64, calls: Arc<AtomicUsize>) -> Arc<DecodeFn> {
        Arc::new(move |p: &Path, _o: &DecodeOptions| {
            calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(delay_ms));
            if p.to_string_lossy().contains("bad") {
                return Err(crate::error::Error::Decode("boom".into()));
            }
            Ok(Image::new(2, 2, vec![7; 16]).unwrap())
        })
    }

    #[test]
    fn request_decodes_then_hits_cache() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = PhotoCache::with_decoder(
            CacheConfig {
                max_bytes: 1 << 20,
                threads: 2,
            },
            fake(1, calls.clone()),
        );
        let g = cache.advance_generation();
        assert!(cache.request(Path::new("a.jpg"), None, g).is_none());
        let mut got = Vec::new();
        assert!(wait_until(|| {
            got.extend(cache.poll());
            !got.is_empty()
        }));
        assert!(got[0].result.is_ok());
        assert!(cache.request(Path::new("a.jpg"), None, g).is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        assert!(cache.request(Path::new("bad.jpg"), None, g).is_none());
        assert!(wait_until(|| {
            got.extend(cache.poll());
            got.len() == 2
        }));
        assert_eq!(got[1].result.as_ref().unwrap_err(), "decode error: boom");
    }

    #[test]
    fn stale_generations_are_cancelled_or_ignored() {
        let calls = Arc::new(AtomicUsize::new(0));
        let cache = PhotoCache::with_decoder(
            CacheConfig {
                max_bytes: 1 << 20,
                threads: 1,
            },
            fake(60, calls.clone()),
        );
        let g1 = cache.advance_generation();
        // One worker: first job starts decoding, the other two wait in the queue.
        cache.request(Path::new("1.jpg"), None, g1);
        assert!(wait_until(|| calls.load(Ordering::SeqCst) == 1));
        cache.request(Path::new("2.jpg"), None, g1);
        cache.request(Path::new("3.jpg"), None, g1);
        let g2 = cache.advance_generation();
        assert!(g2 > g1);
        cache.request(Path::new("4.jpg"), None, g2);

        assert!(wait_until(|| cache.stats().in_flight == 0));
        // 1.jpg was already running: decoded but never delivered. 2 and 3 never ran.
        assert_eq!(calls.load(Ordering::SeqCst), 2, "1.jpg and 4.jpg only");
        let done = cache.poll();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].key.path, Path::new("4.jpg"));
        assert_eq!(done[0].generation, g2);
        // The stale-but-finished decode is still cached for a later hit.
        assert!(cache.get(Path::new("1.jpg"), None).is_some());
        assert!(cache.get(Path::new("2.jpg"), None).is_none());
    }

    #[test]
    fn foreground_jumps_ahead_of_prefetch_and_neighbours_skip_video() {
        let calls = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let o = order.clone();
        let c2 = calls.clone();
        let decoder: Arc<DecodeFn> = Arc::new(move |p: &Path, _| {
            c2.fetch_add(1, Ordering::SeqCst);
            o.lock()
                .unwrap()
                .push(p.file_name().unwrap().to_string_lossy().into_owned());
            std::thread::sleep(Duration::from_millis(40));
            Ok(Image::new(1, 1, vec![0; 4]).unwrap())
        });
        let cache = PhotoCache::with_decoder(
            CacheConfig {
                max_bytes: 1 << 20,
                threads: 1,
            },
            decoder,
        );
        let g = cache.advance_generation();
        let list: Vec<PathBuf> = ["p0.jpg", "p1.jpg", "p2.jpg", "clip.mp4", "p4.jpg", "p5.jpg"]
            .map(PathBuf::from)
            .to_vec();
        cache.prefetch_neighbours(&list, 2, 2, None, g); // p3(video) skipped; p1, p0, p4 (p3 skipped)
        assert!(wait_until(|| calls.load(Ordering::SeqCst) >= 1));
        cache.request(Path::new("urgent.jpg"), None, g);
        assert!(wait_until(|| cache.stats().in_flight == 0));
        let order = order.lock().unwrap().clone();
        // First prefetch was already running; the foreground request goes next.
        assert_eq!(order[1], "urgent.jpg", "{order:?}");
        assert!(!order.contains(&"clip.mp4".to_string()));
        // p1 (d=1 back), p4 (d=2 fwd), p0 (d=2 back) + the urgent one; the video is skipped.
        assert_eq!(order.len(), 4, "{order:?}");
    }

    #[test]
    fn cache_respects_byte_budget_under_load() {
        let calls = Arc::new(AtomicUsize::new(0));
        // Each decoded image is 16 bytes; budget holds 3.
        let cache = PhotoCache::with_decoder(
            CacheConfig {
                max_bytes: 48,
                threads: 2,
            },
            fake(0, calls),
        );
        let g = cache.advance_generation();
        for i in 0..10 {
            cache.prefetch(Path::new(&format!("{i}.jpg")), None, g);
        }
        assert!(wait_until(|| cache.stats().in_flight == 0));
        let s = cache.stats();
        assert_eq!(s.entries, 3);
        assert_eq!(s.bytes, 48);
    }
}
