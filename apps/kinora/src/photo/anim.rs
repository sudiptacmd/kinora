//! Animated photos (GIF / APNG / animated WebP): a worker thread decodes frames in order into a
//! shared, memory-capped list; the UI steps through them with a timer that only exists while a
//! multi-frame animation is on screen.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kinora_image::{Animation, Image};

/// Decoded animation frames kept at most this large (the animation then loops what it has).
const FRAME_BUDGET: usize = 192 << 20;

#[derive(Default)]
struct Shared {
    frames: Mutex<Vec<(Arc<Image>, Duration)>>,
    stop: AtomicBool,
}

pub struct Anim {
    shared: Arc<Shared>,
    pub index: usize,
}

impl std::fmt::Debug for Anim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Anim")
            .field("frames", &self.len())
            .field("index", &self.index)
            .finish()
    }
}

impl Anim {
    /// Start decoding `path` (each frame fitted into `max_size`). `wake` is poked per frame.
    pub fn start(path: &Path, max_size: (u32, u32), wake: async_channel::Sender<()>) -> Self {
        let shared = Arc::new(Shared::default());
        let worker = Arc::clone(&shared);
        let path = path.to_owned();
        let spawned = std::thread::Builder::new()
            .name("kinora-anim".into())
            .spawn(move || {
                let Ok(animation) = Animation::open(&path, Some(max_size)) else {
                    return;
                };
                let mut bytes = 0usize;
                for frame in animation {
                    let Ok(frame) = frame else { break };
                    if worker.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    bytes += frame.image.byte_len();
                    if bytes > FRAME_BUDGET {
                        break;
                    }
                    if let Ok(mut frames) = worker.frames.lock() {
                        frames.push((Arc::new(frame.image), frame.delay));
                    }
                    let _ = wake.try_send(());
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not start animation thread");
        }
        Self { shared, index: 0 }
    }

    pub fn len(&self) -> usize {
        self.shared.frames.lock().map_or(0, |f| f.len())
    }

    pub fn frame(&self, i: usize) -> Option<(Arc<Image>, Duration)> {
        self.shared.frames.lock().ok()?.get(i).cloned()
    }

    /// Advance (wrapping over the frames decoded so far); returns the new frame.
    pub fn step(&mut self) -> Option<(Arc<Image>, Duration)> {
        let n = self.len();
        if n == 0 {
            return None;
        }
        self.index = (self.index + 1) % n;
        self.frame(self.index)
    }

    pub fn delay(&self) -> Duration {
        self.frame(self.index)
            .map_or(Duration::from_millis(100), |f| f.1)
    }
}

impl Drop for Anim {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}
