//! The deterministic capture half: APM -> VAD -> gate -> Opus -> [`AudioPacket`].
//!
//! Fed one 10 ms 48 kHz mono frame at a time together with the matching render reference, so it
//! runs in tests with no threads or devices.

use kinora_core::rt::{AudioFlags, AudioPacket, MicMode, ParticipantId, consts};

use crate::apm::Apm;
use crate::codec::{CodecError, FrameEncoder, VoiceCodec};
use crate::gate::MicGate;
use crate::vad::VoiceDetector;
use crate::{FRAME_10MS, FRAME_20MS};

/// What happened to one frame.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameInfo {
    /// Post-APM level for meters, 0..=1 (-60 dBFS..0 dBFS).
    pub level: f32,
    /// Post-APM speech decision.
    pub vad: bool,
    /// The gate let this frame through.
    pub gate_open: bool,
}

pub struct CapturePipeline {
    apm: Box<dyn Apm>,
    vad: Box<dyn VoiceDetector>,
    gate: MicGate,
    enc: Box<dyn FrameEncoder>,
    local: ParticipantId,
    work: Vec<f32>,
    pending: Vec<f32>,
    pending_open: bool,
    pending_vad: bool,
    pending_ts_us: i64,
    seq: u16,
    prev_sent: bool,
    packet_buf: [u8; consts::MAX_AUDIO_DATAGRAM],
    packets_sent: u64,
    bytes_sent: u64,
}

impl std::fmt::Debug for CapturePipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturePipeline")
            .field("local", &self.local)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

fn level_of(frame: &[f32]) -> f32 {
    let e = frame.iter().map(|x| x * x).sum::<f32>() / frame.len().max(1) as f32;
    let db = 10.0 * (e + 1e-12).log10();
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

impl CapturePipeline {
    pub fn new(
        codec: &dyn VoiceCodec,
        apm: Box<dyn Apm>,
        vad: Box<dyn VoiceDetector>,
        local: ParticipantId,
        bitrate_bps: u32,
    ) -> Result<Self, CodecError> {
        Ok(Self {
            apm,
            vad,
            gate: MicGate::new(),
            enc: codec.new_encoder(bitrate_bps)?,
            local,
            work: vec![0.0; FRAME_10MS],
            pending: Vec::with_capacity(FRAME_20MS),
            pending_open: false,
            pending_vad: false,
            pending_ts_us: 0,
            seq: 0,
            prev_sent: false,
            packet_buf: [0; consts::MAX_AUDIO_DATAGRAM],
            packets_sent: 0,
            bytes_sent: 0,
        })
    }

    pub fn set_local(&mut self, id: ParticipantId) {
        self.local = id;
    }

    pub fn apm_mut(&mut self) -> &mut dyn Apm {
        self.apm.as_mut()
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        self.enc.set_bitrate(bps);
    }

    pub fn set_dtx(&mut self, on: bool) {
        self.enc.set_dtx(on);
    }

    pub fn set_loss_perc(&mut self, pct: u8) {
        self.enc.set_packet_loss_perc(pct);
    }

    /// The last processed (post-APM) 10 ms frame.
    pub fn processed(&self) -> &[f32] {
        &self.work
    }

    pub fn packets_sent(&self) -> u64 {
        self.packets_sent
    }

    pub fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    /// Forget partial frames and gate timers (mic switched Muted -> Live).
    pub fn reset(&mut self) {
        self.pending.clear();
        self.pending_open = false;
        self.pending_vad = false;
        self.gate.reset();
        self.vad.reset();
        self.prev_sent = false;
    }

    /// Process one 10 ms frame. `render` is the matching far-end reference (silence when nothing
    /// plays). `time_us` is the capture time of the frame on the host clock.
    pub fn process(
        &mut self,
        mic: &[f32],
        render: &[f32],
        time_us: i64,
        mode: MicMode,
        ptt_held: bool,
    ) -> (FrameInfo, Option<AudioPacket>) {
        debug_assert_eq!(mic.len(), FRAME_10MS);
        self.work.copy_from_slice(&mic[..FRAME_10MS]);
        self.apm.process_render(render);
        self.apm.process_capture(&mut self.work);
        for s in &mut self.work {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        let vad = self.vad.push(&self.work);
        let open = self.gate.step(mode, vad, ptt_held);
        let info = FrameInfo {
            level: level_of(&self.work),
            vad,
            gate_open: open,
        };
        if self.pending.is_empty() {
            self.pending_ts_us = time_us;
            self.pending_open = false;
            self.pending_vad = false;
        }
        self.pending.extend_from_slice(&self.work);
        self.pending_open |= open;
        self.pending_vad |= vad;
        if self.pending.len() < FRAME_20MS {
            return (info, None);
        }
        let packet = if self.pending_open {
            self.encode_pending()
        } else {
            self.prev_sent = false;
            None
        };
        self.pending.clear();
        (info, packet)
    }

    fn encode_pending(&mut self) -> Option<AudioPacket> {
        let len = match self.enc.encode(&self.pending, &mut self.packet_buf) {
            Ok(n) if n > 0 => n,
            Ok(_) => return None,
            Err(e) => {
                tracing::warn!("opus encode failed: {e}");
                return None;
            }
        };
        let pkt = AudioPacket {
            sender: self.local,
            seq: self.seq,
            ts_20ms: AudioPacket::ts_from_micros(self.pending_ts_us),
            flags: AudioFlags {
                vad: self.pending_vad,
                dtx: len <= 2,
                fec: self.prev_sent && self.enc.fec_enabled(),
            },
            opus: self.packet_buf[..len].to_vec(),
        };
        self.seq = self.seq.wrapping_add(1);
        self.prev_sent = true;
        self.packets_sent += 1;
        self.bytes_sent += len as u64;
        Some(pkt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apm::NullApm;
    use crate::codec::RopusCodec;
    use crate::vad::EnergyVad;

    fn pipe() -> CapturePipeline {
        CapturePipeline::new(
            &RopusCodec,
            Box::new(NullApm),
            Box::new(EnergyVad::default()),
            ParticipantId(2),
            24_000,
        )
        .unwrap()
    }

    fn tone(k: usize) -> Vec<f32> {
        (0..FRAME_10MS)
            .map(|i| {
                0.3 * (std::f32::consts::TAU * 440.0 * (i + k * FRAME_10MS) as f32 / 48_000.0).sin()
            })
            .collect()
    }

    #[test]
    fn open_mic_emits_one_packet_per_20ms_with_increasing_seq_and_ts() {
        let mut p = pipe();
        let z = vec![0.0; FRAME_10MS];
        let mut pk = Vec::new();
        for k in 0..20 {
            let (_, out) = p.process(&tone(k), &z, k as i64 * 10_000, MicMode::OpenMic, false);
            pk.extend(out);
        }
        assert_eq!(pk.len(), 10);
        for (i, w) in pk.iter().enumerate() {
            assert_eq!(w.seq, i as u16);
            assert_eq!(w.ts_20ms, i as u32);
            assert_eq!(w.sender, ParticipantId(2));
            assert!(w.opus.len() <= consts::MAX_AUDIO_DATAGRAM);
            assert!(w.flags.vad);
        }
        assert!(!pk[0].flags.fec && pk[1].flags.fec);
    }

    #[test]
    fn voice_activation_stops_after_the_hang_and_seq_stays_contiguous() {
        let mut p = pipe();
        let z = vec![0.0; FRAME_10MS];
        let mut sent_ts = Vec::new();
        let mut seqs = Vec::new();
        for k in 0..300 {
            let mic = if k < 50 || (200..250).contains(&k) {
                tone(k)
            } else {
                z.clone()
            };
            let (_, out) = p.process(&mic, &z, k as i64 * 10_000, MicMode::VoiceActivation, false);
            if let Some(o) = out {
                sent_ts.push(o.ts_20ms);
                seqs.push(o.seq);
            }
        }
        // Speech 0..500 ms + 400 ms hang, then again 2000..2500 ms + hang.
        assert!(sent_ts.iter().any(|&t| t < 25));
        assert!(
            !sent_ts.iter().any(|&t| (46..100).contains(&t)),
            "silent gap"
        );
        assert!(sent_ts.iter().any(|&t| t >= 100));
        assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "{seqs:?}");
    }

    #[test]
    fn ptt_only_sends_while_held() {
        let mut p = pipe();
        let z = vec![0.0; FRAME_10MS];
        let mut n = 0;
        for k in 0..100 {
            let held = (20..60).contains(&k);
            let (_, out) = p.process(&tone(k), &z, k as i64 * 10_000, MicMode::PushToTalk, held);
            if let Some(o) = out {
                n += 1;
                assert!((10..=35).contains(&o.ts_20ms), "ts {}", o.ts_20ms);
            }
        }
        assert!((22..=26).contains(&n), "{n}");
    }

    #[test]
    fn level_meter_range() {
        assert_eq!(level_of(&[0.0; 10]), 0.0);
        assert!(level_of(&[0.5; 10]) > 0.85);
        assert!(level_of(&[0.001; 10]) < 0.1);
    }
}
