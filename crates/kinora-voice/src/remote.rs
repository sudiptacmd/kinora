//! One remote talker: jitter buffer -> Opus decode (PLC / FEC) -> WSOLA play-out adaption.

use std::collections::VecDeque;

use kinora_audio::TimeStretcher;
use kinora_core::rt::AudioPacket;

use crate::codec::{CodecError, FrameDecoder, VoiceCodec};
use crate::jitter::{JitterBuffer, JitterStats, MAX_PLC_FRAMES, Pull};
use crate::{FRAME_20MS, RATE};

/// Play-out speed when the buffer is too deep (pitch preserved by WSOLA).
const RATE_FAST: f64 = 1.06;
/// Hard bound on buffered audio above the target (a network stall delivering a burst).
const HARD_EXCESS_MS: f32 = 200.0;

#[derive(Debug)]
pub struct RemoteVoice {
    jb: JitterBuffer,
    dec: Box<dyn FrameDecoder>,
    stretch: TimeStretcher,
    pcm: VecDeque<f32>,
    frame: Vec<f32>,
    scratch: Vec<f32>,
    lost_run: u32,
    fast: bool,
    decode_errors: u64,
    plc_frames: u64,
}

impl RemoteVoice {
    pub fn new(codec: &dyn VoiceCodec) -> Result<Self, CodecError> {
        Ok(Self {
            jb: JitterBuffer::new(),
            dec: codec.new_decoder()?,
            stretch: TimeStretcher::new(RATE, 1),
            pcm: VecDeque::with_capacity(4 * FRAME_20MS),
            frame: vec![0.0; FRAME_20MS],
            scratch: Vec::with_capacity(2 * FRAME_20MS),
            lost_run: 0,
            fast: false,
            decode_errors: 0,
            plc_frames: 0,
        })
    }

    pub fn push_packet(&mut self, pkt: &AudioPacket, arrival_us: i64) {
        if pkt.opus.is_empty() || pkt.opus.len() > kinora_core::rt::consts::MAX_AUDIO_DATAGRAM {
            return;
        }
        self.jb.push(
            pkt.ts_20ms,
            pkt.seq,
            pkt.flags,
            pkt.opus.clone(),
            arrival_us,
        );
    }

    pub fn jitter_stats(&self) -> JitterStats {
        self.jb.stats()
    }

    pub fn decode_errors(&self) -> u64 {
        self.decode_errors
    }

    pub fn plc_frames(&self) -> u64 {
        self.plc_frames
    }

    /// True while a talk spurt is buffered or playing.
    pub fn is_active(&self) -> bool {
        !self.jb.is_idle() || !self.pcm.is_empty()
    }

    pub fn buffered_ms(&self) -> f32 {
        self.jb.buffered_ms() + self.pcm.len() as f32 / 48.0
    }

    fn adapt_rate(&mut self) {
        let buffered = self.jb.buffered_ms();
        let target = self.jb.target_ms();
        if buffered > target + HARD_EXCESS_MS {
            self.jb.trim_to(target + 60.0);
        }
        let buffered = self.jb.buffered_ms();
        if self.fast {
            self.fast = buffered > target + 20.0;
        } else {
            self.fast = buffered > target + 60.0;
        }
        // Only speed up. A receiver clock that runs slightly fast shows up as an occasional
        // concealed frame (about one per 200 s at 100 ppm), which is cheaper and cleaner than
        // continuously time-stretching a healthy stream.
        let rate = if self.fast { RATE_FAST } else { 1.0 };
        if (self.stretch.target_rate() - rate).abs() > 1e-9 {
            self.stretch.set_rate(rate);
        }
    }

    fn produce_slot(&mut self, now_us: i64, decode: bool) -> bool {
        self.adapt_rate();
        let pull = self.jb.pull(now_us);
        match pull {
            Pull::Idle | Pull::Waiting => return false,
            Pull::Gap => {
                self.lost_run = 0;
                self.frame.fill(0.0);
            }
            Pull::Packet { opus, .. } if decode => {
                self.lost_run = 0;
                if self.dec.decode(&opus, &mut self.frame).is_err() {
                    self.decode_errors += 1;
                    self.frame.fill(0.0);
                }
            }
            Pull::Fec { next_opus } if decode => {
                self.lost_run = 0;
                self.plc_frames += 1;
                if self.dec.decode_fec(&next_opus, &mut self.frame).is_err() {
                    self.decode_errors += 1;
                    self.frame.fill(0.0);
                }
            }
            Pull::Lost if decode => {
                self.lost_run += 1;
                if self.lost_run <= MAX_PLC_FRAMES {
                    self.plc_frames += 1;
                    if self.dec.conceal(&mut self.frame).is_err() {
                        self.frame.fill(0.0);
                    }
                    if self.lost_run == MAX_PLC_FRAMES {
                        // Fade the last concealed frame out.
                        let n = self.frame.len() as f32;
                        for (i, s) in self.frame.iter_mut().enumerate() {
                            *s *= 1.0 - i as f32 / n;
                        }
                    }
                } else {
                    self.frame.fill(0.0);
                }
            }
            // Not decoding (deafened / muted for me): consume the slot, play nothing.
            _ => self.frame.fill(0.0),
        }
        self.scratch.clear();
        if self.stretch.is_bypass() && (self.stretch.target_rate() - 1.0).abs() < 1e-9 {
            self.pcm.extend(self.frame.iter().copied());
        } else {
            let _ = self.stretch.process(&self.frame, &mut self.scratch);
            self.pcm.extend(self.scratch.iter().copied());
        }
        true
    }

    /// Fill `out` (mono 48 kHz, normally 10 ms). `decode == false` consumes packets without
    /// decoding (deafened). Returns the raw speaking decision for this block.
    pub fn tick(&mut self, now_us: i64, decode: bool, out: &mut [f32]) -> bool {
        let mut guard = 0;
        while self.pcm.len() < out.len() && guard < 8 {
            guard += 1;
            if !self.produce_slot(now_us, decode) {
                break;
            }
        }
        let mut energy = 0.0f32;
        for o in out.iter_mut() {
            let s = self.pcm.pop_front().unwrap_or(0.0);
            *o = s;
            energy += s * s;
        }
        if self.jb.is_idle() && self.pcm.is_empty() {
            self.stretch.reset();
            self.fast = false;
        }
        let rms = (energy / out.len().max(1) as f32).sqrt();
        if decode {
            rms > 0.01 || (self.jb.last_vad() && rms > 0.001)
        } else {
            self.jb.last_vad() && !self.jb.is_idle()
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::codec::RopusCodec;
    use kinora_core::rt::{AudioFlags, ParticipantId};

    fn packets(n: usize, hz: f32) -> Vec<AudioPacket> {
        let c = RopusCodec;
        let mut enc = c.new_encoder(24_000).unwrap();
        (0..n)
            .map(|k| {
                let pcm: Vec<f32> = (0..FRAME_20MS)
                    .map(|i| {
                        0.3 * (std::f32::consts::TAU * hz * (i + k * FRAME_20MS) as f32 / 48_000.0)
                            .sin()
                    })
                    .collect();
                let mut buf = vec![0u8; 200];
                let len = enc.encode(&pcm, &mut buf).unwrap();
                buf.truncate(len);
                AudioPacket {
                    sender: ParticipantId(1),
                    seq: k as u16,
                    ts_20ms: k as u32,
                    flags: AudioFlags {
                        vad: true,
                        dtx: false,
                        fec: true,
                    },
                    opus: buf,
                }
            })
            .collect()
    }

    pub(crate) fn goertzel(x: &[f32], hz: f32) -> f32 {
        let w = std::f32::consts::TAU * hz / 48_000.0;
        let (mut re, mut im) = (0.0f32, 0.0f32);
        for (i, s) in x.iter().enumerate() {
            re += s * (w * i as f32).cos();
            im += s * (w * i as f32).sin();
        }
        2.0 * (re * re + im * im).sqrt() / x.len() as f32
    }

    #[test]
    fn plays_the_tone_after_the_initial_delay_and_goes_idle() {
        let mut rv = RemoteVoice::new(&RopusCodec).unwrap();
        let pk = packets(100, 440.0);
        let mut out_all = Vec::new();
        let mut buf = [0.0f32; 480];
        let mut speaking_seen = false;
        for t in 0..400 {
            let now = t * 10_000;
            // Packet k arrives at its capture time (k * 20 ms).
            if now % 20_000 == 0
                && let Some(p) = pk.get((now / 20_000) as usize)
            {
                rv.push_packet(p, now);
            }
            speaking_seen |= rv.tick(now, true, &mut buf);
            out_all.extend_from_slice(&buf);
        }
        assert!(speaking_seen);
        let mid = &out_all[48_000..96_000];
        assert!(goertzel(mid, 440.0) > 0.2, "{}", goertzel(mid, 440.0));
        assert!(goertzel(mid, 1000.0) < 0.02);
        assert!(!rv.is_active(), "idle after the talk spurt ends");
        assert!(rv.plc_frames() <= 3);
    }

    #[test]
    fn loss_is_concealed_and_output_stays_finite() {
        let mut rv = RemoteVoice::new(&RopusCodec).unwrap();
        let pk = packets(100, 300.0);
        let mut buf = [0.0f32; 480];
        let mut all = Vec::new();
        for t in 0..300 {
            let now = t * 10_000;
            if now % 20_000 == 0 {
                let k = (now / 20_000) as usize;
                if let Some(p) = pk.get(k)
                    && k % 10 != 5
                {
                    rv.push_packet(p, now);
                }
            }
            rv.tick(now, true, &mut buf);
            all.extend_from_slice(&buf);
        }
        assert!(all.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        assert!(rv.plc_frames() >= 5);
        assert!(goertzel(&all[48_000..96_000], 300.0) > 0.15);
    }

    #[test]
    fn deafened_consumes_without_output() {
        let mut rv = RemoteVoice::new(&RopusCodec).unwrap();
        let pk = packets(30, 440.0);
        let mut buf = [0.0f32; 480];
        for t in 0..100 {
            let now = t * 10_000;
            if now % 20_000 == 0
                && let Some(p) = pk.get((now / 20_000) as usize)
            {
                rv.push_packet(p, now);
            }
            rv.tick(now, false, &mut buf);
            assert!(buf.iter().all(|x| *x == 0.0));
        }
    }

    #[test]
    fn burst_after_a_stall_is_bounded() {
        let mut rv = RemoteVoice::new(&RopusCodec).unwrap();
        let pk = packets(100, 440.0);
        let mut buf = [0.0f32; 480];
        // 1.5 s of packets all arrive at once at t = 500 ms.
        for t in 0..300 {
            let now = t * 10_000;
            if now == 0 {
                rv.push_packet(&pk[0], now);
            }
            if now == 500_000 {
                for p in &pk[1..75] {
                    rv.push_packet(p, now);
                }
            }
            rv.tick(now, true, &mut buf);
            assert!(rv.buffered_ms() < 450.0, "t={t} {}", rv.buffered_ms());
        }
    }
}
