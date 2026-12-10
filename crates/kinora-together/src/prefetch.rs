//! Guest background prefetch: the user's lead limit, the disk-backed block store that keeps
//! fetched movie data out of RAM, and the buffered-ranges bookkeeping the seek bar reads.
//!
//! Nothing here knows about the connection or its path (direct or relayed). A guest that
//! reconnects can pick up the previous session's store (see [`reclaim`]) and carry on.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use bytes::Bytes;
use kinora_core::Micros;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::cache::BLOCK_SIZE;
use crate::protocol::Message;
use crate::rt::movie::LiveProgress;

/// Shortest lead a limit can ask for.
pub const MIN_LEAD_MINUTES: u32 = 1;
/// Longest lead a limit can ask for; anything above is effectively unlimited.
pub const MAX_LEAD_MINUTES: u32 = 7 * 24 * 60;
/// Fetching stops when it would leave less than this much free space.
pub const MIN_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The cache never grows beyond this, however much space is free.
pub const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// The cap used when the free space cannot be queried.
const UNKNOWN_FREE_CAP: u64 = 8 * 1024 * 1024 * 1024;
/// Free space is cheap to read on unix (`statvfs`); on Windows it starts PowerShell, so it is read
/// rarely and on a background thread.
#[cfg(not(windows))]
const FREE_CHECK_EVERY: Duration = Duration::from_secs(5);
#[cfg(windows)]
const FREE_CHECK_EVERY: Duration = Duration::from_secs(60);
const RETAIN_FOR: Duration = Duration::from_secs(10 * 60);
const STALE_AFTER: Duration = Duration::from_secs(7 * 24 * 3600);
const UNLIMITED: u32 = u32::MAX;

/// How far ahead of the playhead a guest fetches in the background. Persist it in the app's
/// config; [`PrefetchConfig::default`] is unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PrefetchConfig {
    /// Minutes of movie to keep fetched ahead of the playhead; `None` fetches everything.
    pub minutes_ahead: Option<u32>,
}

impl PrefetchConfig {
    /// Fetch the whole movie from the playhead onward.
    pub const fn unlimited() -> Self {
        Self {
            minutes_ahead: None,
        }
    }

    /// Fetch at most this many minutes ahead (clamped to a sensible range).
    #[must_use]
    pub fn minutes(minutes: u32) -> Self {
        Self {
            minutes_ahead: Some(minutes),
        }
        .clamped()
    }

    /// Values forced into working ranges: zero and tiny limits become one minute.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            minutes_ahead: self
                .minutes_ahead
                .map(|minutes| minutes.clamp(MIN_LEAD_MINUTES, MAX_LEAD_MINUTES)),
        }
    }

    /// The lead in seconds, or `None` for unlimited.
    pub fn lead_secs(self) -> Option<u32> {
        self.clamped().minutes_ahead.map(|minutes| minutes * 60)
    }

    /// The lead on the movie timeline, or `None` for unlimited.
    pub fn lead_us(self) -> Option<Micros> {
        self.lead_secs().map(|secs| Micros::from(secs) * 1_000_000)
    }
}

/// Sorted, merged `(start_us, end_us)` ranges of the movie that are available locally.
pub fn merge_ranges(mut ranges: Vec<(Micros, Micros)>) -> Vec<(Micros, Micros)> {
    ranges.retain(|(start, end)| end > start);
    ranges.sort_unstable();
    let mut merged: Vec<(Micros, Micros)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

#[derive(Debug, Default)]
struct Bitset(Vec<u64>);

impl Bitset {
    fn new(bits: u64) -> Self {
        Self(vec![0; bits.div_ceil(64) as usize])
    }

    fn get(&self, bit: u64) -> bool {
        self.0
            .get((bit / 64) as usize)
            .is_some_and(|word| word >> (bit % 64) & 1 == 1)
    }

    fn set(&mut self, bit: u64) {
        if let Some(word) = self.0.get_mut((bit / 64) as usize) {
            *word |= 1 << (bit % 64);
        }
    }

    /// First clear bit in `from..=to`.
    fn next_clear(&self, from: u64, to: u64) -> Option<u64> {
        let mut bit = from;
        while bit <= to {
            let word = *self.0.get((bit / 64) as usize)?;
            let shifted = !word >> (bit % 64);
            if shifted != 0 {
                let found = bit + u64::from(shifted.trailing_zeros());
                return (found <= to).then_some(found);
            }
            bit = (bit / 64 + 1) * 64;
        }
        None
    }

    /// Runs of set bits as half-open `[start, end)` pairs.
    fn runs(&self) -> Vec<(u64, u64)> {
        let total = self.0.len() as u64 * 64;
        let mut runs = Vec::new();
        let mut bit = 0;
        while bit < total {
            let word = self.0[(bit / 64) as usize];
            if word >> (bit % 64) & 1 == 0 {
                // Skip the clear stretch inside this word, or the whole empty word.
                let shifted = word >> (bit % 64);
                bit += if shifted == 0 {
                    64 - bit % 64
                } else {
                    u64::from(shifted.trailing_zeros())
                };
                continue;
            }
            let start = bit;
            while bit < total && self.get(bit) {
                bit += 1;
            }
            runs.push((start, bit));
        }
        runs
    }
}

/// Free bytes on the volume holding `dir`, if the platform can tell.
fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let stat = rustix::fs::statvfs(dir).ok()?;
        Some(stat.f_bavail.saturating_mul(stat.f_frsize))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let path = dir.to_string_lossy().replace('\'', "''");
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("(Get-Item -LiteralPath '{path}').PSDrive.Free"),
            ])
            .creation_flags(0x0800_0000)
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        None
    }
}

/// When free space was last read, and the result (`None`: the platform could not tell).
type FreeReading = Option<(Instant, Option<u64>)>;

/// Decides whether the cache may keep growing. Free space is re-read every few seconds.
#[derive(Debug)]
pub(crate) struct DiskGuard {
    dir: PathBuf,
    min_free: u64,
    max_bytes: u64,
    used: AtomicU64,
    free: Arc<Mutex<FreeReading>>,
    /// A background free-space read is running (Windows only).
    #[cfg_attr(not(windows), allow(dead_code))]
    refreshing: Arc<AtomicBool>,
}

impl DiskGuard {
    fn new(dir: PathBuf, min_free: u64, max_bytes: u64) -> Self {
        Self {
            dir,
            min_free,
            max_bytes,
            used: AtomicU64::new(0),
            free: Arc::new(Mutex::new(None)),
            refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether `extra` more bytes may be written.
    pub(crate) fn allows(&self, extra: u64) -> bool {
        let used = self.used.load(Ordering::Relaxed);
        if used.saturating_add(extra) > self.max_bytes {
            return false;
        }
        let mut cached = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let stale = cached.is_none_or(|(at, _)| at.elapsed() >= FREE_CHECK_EVERY);
        if stale {
            self.refresh_free(&mut cached);
        }
        match cached.and_then(|(_, free)| free) {
            Some(free) => free.saturating_sub(extra) >= self.min_free,
            None => used.saturating_add(extra) <= UNKNOWN_FREE_CAP,
        }
    }

    #[cfg(not(windows))]
    fn refresh_free(&self, cached: &mut FreeReading) {
        *cached = Some((Instant::now(), free_space(&self.dir)));
    }

    /// Never blocks the writer: the last reading (or none) is used until the thread reports.
    #[cfg(windows)]
    fn refresh_free(&self, _cached: &mut FreeReading) {
        if self.refreshing.swap(true, Ordering::AcqRel) {
            return;
        }
        let (dir, free, refreshing) = (
            self.dir.clone(),
            Arc::clone(&self.free),
            Arc::clone(&self.refreshing),
        );
        let spawned = std::thread::Builder::new()
            .name("kinora-free-space".into())
            .spawn(move || {
                let value = free_space(&dir);
                *free.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((Instant::now(), value));
                refreshing.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.refreshing.store(false, Ordering::Release);
        }
    }

    fn add(&self, bytes: u64) {
        self.used.fetch_add(bytes, Ordering::Relaxed);
    }

    fn sub(&self, bytes: u64) {
        self.used.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Bytes this guest's cache files hold.
    pub(crate) fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }
}

static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Choose where the prefetch cache lives (the Android app passes its cache directory). Without
/// a call, the platform cache directory is used, then the temp directory.
pub fn set_cache_dir(path: PathBuf) {
    *CACHE_DIR.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
}

fn cache_root() -> PathBuf {
    if let Some(dir) = CACHE_DIR
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    {
        return dir;
    }
    if let Some(dir) = std::env::var_os("KINORA_TOGETHER_CACHE_DIR") {
        return PathBuf::from(dir);
    }
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = if cfg!(target_os = "android") {
        None
    } else if cfg!(windows) {
        env("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("Kinora"))
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|dir| PathBuf::from(dir).join("Library/Caches/Kinora"))
    } else {
        env("XDG_CACHE_HOME")
            .map(|dir| PathBuf::from(dir).join("kinora"))
            .or_else(|| env("HOME").map(|dir| PathBuf::from(dir).join(".cache/kinora")))
    };
    base.map_or_else(
        || std::env::temp_dir().join("kinora-together-cache"),
        |base| base.join("together-cache"),
    )
}

/// Remove cache directories left by sessions that no longer exist (a crash or a kill).
fn cleanup_stale(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let me = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        let age = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .unwrap_or_default();
        let alive = if pid == me {
            true
        } else if Path::new("/proc/self").exists() {
            Path::new("/proc").join(pid.to_string()).exists()
        } else {
            age < Duration::from_secs(2 * 3600)
        };
        if pid != me && (!alive || age > STALE_AFTER) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn unique_dir(root: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = crate::local_time_us() as u64 ^ NEXT.fetch_add(1, Ordering::Relaxed) << 48;
    root.join(format!("{}-{nonce:x}", std::process::id()))
}

#[cfg(unix)]
fn write_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, data, offset)
}

#[cfg(unix)]
fn read_at(file: &File, data: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, data, offset)
}

#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = file.seek_write(data, offset)?;
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn read_at(file: &File, mut data: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = file.seek_read(data, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        data = &mut data[n..];
        offset += n as u64;
    }
    Ok(())
}

#[derive(Debug)]
struct StoreIndex {
    present: Bitset,
    offsets: HashMap<u64, u64>,
    end: u64,
}

/// Every block of the original file this guest has fetched, appended to one file on disk and
/// found again through an in-memory index (a few bytes per 256 KiB block). Nothing is ever
/// evicted. The directory is removed when the store is dropped.
#[derive(Debug)]
pub(crate) struct BlockStore {
    dir: PathBuf,
    file: File,
    size: u64,
    blocks: u64,
    index: Mutex<StoreIndex>,
    failed: AtomicBool,
    guard: Arc<DiskGuard>,
}

impl BlockStore {
    /// A fresh store for a file of `size` bytes under the platform cache directory.
    pub(crate) fn create(size: u64) -> io::Result<Self> {
        Self::create_in(&cache_root(), size, MIN_FREE_BYTES, MAX_CACHE_BYTES)
    }

    pub(crate) fn create_in(
        root: &Path,
        size: u64,
        min_free: u64,
        max_bytes: u64,
    ) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        cleanup_stale(root);
        let dir = unique_dir(root);
        fs::create_dir_all(&dir)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("movie.blocks"))
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&dir);
            })?;
        let blocks = size.div_ceil(BLOCK_SIZE as u64);
        Ok(Self {
            guard: Arc::new(DiskGuard::new(dir.clone(), min_free, max_bytes)),
            dir,
            file,
            size,
            blocks,
            index: Mutex::new(StoreIndex {
                present: Bitset::new(blocks),
                offsets: HashMap::new(),
                end: 0,
            }),
            failed: AtomicBool::new(false),
        })
    }

    pub(crate) fn guard(&self) -> &Arc<DiskGuard> {
        &self.guard
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    fn index(&self) -> std::sync::MutexGuard<'_, StoreIndex> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn block_len(&self, index: u64) -> usize {
        (self.size - index * BLOCK_SIZE as u64).min(BLOCK_SIZE as u64) as usize
    }

    /// Whether writes still work (a full disk or I/O error turns the store read-only).
    pub(crate) fn is_writable(&self) -> bool {
        !self.failed.load(Ordering::Relaxed)
    }

    pub(crate) fn contains(&self, index: u64) -> bool {
        self.index().present.get(index)
    }

    /// First block in `from..=to` that is not stored.
    pub(crate) fn next_missing(&self, from: u64, to: u64) -> Option<u64> {
        self.index()
            .present
            .next_clear(from, to.min(self.blocks.saturating_sub(1)))
    }

    /// Bytes stored.
    pub(crate) fn bytes(&self) -> u64 {
        self.guard.used()
    }

    /// Store a fetched block. Blocks already stored are kept as they are.
    pub(crate) fn write(&self, index: u64, block: &[u8]) -> io::Result<()> {
        if index >= self.blocks || block.len() != self.block_len(index) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "block size"));
        }
        if !self.is_writable() {
            return Err(io::Error::other("block store is read-only"));
        }
        let offset = {
            let mut state = self.index();
            if state.present.get(index) {
                return Ok(());
            }
            let offset = state.end;
            state.end += block.len() as u64;
            offset
        };
        if let Err(error) = write_at(&self.file, block, offset) {
            self.failed.store(true, Ordering::Relaxed);
            return Err(error);
        }
        let mut state = self.index();
        state.offsets.insert(index, offset);
        state.present.set(index);
        self.guard.add(block.len() as u64);
        Ok(())
    }

    pub(crate) fn read(&self, index: u64) -> io::Result<Bytes> {
        let offset = *self
            .index()
            .offsets
            .get(&index)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut data = vec![0; self.block_len(index)];
        read_at(&self.file, &mut data, offset)?;
        Ok(Bytes::from(data))
    }

    /// Stored byte ranges of the original file, merged and sorted.
    pub(crate) fn byte_runs(&self) -> Vec<(u64, u64)> {
        let runs = self.index().present.runs();
        runs.into_iter()
            .map(|(a, b)| {
                (
                    a * BLOCK_SIZE as u64,
                    (b * BLOCK_SIZE as u64).min(self.size),
                )
            })
            .collect()
    }
}

impl Drop for BlockStore {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// An append-only file of tier fragments received ahead of the decoder, in sequence order.
/// Removed when dropped.
#[derive(Debug)]
pub(crate) struct Spool {
    path: PathBuf,
    file: File,
    entries: HashMap<u64, (u64, u32)>,
    end: u64,
    guard: Arc<DiskGuard>,
}

impl Spool {
    pub(crate) fn new(dir: &Path, guard: Arc<DiskGuard>) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = dir.join(format!(
            "tier-{}.spool",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            entries: HashMap::new(),
            end: 0,
            guard,
        })
    }

    pub(crate) fn push(&mut self, seq: u64, fragment: &Bytes) -> io::Result<()> {
        write_at(&self.file, fragment, self.end)?;
        self.entries.insert(seq, (self.end, fragment.len() as u32));
        self.end += fragment.len() as u64;
        self.guard.add(fragment.len() as u64);
        Ok(())
    }

    pub(crate) fn contains(&self, seq: u64) -> bool {
        self.entries.contains_key(&seq)
    }

    /// Read a fragment back and forget it (the decoder consumes each exactly once).
    pub(crate) fn take(&mut self, seq: u64) -> io::Result<Bytes> {
        let (offset, len) = self
            .entries
            .remove(&seq)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut data = vec![0; len as usize];
        read_at(&self.file, &mut data, offset)?;
        Ok(Bytes::from(data))
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        self.guard.sub(self.end);
        let _ = fs::remove_file(&self.path);
    }
}

/// State shared by a guest's range reader, tier readers and session handle: the live limit, what
/// the host agreed to, the disk store and the bookkeeping behind
/// [`GuestSession::buffered_ranges`](crate::GuestSession::buffered_ranges).
#[derive(Debug)]
pub(crate) struct Prefetch {
    lead_secs: AtomicU32,
    host_supported: AtomicBool,
    limited_by_disk: AtomicBool,
    outgoing: mpsc::Sender<Message>,
    store: Option<Arc<BlockStore>>,
    size: u64,
    movie_bps: u64,
    tier: Mutex<Option<LiveProgress>>,
    changed: watch::Sender<u64>,
}

impl Prefetch {
    pub(crate) fn new(
        config: PrefetchConfig,
        outgoing: mpsc::Sender<Message>,
        store: Option<Arc<BlockStore>>,
        size: u64,
        movie_bps: u64,
    ) -> Arc<Self> {
        Arc::new(Self {
            lead_secs: AtomicU32::new(config.lead_secs().unwrap_or(UNLIMITED)),
            host_supported: AtomicBool::new(false),
            limited_by_disk: AtomicBool::new(false),
            outgoing,
            store,
            size,
            movie_bps,
            tier: Mutex::new(None),
            changed: watch::channel(0).0,
        })
    }

    pub(crate) fn store(&self) -> Option<&Arc<BlockStore>> {
        self.store.as_ref()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn wake(&self) {
        self.changed.send_modify(|generation| *generation += 1);
    }

    pub(crate) fn config(&self) -> PrefetchConfig {
        match self.lead_secs.load(Ordering::Relaxed) {
            UNLIMITED => PrefetchConfig::unlimited(),
            secs => PrefetchConfig::minutes(secs / 60),
        }
    }

    /// The lead in seconds; `None` is unlimited.
    pub(crate) fn lead_secs(&self) -> Option<u32> {
        match self.lead_secs.load(Ordering::Relaxed) {
            UNLIMITED => None,
            secs => Some(secs),
        }
    }

    /// Change the limit while playing. Tells the host when it understands the message.
    pub(crate) fn set_config(&self, config: PrefetchConfig) {
        self.lead_secs
            .store(config.lead_secs().unwrap_or(UNLIMITED), Ordering::Relaxed);
        self.send_lead();
        self.wake();
    }

    fn send_lead(&self) {
        if self.host_supported() {
            let _ = self
                .outgoing
                .try_send(Message::PrefetchLead(self.lead_secs()));
        }
    }

    pub(crate) fn host_supported(&self) -> bool {
        self.host_supported.load(Ordering::Relaxed)
    }

    /// The host announced what it supports. Only a host that honours prefetch gets the lead.
    pub(crate) fn receive_host_caps(&self, caps: u64) {
        let supported = caps & crate::protocol::PREFETCH_FEATURE != 0;
        if self.host_supported.swap(supported, Ordering::Relaxed) != supported {
            self.send_lead();
            self.wake();
        }
    }

    pub(crate) fn disk_limited(&self) -> bool {
        self.limited_by_disk.load(Ordering::Relaxed)
    }

    /// Record a change of the disk guard's verdict (logged once per change).
    pub(crate) fn note_disk(&self, allowed: bool) {
        if self.limited_by_disk.swap(!allowed, Ordering::Relaxed) == allowed {
            if allowed {
                tracing::info!(target: "kinora::prefetch", "disk space is available again; prefetch resumes");
            } else {
                tracing::warn!(target: "kinora::prefetch", "low disk space or cache cap reached; prefetch falls back to a bounded window");
            }
            self.wake();
        }
    }

    /// Whether the range reader may fetch beyond its normal window.
    pub(crate) fn deep_ranges(&self) -> bool {
        self.host_supported()
            && self.movie_bps > 0
            && self.store.as_ref().is_some_and(|store| store.is_writable())
            && !self.disk_limited()
    }

    /// Last block to fetch ahead of `from_block`, given the lead.
    pub(crate) fn last_block(&self, from_block: u64) -> u64 {
        let last = self.size.saturating_sub(1) / BLOCK_SIZE as u64;
        match self.lead_secs() {
            None => last,
            Some(secs) => {
                let bytes = u128::from(self.movie_bps) * u128::from(secs) / 8;
                let blocks = (bytes / BLOCK_SIZE as u128).min(u128::from(u64::MAX / 2)) as u64;
                from_block.saturating_add(blocks).min(last)
            }
        }
    }

    pub(crate) fn set_tier(&self, progress: LiveProgress) {
        *self.tier.lock().unwrap_or_else(PoisonError::into_inner) = Some(progress);
    }

    /// Whether tier readers may request fragments beyond their small window, and how many
    /// fragments ahead of the playhead (`Some(None)` = no bound). `bytes` is a fragment's size,
    /// checked against the disk guard.
    pub(crate) fn deep_tier(&self, fragment_us: Micros, bytes: u64) -> Option<Option<u64>> {
        let store = self.store.as_ref().filter(|store| store.is_writable())?;
        if !self.host_supported() {
            return None;
        }
        let allowed = store.guard().allows(bytes);
        self.note_disk(allowed);
        allowed.then(|| {
            self.lead_secs()
                .map(|secs| (u64::from(secs) * 1_000_000).div_ceil(fragment_us.max(1) as u64))
        })
    }

    pub(crate) fn spool(&self) -> io::Result<Spool> {
        let store = self
            .store
            .as_ref()
            .ok_or_else(|| io::Error::other("no disk cache"))?;
        Spool::new(store.dir(), Arc::clone(store.guard()))
    }

    /// Movie time that is already local: the original file's stored blocks (by average bitrate)
    /// and the live tier's received fragments.
    pub(crate) fn buffered_ranges(&self) -> Vec<(Micros, Micros)> {
        let mut ranges = Vec::new();
        if let (Some(store), true) = (&self.store, self.movie_bps > 0) {
            let to_us =
                |byte: u64| (u128::from(byte) * 8_000_000 / u128::from(self.movie_bps)) as Micros;
            ranges.extend(
                store
                    .byte_runs()
                    .into_iter()
                    .map(|(start, end)| (to_us(start), to_us(end))),
            );
        }
        if let Some(progress) = &*self.tier.lock().unwrap_or_else(PoisonError::into_inner) {
            ranges.push((progress.start_us(), progress.received_until_us()));
        }
        merge_ranges(ranges)
    }
}

struct Retained {
    fingerprint: [u8; 32],
    size: u64,
    store: Arc<BlockStore>,
    since: Instant,
}

static RETAINED: Mutex<Vec<Retained>> = Mutex::new(Vec::new());

fn prune(list: &mut Vec<Retained>) {
    list.retain(|item| item.since.elapsed() < RETAIN_FOR);
}

/// Keep a session's store for a few minutes so a reconnect to the same movie finds it.
pub(crate) fn retain(fingerprint: [u8; 32], store: Arc<BlockStore>) {
    let mut list = RETAINED.lock().unwrap_or_else(PoisonError::into_inner);
    prune(&mut list);
    list.retain(|item| item.fingerprint != fingerprint);
    list.push(Retained {
        fingerprint,
        size: store.size(),
        store,
        since: Instant::now(),
    });
}

/// The store a previous session of this movie left behind, if it is still fresh.
pub(crate) fn reclaim(fingerprint: [u8; 32], size: u64) -> Option<Arc<BlockStore>> {
    let mut list = RETAINED.lock().unwrap_or_else(PoisonError::into_inner);
    prune(&mut list);
    let at = list
        .iter()
        .position(|item| item.fingerprint == fingerprint && item.size == size)?;
    Some(list.swap_remove(at).store)
}

/// Delete every retained cache now (the user left for good or switched movies).
pub fn purge_retained() {
    RETAINED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kinora-prefetch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn block(fill: u8, len: usize) -> Vec<u8> {
        vec![fill; len]
    }

    #[test]
    fn limit_clamps_zero_and_huge_values() {
        assert_eq!(PrefetchConfig::minutes(0).minutes_ahead, Some(1));
        assert_eq!(
            PrefetchConfig::minutes(u32::MAX).minutes_ahead,
            Some(MAX_LEAD_MINUTES)
        );
        assert_eq!(PrefetchConfig::default().lead_secs(), None);
        assert_eq!(PrefetchConfig::minutes(5).lead_secs(), Some(300));
        assert_eq!(PrefetchConfig::minutes(5).lead_us(), Some(300_000_000));
        let parsed: PrefetchConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, PrefetchConfig::unlimited());
    }

    #[test]
    fn merges_overlapping_adjacent_and_empty_ranges() {
        assert_eq!(
            merge_ranges(vec![
                (30, 40),
                (0, 10),
                (10, 20),
                (15, 18),
                (50, 50),
                (35, 45)
            ]),
            vec![(0, 20), (30, 45)]
        );
        assert!(merge_ranges(vec![]).is_empty());
    }

    #[test]
    fn bitset_finds_gaps_and_runs() {
        let mut bits = Bitset::new(200);
        for bit in (0..70).chain(130..131) {
            bits.set(bit);
        }
        assert_eq!(bits.next_clear(0, 199), Some(70));
        assert_eq!(bits.next_clear(71, 199), Some(71));
        assert_eq!(bits.next_clear(0, 60), None);
        assert_eq!(bits.runs(), vec![(0, 70), (130, 131)]);
    }

    #[test]
    fn store_persists_everything_and_never_evicts() {
        let root = temp("store");
        let size = 5 * BLOCK_SIZE as u64 + 100;
        let store = BlockStore::create_in(&root, size, 0, u64::MAX).unwrap();
        for index in [4, 0, 5, 2] {
            let len = store.block_len(index);
            store.write(index, &block(index as u8 + 1, len)).unwrap();
        }
        assert!(store.contains(5) && !store.contains(1));
        assert_eq!(store.read(5).unwrap().len(), 100);
        assert_eq!(store.read(4).unwrap()[0], 5);
        assert_eq!(store.next_missing(0, 5), Some(1));
        assert_eq!(store.next_missing(2, 2), None);
        // A seek back and forth keeps every block.
        store.write(1, &block(9, BLOCK_SIZE)).unwrap();
        store.write(3, &block(8, BLOCK_SIZE)).unwrap();
        assert_eq!(store.next_missing(0, 5), None);
        assert_eq!(store.byte_runs(), vec![(0, size)]);
        assert_eq!(store.bytes(), size);
        assert!(store.write(0, &[1, 2, 3]).is_err());
        let dir = store.dir().to_owned();
        assert!(dir.exists());
        drop(store);
        assert!(!dir.exists(), "dropping the store deletes its cache");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_directories_of_dead_processes_are_cleaned() {
        let root = temp("stale");
        fs::create_dir_all(root.join("4294967290-abc")).unwrap();
        fs::write(root.join("4294967290-abc/movie.blocks"), b"x").unwrap();
        fs::create_dir_all(root.join(format!("{}-mine", std::process::id()))).unwrap();
        let store = BlockStore::create_in(&root, 10, 0, u64::MAX).unwrap();
        assert!(!root.join("4294967290-abc").exists() || !Path::new("/proc/self").exists());
        assert!(root.join(format!("{}-mine", std::process::id())).exists());
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn disk_guard_refuses_past_the_cap_and_when_space_is_short() {
        let root = temp("guard");
        fs::create_dir_all(&root).unwrap();
        let guard = DiskGuard::new(root.clone(), 0, 1000);
        assert!(guard.allows(1000));
        guard.add(600);
        assert!(!guard.allows(500));
        let greedy = DiskGuard::new(root.clone(), u64::MAX, u64::MAX);
        if cfg!(unix) {
            assert!(
                !greedy.allows(1),
                "more free space than any disk has is required"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn spool_returns_fragments_once_and_deletes_its_file() {
        let root = temp("spool");
        fs::create_dir_all(&root).unwrap();
        let guard = Arc::new(DiskGuard::new(root.clone(), 0, u64::MAX));
        let mut spool = Spool::new(&root, guard.clone()).unwrap();
        spool.push(3, &Bytes::from_static(b"three")).unwrap();
        spool.push(4, &Bytes::from_static(b"4")).unwrap();
        assert_eq!(guard.used(), 6);
        assert_eq!(spool.take(4).unwrap(), Bytes::from_static(b"4"));
        assert!(!spool.contains(4) && spool.contains(3));
        assert_eq!(spool.take(3).unwrap(), Bytes::from_static(b"three"));
        let path = spool.path.clone();
        drop(spool);
        assert!(!path.exists());
        assert_eq!(guard.used(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn retained_store_is_reclaimed_by_the_same_movie_only() {
        let root = temp("retain");
        let store = Arc::new(BlockStore::create_in(&root, BLOCK_SIZE as u64, 0, u64::MAX).unwrap());
        store.write(0, &block(7, BLOCK_SIZE)).unwrap();
        retain([9; 32], store);
        assert!(reclaim([8; 32], BLOCK_SIZE as u64).is_none());
        assert!(reclaim([9; 32], 1).is_none());
        let back = reclaim([9; 32], BLOCK_SIZE as u64).unwrap();
        assert_eq!(back.read(0).unwrap()[0], 7);
        assert!(reclaim([9; 32], BLOCK_SIZE as u64).is_none());
        drop(back);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn long_movie_ranges_come_from_the_index_not_from_ram() {
        // A 20 GiB movie with a sparse set of stored blocks: the index is a few hundred KiB and
        // the ranges map bytes to time by the average bitrate.
        let root = temp("long");
        let size = 20 * 1024 * 1024 * 1024u64;
        let store = Arc::new(BlockStore::create_in(&root, size, 0, u64::MAX).unwrap());
        for index in 0..4 {
            store.write(index, &block(1, BLOCK_SIZE)).unwrap();
        }
        store.write(40_000, &block(1, BLOCK_SIZE)).unwrap();
        let (tx, _rx) = mpsc::channel(4);
        let duration_us = 2 * 3600 * 1_000_000i64;
        let bps = crate::rt::qos::movie_bps(size, duration_us);
        let prefetch = Prefetch::new(
            PrefetchConfig::default(),
            tx,
            Some(store.clone()),
            size,
            bps,
        );
        let ranges = prefetch.buffered_ranges();
        assert_eq!(ranges.len(), 2);
        assert!(ranges[0].0 == 0 && ranges[0].1 > 0);
        assert!(ranges[1].0 > ranges[0].1);
        assert_eq!(
            store.index().present.0.len() as u64 * 8,
            size.div_ceil(BLOCK_SIZE as u64).div_ceil(64) * 8
        );
        assert_eq!(store.bytes(), 5 * BLOCK_SIZE as u64);
        drop(prefetch);
        drop(store);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn host_caps_gate_the_lead_message() {
        let (tx, mut rx) = mpsc::channel(4);
        let prefetch = Prefetch::new(PrefetchConfig::minutes(10), tx, None, 1000, 1000);
        prefetch.set_config(PrefetchConfig::minutes(20));
        assert!(
            rx.try_recv().is_err(),
            "an unannounced host never sees the message"
        );
        assert!(!prefetch.deep_ranges());
        prefetch.receive_host_caps(0);
        assert!(rx.try_recv().is_err());
        prefetch.receive_host_caps(crate::protocol::PREFETCH_FEATURE);
        assert_eq!(rx.try_recv().unwrap(), Message::PrefetchLead(Some(1200)));
        prefetch.set_config(PrefetchConfig::unlimited());
        assert_eq!(rx.try_recv().unwrap(), Message::PrefetchLead(None));
    }
}
