//! Poster-frame cache for recent media and playlist thumbnails.
//!
//! Contract with the thumbnail generator: the poster for a media file lives at
//! `<cache dir>/posters/<blake3 hex of the path's bytes>/poster.png`. This module only *reads* them;
//! when a file is missing the UI keeps rendering its placeholder.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use iced::widget::image::Handle;

/// Per-user cache directory (`%LOCALAPPDATA%\Kinora\cache`, `~/Library/Caches/Kinora`, `$XDG_CACHE_HOME/kinora`).
pub fn cache_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Kinora").join("cache"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join("Library/Caches/Kinora"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .map(|p| p.join("kinora"))
    }
}

/// Location of the poster image for `media` under `cache`.
pub fn poster_path(cache: &Path, media: &Path) -> PathBuf {
    let key = blake3::hash(media.as_os_str().as_encoded_bytes()).to_hex();
    cache.join("posters").join(key.as_str()).join("poster.png")
}

/// Decoded-on-demand poster handles, keyed by media path.
#[derive(Debug, Default)]
pub struct PosterCache {
    posters: VecDeque<(PathBuf, Handle)>,
}

impl PosterCache {
    pub fn get(&self, media: &Path) -> Option<&Handle> {
        self.posters
            .iter()
            .find(|(path, _)| path == media)
            .map(|(_, handle)| handle)
    }

    pub fn insert_all(&mut self, found: Vec<(PathBuf, Handle)>) {
        for (path, handle) in found {
            self.posters.retain(|(cached, _)| cached != &path);
            self.posters.push_front((path, handle));
        }
        self.posters.truncate(32);
    }

    /// Looks up which of `media` already have a poster on disk (blocking IO; run off the UI thread).
    pub fn scan(media: Vec<PathBuf>) -> Vec<(PathBuf, Handle)> {
        let Some(cache) = cache_dir() else {
            return Vec::new();
        };
        media
            .into_iter()
            .filter_map(|path| {
                let poster = poster_path(&cache, &path);
                poster.is_file().then(|| (path, Handle::from_path(poster)))
            })
            .collect()
    }
}
