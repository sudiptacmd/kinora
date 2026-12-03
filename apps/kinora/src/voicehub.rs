//! Voice over the movie player's audio device.
//!
//! The player thread opens one `AudioOutput` per media session. When it does, [`publish`] takes the
//! voice ends of that output (the aux ring and the render tap) and parks them here; the voice
//! engine's [`AppOutput`] backend picks them up, so voice and movie share one device and one
//! callback, and the echo-cancellation reference is the real final mix. When the player opens a new
//! output (a new file, a quality switch, an output-device change) [`generation`] changes and the
//! app re-installs voice on it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use kinora_audio::AudioOutput;
use kinora_core::rt::{DeviceInfo, RtResult};
use kinora_voice::{CpalOutputBackend, OutputBackend, VoiceOutput};

#[derive(Default)]
struct Hub {
    slot: Mutex<Option<VoiceOutput>>,
    /// Output device the user chose (`None` = system default). The player opens its next output on it.
    device: Mutex<Option<String>>,
    generation: AtomicU64,
}

fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(Hub::default)
}

/// The player opened `output`: park its voice ends for the voice engine.
pub fn publish(output: &AudioOutput) {
    let Some(io) = output.take_voice_io() else {
        return;
    };
    let h = hub();
    let voice = VoiceOutput {
        aux: io.aux,
        tap: io.tap,
        handle: output.handle(),
        device_id: output.device_id().map(str::to_owned),
        // The player owns the device; closing the voice side must not close it.
        keepalive: Box::new(()),
    };
    *h.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(voice);
    h.generation.fetch_add(1, Ordering::AcqRel);
}

/// Bumps every time the player publishes a new output.
pub fn generation() -> u64 {
    hub().generation.load(Ordering::Acquire)
}

/// A published output is waiting to be picked up.
pub fn has_output() -> bool {
    hub()
        .slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some()
}

/// The device the player should open next (`None` = system default).
pub fn desired_device() -> Option<String> {
    hub()
        .device
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub fn set_desired_device(id: Option<String>) {
    *hub().device.lock().unwrap_or_else(PoisonError::into_inner) = id;
}

/// The voice engine's output: the player's device when one is open, else its own stream.
#[derive(Debug, Default, Clone, Copy)]
pub struct AppOutput;

impl OutputBackend for AppOutput {
    fn list(&self) -> RtResult<Vec<DeviceInfo>> {
        CpalOutputBackend.list()
    }

    fn open(&self, id: Option<&str>) -> RtResult<VoiceOutput> {
        let h = hub();
        let mut slot = h.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot
            .as_ref()
            .is_some_and(|s| id.is_none() || s.device_id.as_deref() == id)
        {
            return Ok(slot.take().expect("checked"));
        }
        drop(slot);
        // No player output (or it is on another device): voice gets a stream of its own.
        CpalOutputBackend.open(id)
    }
}
