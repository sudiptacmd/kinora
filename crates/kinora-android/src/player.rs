//! The player handle the Kotlin side owns: a `RealEngine`, the Surface it draws on, and a snapshot of its state.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use kinora_core::{Command, Event, MediaInfo, PlaybackState, TrackKind};
use kinora_player::engine::{Engine, FrameFeed, RealEngine};
use ndk::native_window::NativeWindow;

use crate::render::{self, Presented};

/// Command codes shared with `NativePlayer.kt`.
pub mod code {
    pub const PLAY: i32 = 0;
    pub const PAUSE: i32 = 1;
    pub const TOGGLE: i32 = 2;
    pub const SEEK: i32 = 3;
    pub const SEEK_RELATIVE: i32 = 4;
    pub const RATE_MILLI: i32 = 5;
    pub const VOLUME_MILLI: i32 = 6;
    pub const MUTE: i32 = 7;
    pub const STOP: i32 = 8;
    pub const SELECT_AUDIO: i32 = 9;
    pub const SELECT_SUBTITLE: i32 = 10;
    pub const AUDIO_DELAY_US: i32 = 11;
    pub const STEP_FORWARD: i32 = 12;
    pub const STEP_BACK: i32 = 13;
}

#[derive(Debug, Default)]
pub(crate) struct Shared {
    pub(crate) state: PlaybackState,
    info: Option<MediaInfo>,
    info_serial: i64,
    info_json: Option<String>,
    error: Option<String>,
    ended: bool,
}

#[derive(Debug)]
pub struct Player {
    pub(crate) together: Mutex<crate::together::Together>,
    pub(crate) engine: Mutex<RealEngine>,
    window: Arc<Mutex<Option<NativeWindow>>>,
    pub(crate) shared: Mutex<Shared>,
    stop: Arc<AtomicBool>,
    render: Mutex<Option<JoinHandle<()>>>,
    redraw_tx: async_channel::Sender<()>,
    frames: FrameFeed,
    pub(crate) rate_milli: AtomicI64,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Player {
    pub fn new() -> Arc<Self> {
        let (wake_tx, wake_rx) = async_channel::bounded::<()>(1);
        let (redraw_tx, redraw_rx) = async_channel::bounded::<()>(1);
        // Nothing waits on `wake`: the UI polls `snapshot()`. Keep the receiver alive so sends stay cheap.
        std::mem::forget(wake_rx);
        let engine = RealEngine::new(wake_tx, redraw_tx.clone());
        let frames = engine.frames().clone();
        frames.set_ui_activity(true, true);
        let window: Arc<Mutex<Option<NativeWindow>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let player = Arc::new(Self {
            together: Mutex::default(),
            engine: Mutex::new(engine),
            window: Arc::clone(&window),
            shared: Mutex::default(),
            stop: Arc::clone(&stop),
            render: Mutex::new(None),
            redraw_tx,
            frames: frames.clone(),
            rate_milli: AtomicI64::new(1000),
        });
        let handle = std::thread::Builder::new()
            .name("kinora-render".into())
            .spawn(move || render_loop(&redraw_rx, &frames, &window, &stop))
            .ok();
        *lock(&player.render) = handle;
        player
    }

    pub fn set_window(&self, window: Option<NativeWindow>) {
        let present = window.is_some();
        *lock(&self.window) = window;
        if present {
            // Draw the frame that is already decoded (after rotation or returning to the app).
            let _ = self.redraw_tx.try_send(());
        }
    }

    pub fn open(&self, path: &str) {
        {
            let mut shared = lock(&self.shared);
            shared.info = None;
            shared.error = None;
            shared.ended = false;
            shared.state = PlaybackState::Loading;
        }
        // A document the user picked arrives as `/proc/self/fd/N`. Re-opening that path is checked
        // against the file's own permissions (scoped storage can refuse it), so read the descriptor
        // Kotlin already holds instead.
        if let Some(file) = descriptor_file(path) {
            let size = file.metadata().ok().map(|m| m.len());
            let reader: kinora_player::engine::ReaderSource = (Box::new(file), size);
            lock(&self.engine).open_reader(std::path::Path::new(path), reader, None);
            return;
        }
        lock(&self.engine).command(Command::Open(path.to_owned()));
    }

    pub fn command(&self, code: i32, arg: i64) {
        use code::*;
        let command = match code {
            PLAY => Command::Play,
            PAUSE => Command::Pause,
            TOGGLE => Command::TogglePause,
            SEEK => Command::Seek {
                to: arg,
                exact: true,
            },
            SEEK_RELATIVE => Command::SeekRelative(arg),
            RATE_MILLI => {
                self.rate_milli.store(arg, Ordering::Relaxed);
                Command::SetRate(arg as f64 / 1000.0)
            }
            VOLUME_MILLI => Command::SetVolume(arg as f32 / 1000.0),
            MUTE => Command::SetMuted(arg != 0),
            STOP => Command::Stop,
            SELECT_AUDIO => Command::SelectTrack {
                kind: TrackKind::Audio,
                id: u32::try_from(arg).ok(),
            },
            SELECT_SUBTITLE => Command::SelectTrack {
                kind: TrackKind::Subtitle,
                id: u32::try_from(arg).ok(),
            },
            AUDIO_DELAY_US => {
                lock(&self.engine).set_audio_delay(arg);
                return;
            }
            STEP_FORWARD => Command::FrameStep { forward: true },
            STEP_BACK => Command::FrameStep { forward: false },
            _ => return,
        };
        lock(&self.engine).command(command);
    }

    /// Drain engine events into the shared state and fill `out` (see `NativePlayer.kt` for the layout).
    pub fn snapshot(&self, out: &mut [i64]) {
        let mut engine = lock(&self.engine);
        let mut events = Vec::new();
        engine.poll_events(&mut events);
        let position = engine.position();
        let buffering = engine.buffering();
        let buffered = engine.buffered();
        drop(engine);
        let mut shared = lock(&self.shared);
        for event in events {
            match event {
                Event::Opened(info) => {
                    shared.info_json = Some(info_json(&info));
                    shared.info = Some(info);
                    shared.info_serial += 1;
                }
                Event::StateChanged(state) => {
                    shared.state = state;
                    if state == PlaybackState::Ended {
                        shared.ended = true;
                    }
                }
                Event::EndOfStream => shared.ended = true,
                // Fatal failures also arrive as `StateChanged(Error)`; a bare `Error` is a warning to show once.
                Event::Error(message) => shared.error = Some(message),
                Event::Position(_) | Event::Buffered { .. } => {}
            }
        }
        let (width, height, duration) = shared.info.as_ref().map_or((0, 0, -1), |info| {
            (
                i64::from(info.width),
                i64::from(info.height),
                info.duration.unwrap_or(-1),
            )
        });
        let values = [
            state_code(shared.state),
            position,
            duration,
            i64::from(buffering),
            width,
            height,
            shared.info_serial,
            self.rate_milli.load(Ordering::Relaxed),
            buffered.unwrap_or(-1),
        ];
        for (slot, value) in out.iter_mut().zip(values) {
            *slot = value;
        }
    }

    pub fn take_info_json(&self) -> Option<String> {
        lock(&self.shared).info_json.take()
    }

    /// New embedded subtitle cues since the last call, as JSON (see `subs::batch_json`).
    pub fn poll_subtitles(&self) -> Option<String> {
        let batch = lock(&self.engine).poll_subtitles()?;
        Some(crate::subs::batch_json(batch.generation, &batch.events))
    }

    pub fn take_error(&self) -> Option<String> {
        lock(&self.shared).error.take()
    }

    pub fn set_visible(&self, visible: bool) {
        self.frames.set_ui_activity(visible, visible);
        if visible {
            let _ = self.redraw_tx.try_send(());
        }
    }

    pub(crate) fn send_engine(&self, command: Command) {
        lock(&self.engine).command(command);
    }

    /// Open a Watch Together stream: `path` is only a display name.
    pub(crate) fn open_remote(
        &self,
        path: &std::path::Path,
        reader: kinora_player::engine::ReaderSource,
        cancel: Option<Box<dyn Fn() + Send>>,
    ) {
        {
            let mut shared = lock(&self.shared);
            shared.info = None;
            shared.error = None;
            shared.ended = false;
            shared.state = PlaybackState::Loading;
        }
        lock(&self.engine).open_reader(path, reader, cancel);
    }

    pub fn close(&self) {
        lock(&self.engine).close();
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.redraw_tx.try_send(());
        if let Some(handle) = lock(&self.render).take() {
            let _ = handle.join();
        }
    }
}

fn render_loop(
    redraw: &async_channel::Receiver<()>,
    frames: &FrameFeed,
    window: &Mutex<Option<NativeWindow>>,
    stop: &AtomicBool,
) {
    let mut presented = Presented::default();
    while redraw.recv_blocking().is_ok() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let (serial, frame) = frames.snapshot();
        let Some(frame) = frame else {
            continue;
        };
        let guard = lock(window);
        match guard.as_ref() {
            Some(window) => render::present(window, serial, &frame, &mut presented),
            None => presented = Presented::default(),
        }
    }
}

fn state_code(state: PlaybackState) -> i64 {
    match state {
        PlaybackState::Idle => 0,
        PlaybackState::Loading => 1,
        PlaybackState::Playing => 2,
        PlaybackState::Paused => 3,
        PlaybackState::Buffering => 4,
        PlaybackState::Ended => 5,
        PlaybackState::Error => 6,
    }
}

fn info_json(info: &MediaInfo) -> String {
    let tracks: Vec<_> = info
        .tracks
        .iter()
        .map(|track| {
            serde_json::json!({
                "id": track.id,
                "kind": match track.kind {
                    TrackKind::Video => "video",
                    TrackKind::Audio => "audio",
                    TrackKind::Subtitle => "subtitle",
                },
                "codec": track.codec,
                "language": track.language,
                "title": track.title,
                "default": track.default,
                "forced": track.forced,
                "channels": track.channels,
                "width": track.width,
                "height": track.height,
            })
        })
        .collect();
    let chapters: Vec<_> = info
        .chapters
        .iter()
        .map(|c| serde_json::json!({"start": c.start, "end": c.end, "title": c.title}))
        .collect();
    serde_json::json!({
        "title": info.title,
        "duration": info.duration,
        "width": info.width,
        "height": info.height,
        "frameRate": info.frame_rate,
        "seekable": info.seekable,
        "tracks": tracks,
        "chapters": chapters,
    })
    .to_string()
}

/// The file behind a `/proc/self/fd/N` path, as an independent duplicate of that descriptor.
fn descriptor_file(path: &str) -> Option<std::fs::File> {
    use std::os::fd::{BorrowedFd, RawFd};
    let fd: RawFd = path.strip_prefix("/proc/self/fd/")?.parse().ok()?;
    // SAFETY: Kotlin keeps this ParcelFileDescriptor open for the duration of `nativeOpen`; the
    // borrow only lasts for the duplication below.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    borrowed.try_clone_to_owned().ok().map(std::fs::File::from)
}
