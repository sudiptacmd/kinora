//! Voice over the movie player's audio device.
//!
//! The player thread opens one `AudioOutput` per media session. When it does, [`publish`] takes the
//! voice ends of that output (the aux ring and the render tap) and parks them here; the voice
//! engine's [`AppOutput`] backend picks them up, so voice and movie share one device and one
//! callback, and the echo-cancellation reference is the real final mix. When the player opens a new
//! output (a new file, a quality switch, an output-device change) [`generation`] changes and the
//! app re-installs voice on it.
//!
//! The player suspends a paused output's stream once the movie fade is done, unless voice is
//! attached. Voice can attach later (a guest joins while the movie is paused), so picking up a
//! parked output marks voice active and pings the player's wake channel; the player then
//! restarts the stream.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use kinora_audio::AudioOutput;
use kinora_core::rt::{DeviceInfo, RtResult};
use kinora_voice::{CpalOutputBackend, OutputBackend, VoiceOutput};

#[derive(Default)]
struct Hub {
    slot: Mutex<Option<Parked>>,
    /// Output device the user chose (`None` = system default). The player opens its next output on it.
    device: Mutex<Option<String>>,
    generation: AtomicU64,
}

struct Parked {
    voice: VoiceOutput,
    /// Tells the player thread that owns the device to restart a suspended stream.
    wake: crossbeam_channel::Sender<()>,
}

fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(Hub::default)
}

/// The player opened `output`: park its voice ends for the voice engine. `wake` reaches the
/// player thread, which restarts the stream if it suspended it.
pub fn publish(output: &AudioOutput, wake: crossbeam_channel::Sender<()>) {
    let Some(io) = output.take_voice_io() else {
        return;
    };
    let voice = VoiceOutput {
        aux: io.aux,
        tap: io.tap,
        handle: output.handle(),
        device_id: output.device_id().map(str::to_owned),
        // The player owns the device; closing the voice side must not close it.
        keepalive: Box::new(()),
    };
    park(voice, wake);
}

fn park(voice: VoiceOutput, wake: crossbeam_channel::Sender<()>) {
    let h = hub();
    *h.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Parked { voice, wake });
    h.generation.fetch_add(1, Ordering::AcqRel);
}

/// Take the parked output for device `id` (`None` = any), marking voice active on it and waking
/// the player so a stream it suspended while paused starts again.
fn take_parked(id: Option<&str>) -> Option<VoiceOutput> {
    let mut slot = hub().slot.lock().unwrap_or_else(PoisonError::into_inner);
    if !slot
        .as_ref()
        .is_some_and(|p| id.is_none() || p.voice.device_id.as_deref() == id)
    {
        return None;
    }
    let Parked { voice, wake } = slot.take()?;
    drop(slot);
    // Set before waking, so the player cannot suspend again in between.
    voice.handle.set_voice_active(true);
    let _ = wake.try_send(());
    Some(voice)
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
        if let Some(voice) = take_parked(id) {
            return Ok(voice);
        }
        // No player output (or it is on another device): voice gets a stream of its own.
        CpalOutputBackend.open(id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kinora_audio::{DspControls, EngineHandle, engine_pair_voice};
    use kinora_core::{MasterClock, SharedAudioParams};

    use super::*;

    /// Voice attaching to a paused (possibly suspended) player output must mark voice active
    /// and wake the player so it restarts the stream; otherwise remote voice stays silent until
    /// the movie plays again.
    #[test]
    fn picking_up_a_parked_output_marks_voice_active_and_wakes_the_player() {
        let (_movie, _engine, shared, io) = engine_pair_voice(
            48_000,
            2,
            100,
            SharedAudioParams::new(),
            Arc::new(MasterClock::new()),
            DspControls::new(),
        )
        .expect("engine");
        let handle = EngineHandle::new_for_tests(shared);
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        park(
            VoiceOutput {
                aux: io.aux,
                tap: io.tap,
                handle: handle.clone(),
                device_id: Some("player".into()),
                keepalive: Box::new(()),
            },
            wake_tx,
        );
        assert!(!handle.voice_active());
        assert!(take_parked(Some("elsewhere")).is_none());
        assert!(wake_rx.try_recv().is_err(), "no wake for another device");
        let voice = take_parked(None).expect("parked output");
        assert!(voice.handle.voice_active());
        assert!(wake_rx.try_recv().is_ok(), "player woken");
        assert!(!has_output());
    }
}
