//! "Test mic": hear yourself for a few seconds (no echo cancellation), with a level meter.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, bounded};
use kinora_audio::{Resampler, remap_channels};
use kinora_core::rt::{RtError, RtResult, VoiceEvent};

use crate::backend::{MicBackend, OutputBackend};

pub struct MicTest {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
    events: Receiver<VoiceEvent>,
}

impl fmt::Debug for MicTest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MicTest").finish_non_exhaustive()
    }
}

impl MicTest {
    /// Open the mic and output and loop the mic to the speakers for `duration`.
    pub fn start(
        mic: Arc<dyn MicBackend>,
        mic_id: Option<String>,
        out: Arc<dyn OutputBackend>,
        out_id: Option<String>,
        duration: Duration,
    ) -> RtResult<Self> {
        let mut source = mic.open(mic_id.as_deref())?;
        let output = out.open(out_id.as_deref())?;
        let (tx, events) = bounded(64);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("kinora-voice-mictest".into())
            .spawn(move || {
                let mut output = output;
                let ch = output.aux.channels();
                let Ok(mut rs) = Resampler::new(source.sample_rate(), output.aux.sample_rate(), 1)
                else {
                    return;
                };
                output.handle.set_voice_active(true);
                let (mut raw, mut dev, mut inter) = (Vec::new(), Vec::new(), Vec::new());
                let started = Instant::now();
                let mut last_level = Instant::now();
                let mut peak = 0.0f32;
                while !stop2.load(Ordering::Acquire) && started.elapsed() < duration {
                    raw.clear();
                    source.read(&mut raw);
                    peak = raw.iter().fold(peak, |p, x| p.max(x.abs()));
                    dev.clear();
                    let _ = rs.process(&raw, &mut dev);
                    inter.clear();
                    remap_channels(&dev, 1, ch, &mut inter);
                    if output.aux.queued_frames() < output.aux.sample_rate() as usize / 5 {
                        output.aux.push(&inter);
                    }
                    if last_level.elapsed() >= Duration::from_millis(50) {
                        last_level = Instant::now();
                        let db = 20.0 * (peak + 1e-6).log10();
                        let _ = tx
                            .try_send(VoiceEvent::InputLevel(((db + 60.0) / 60.0).clamp(0.0, 1.0)));
                        peak = 0.0;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                output.handle.set_voice_active(false);
            })
            .map_err(|e| RtError::Other(e.to_string()))?;
        Ok(Self {
            stop,
            thread: Some(thread),
            events,
        })
    }

    pub fn events(&self) -> Receiver<VoiceEvent> {
        self.events.clone()
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MicTest {
    fn drop(&mut self) {
        self.stop();
    }
}
