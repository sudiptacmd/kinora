//! Per-file resume positions.
//!
//! Stored as `resume.toml` in the config dir: most-recently-played first, capped at [`MAX_ENTRIES`]
//! (LRU), keyed by blake3 of `path + file size` so renaming or editing a file invalidates its entry.
//! Writes are atomic (temp file + rename) and ordered by a version counter so a slow, older snapshot
//! can never overwrite a newer one.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use kinora_core::Micros;
use serde::{Deserialize, Serialize};

pub const MAX_ENTRIES: usize = 500;
/// Only files at least this long get a resume position.
pub const MIN_DURATION: Micros = 180_000_000;
/// Positions before this are not worth resuming.
pub const MIN_POSITION: Micros = 10_000_000;
/// Positions in the last 5 % count as finished.
pub const END_FRACTION: f64 = 0.95;

/// The position worth saving for a file at `position` of `duration`, or `None` when the entry should
/// be dropped (short file, just started, or practically finished).
pub fn storable(position: Micros, duration: Micros) -> Option<Micros> {
    if duration < MIN_DURATION
        || position < MIN_POSITION
        || position as f64 > duration as f64 * END_FRACTION
    {
        None
    } else {
        Some(position)
    }
}

/// Cache key: blake3 of the path bytes and the file size.
pub fn key_for(path: &Path, size: u64) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(path.as_os_str().as_encoded_bytes());
    hasher.update(&[0]);
    hasher.update(&size.to_le_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Key for a local file (stats it: blocking IO).
pub fn compute_key(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    meta.is_file().then(|| key_for(path, meta.len()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub key: String,
    pub pos: Micros,
    pub dur: Micros,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FileFormat {
    #[serde(default)]
    entry: Vec<Entry>,
}

/// In-memory resume table, most recent first.
#[derive(Debug, Default, Clone)]
pub struct ResumeStore {
    entries: Vec<Entry>,
}

impl ResumeStore {
    pub fn get(&self, key: &str) -> Option<Micros> {
        self.entries.iter().find(|e| e.key == key).map(|e| e.pos)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Records `pos` for `key` (moving it to the front). Returns whether anything meaningful changed.
    pub fn set(&mut self, key: &str, pos: Micros, dur: Micros) -> bool {
        let changed = self
            .entries
            .iter()
            .find(|e| e.key == key)
            .is_none_or(|e| (e.pos - pos).abs() >= 1_000_000);
        if !changed {
            return false;
        }
        self.entries.retain(|e| e.key != key);
        self.entries.insert(
            0,
            Entry {
                key: key.to_owned(),
                pos,
                dur,
            },
        );
        self.entries.truncate(MAX_ENTRIES);
        true
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.key != key);
        self.entries.len() != before
    }

    /// Applies the save rules for `position`/`duration`; returns whether the table changed.
    pub fn update(&mut self, key: &str, position: Micros, duration: Micros) -> bool {
        match storable(position, duration) {
            Some(pos) => self.set(key, pos, duration),
            None => self.remove(key),
        }
    }

    pub fn from_toml(text: &str) -> Self {
        let mut file: FileFormat = toml::from_str(text).unwrap_or_default();
        file.entry
            .retain(|e| !e.key.is_empty() && e.key.len() <= 64 && e.pos > 0);
        file.entry.truncate(MAX_ENTRIES);
        Self {
            entries: file.entry,
        }
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(&FileFormat {
            entry: self.entries.clone(),
        })
        .unwrap_or_default()
    }

    pub fn load(dir: &Path) -> Self {
        std::fs::read_to_string(dir.join(FILE_NAME))
            .map(|s| Self::from_toml(&s))
            .unwrap_or_default()
    }
}

const FILE_NAME: &str = "resume.toml";

static WRITER: Mutex<u64> = Mutex::new(0);

/// Atomically writes `store` to `dir`. `version` must increase with each snapshot; stale snapshots
/// are skipped. Best effort: errors are logged, never fatal.
pub fn save_atomic(dir: &Path, store: &ResumeStore, version: u64) {
    let mut last = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    if version < *last {
        return;
    }
    match write_atomic(&dir.join(FILE_NAME), store.to_toml().as_bytes()) {
        Ok(()) => *last = version,
        Err(error) => tracing::warn!(%error, "could not save resume positions"),
    }
}

/// Writes `bytes` to a temp file next to `path`, then renames it over `path`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut tmp = PathBuf::from(path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    tmp.set_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Micros = 60_000_000;

    #[test]
    fn thresholds() {
        let hour = 60 * MIN;
        assert_eq!(storable(20 * MIN, hour), Some(20 * MIN));
        assert_eq!(storable(9_000_000, hour), None, "too early");
        assert_eq!(storable(58 * MIN, hour), None, "last 5 %");
        assert_eq!(storable(10_000_000, hour), Some(10_000_000));
        assert_eq!(storable(MIN, 2 * MIN), None, "short file");
        assert_eq!(storable(MIN, 3 * MIN), Some(MIN), "exactly 3 min qualifies");
    }

    #[test]
    fn keys_depend_on_path_and_size() {
        let a = key_for(Path::new("/a/b.mkv"), 10);
        assert_eq!(a, key_for(Path::new("/a/b.mkv"), 10));
        assert_ne!(a, key_for(Path::new("/a/b.mkv"), 11));
        assert_ne!(a, key_for(Path::new("/a/c.mkv"), 10));
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn lru_cap_and_order() {
        let mut store = ResumeStore::default();
        for i in 0..MAX_ENTRIES + 20 {
            assert!(store.set(&format!("k{i}"), 20 * MIN + i as i64 * 2_000_000, 60 * MIN));
        }
        assert_eq!(store.len(), MAX_ENTRIES);
        assert!(store.get("k0").is_none(), "oldest evicted");
        assert!(store.get(&format!("k{}", MAX_ENTRIES + 19)).is_some());
        // touching an old entry keeps it
        let oldest = format!("k{}", 20);
        assert!(store.set(&oldest, 50 * MIN, 60 * MIN));
        for i in 0..MAX_ENTRIES - 1 {
            store.set(&format!("n{i}"), 20 * MIN, 60 * MIN);
        }
        assert!(store.get(&oldest).is_some());
        assert_eq!(store.entries[0].key, format!("n{}", MAX_ENTRIES - 2));
    }

    #[test]
    fn update_applies_rules_and_dedups_small_changes() {
        let mut store = ResumeStore::default();
        assert!(store.update("a", 30 * MIN, 60 * MIN));
        assert!(
            !store.update("a", 30 * MIN + 500_000, 60 * MIN),
            "sub-second change is not a write"
        );
        assert!(store.update("a", 40 * MIN, 60 * MIN));
        assert_eq!(store.get("a"), Some(40 * MIN));
        assert!(
            store.update("a", 59 * MIN, 60 * MIN),
            "finished -> entry removed"
        );
        assert_eq!(store.get("a"), None);
        assert!(!store.update("a", 1_000_000, 60 * MIN));
    }

    #[test]
    fn toml_round_trip_and_garbage() {
        let mut store = ResumeStore::default();
        store.set("abc", 20 * MIN, 60 * MIN);
        store.set("def", 30 * MIN, 90 * MIN);
        let again = ResumeStore::from_toml(&store.to_toml());
        assert_eq!(again.entries, store.entries);
        assert_eq!(ResumeStore::from_toml("not toml {{{").len(), 0);
        assert_eq!(
            ResumeStore::from_toml("[[entry]]\nkey = \"\"\npos = 5\ndur = 5\n").len(),
            0
        );
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("kinora-resume-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = ResumeStore::default();
        store.set("one", 20 * MIN, 60 * MIN);
        save_atomic(&dir, &store, 1_000_000);
        store.set("two", 25 * MIN, 60 * MIN);
        save_atomic(&dir, &store, 1_000_001);
        // an older snapshot arriving late must not win
        save_atomic(&dir, &ResumeStore::default(), 1_000_000 - 1);
        let loaded = ResumeStore::load(&dir);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("two"), Some(25 * MIN));
        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, [std::ffi::OsString::from("resume.toml")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
