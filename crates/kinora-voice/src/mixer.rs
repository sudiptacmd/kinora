//! Per-participant gain mixer (pure, 10 ms mono 48 kHz blocks).

use std::collections::HashMap;

use kinora_core::rt::{AudioPacket, ParticipantId, consts};

use crate::FRAME_10MS;
use crate::codec::VoiceCodec;
use crate::remote::RemoteVoice;
use crate::speaking::SpeakingTracker;

const MAX_REMOTES: usize = 16;

#[derive(Debug)]
struct Entry {
    voice: RemoteVoice,
    gain_cur: f32,
    gain_target: f32,
    speaking: SpeakingTracker,
}

/// Mixes decoded remote voices. Gains are per participant (0..=200 %), plus deafen and a master
/// voice volume. Gain changes ramp across one block (no clicks).
#[derive(Debug)]
pub struct Mixer {
    codec: std::sync::Arc<dyn VoiceCodec>,
    entries: HashMap<ParticipantId, Entry>,
    gains: HashMap<ParticipantId, f32>,
    deafened: bool,
    master: f32,
    master_cur: f32,
}

fn soft_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.8;
    let a = x.abs();
    if a <= KNEE {
        x
    } else {
        x.signum() * (KNEE + (1.0 - KNEE) * ((a - KNEE) / (1.0 - KNEE)).tanh())
    }
}

impl Mixer {
    pub fn new(codec: std::sync::Arc<dyn VoiceCodec>) -> Self {
        Self {
            codec,
            entries: HashMap::new(),
            gains: HashMap::new(),
            deafened: false,
            master: 1.0,
            master_cur: 1.0,
        }
    }

    pub fn set_gain(&mut self, who: ParticipantId, gain: f32) {
        let g = if gain.is_finite() {
            gain.clamp(0.0, consts::MAX_PARTICIPANT_GAIN)
        } else {
            1.0
        };
        self.gains.insert(who, g);
        if let Some(e) = self.entries.get_mut(&who) {
            e.gain_target = g;
        }
    }

    pub fn gain(&self, who: ParticipantId) -> f32 {
        self.gains.get(&who).copied().unwrap_or(1.0)
    }

    pub fn set_deafened(&mut self, d: bool) {
        self.deafened = d;
    }

    pub fn set_master(&mut self, v: f32) {
        self.master = if v.is_finite() {
            v.clamp(0.0, 2.0)
        } else {
            1.0
        };
    }

    pub fn remove(&mut self, who: ParticipantId) {
        self.entries.remove(&who);
    }

    pub fn participants(&self) -> usize {
        self.entries.len()
    }

    pub fn push_packet(&mut self, pkt: &AudioPacket, arrival_us: i64) {
        if !self.entries.contains_key(&pkt.sender) {
            if self.entries.len() >= MAX_REMOTES {
                return;
            }
            let Ok(voice) = RemoteVoice::new(self.codec.as_ref()) else {
                return;
            };
            let g = self.gain(pkt.sender);
            self.entries.insert(
                pkt.sender,
                Entry {
                    voice,
                    gain_cur: g,
                    gain_target: g,
                    speaking: SpeakingTracker::new(),
                },
            );
        }
        if let Some(e) = self.entries.get_mut(&pkt.sender) {
            e.voice.push_packet(pkt, arrival_us);
        }
    }

    /// True when any remote is buffering or playing (the play-out loop sleeps otherwise).
    pub fn any_active(&self) -> bool {
        self.entries.values().any(|e| e.voice.is_active())
    }

    /// True while the play-out loop must keep mixing (talk spurt playing or indicator releasing).
    pub fn needs_tick(&self) -> bool {
        self.entries
            .values()
            .any(|e| e.voice.is_active() || e.speaking.speaking())
    }

    pub fn jitter_stats(&self, who: ParticipantId) -> Option<crate::jitter::JitterStats> {
        self.entries.get(&who).map(|e| e.voice.jitter_stats())
    }

    pub fn plc_frames(&self) -> u64 {
        self.entries.values().map(|e| e.voice.plc_frames()).sum()
    }

    pub fn max_target_ms(&self) -> f32 {
        self.entries
            .values()
            .map(|e| e.voice.jitter_stats().target_ms)
            .fold(0.0, f32::max)
    }

    /// Mix one 10 ms block into `out` (overwritten). Smoothed speaking changes are appended to
    /// `changes`.
    pub fn mix(
        &mut self,
        now_us: i64,
        out: &mut [f32; FRAME_10MS],
        changes: &mut Vec<(ParticipantId, bool)>,
    ) {
        out.fill(0.0);
        let mut tmp = [0.0f32; FRAME_10MS];
        let deaf = self.deafened;
        for (&who, e) in &mut self.entries {
            let raw = e.voice.tick(now_us, !deaf, &mut tmp);
            if let Some(s) = e.speaking.update(raw, 10) {
                changes.push((who, s));
            }
            let target = if deaf { 0.0 } else { e.gain_target };
            let (g0, g1) = (e.gain_cur, target);
            if g0 == 0.0 && g1 == 0.0 {
                // nothing audible
            } else {
                let step = (g1 - g0) / FRAME_10MS as f32;
                for (i, (o, s)) in out.iter_mut().zip(&tmp).enumerate() {
                    *o += s * (g0 + step * i as f32);
                }
            }
            e.gain_cur = g1;
        }
        let (m0, m1) = (self.master_cur, self.master);
        let step = (m1 - m0) / FRAME_10MS as f32;
        for (i, o) in out.iter_mut().enumerate() {
            *o = soft_limit(*o * (m0 + step * i as f32));
        }
        self.master_cur = m1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::RopusCodec;
    use crate::remote::tests::goertzel;
    use kinora_core::rt::AudioFlags;
    use std::sync::Arc;

    fn stream(sender: u8, hz: f32, n: usize) -> Vec<AudioPacket> {
        let mut enc = RopusCodec.new_encoder(24_000).unwrap();
        (0..n)
            .map(|k| {
                let pcm: Vec<f32> = (0..960)
                    .map(|i| {
                        0.2 * (std::f32::consts::TAU * hz * (i + k * 960) as f32 / 48_000.0).sin()
                    })
                    .collect();
                let mut b = vec![0u8; 200];
                let l = enc.encode(&pcm, &mut b).unwrap();
                b.truncate(l);
                AudioPacket {
                    sender: ParticipantId(sender),
                    seq: k as u16,
                    ts_20ms: k as u32,
                    flags: AudioFlags {
                        vad: true,
                        dtx: false,
                        fec: true,
                    },
                    opus: b,
                }
            })
            .collect()
    }

    fn run(
        m: &mut Mixer,
        streams: &[Vec<AudioPacket>],
        ticks: i64,
        setup: impl Fn(&mut Mixer, i64),
    ) -> Vec<f32> {
        let mut all = Vec::new();
        let mut buf = [0.0f32; FRAME_10MS];
        let mut ch = Vec::new();
        for t in 0..ticks {
            let now = t * 10_000;
            setup(m, t);
            if now % 20_000 == 0 {
                for s in streams {
                    if let Some(p) = s.get((now / 20_000) as usize) {
                        m.push_packet(p, now);
                    }
                }
            }
            m.mix(now, &mut buf, &mut ch);
            all.extend_from_slice(&buf);
        }
        all
    }

    #[test]
    fn mixes_two_senders_and_gain_scales_each() {
        let mut m = Mixer::new(Arc::new(RopusCodec));
        m.set_gain(ParticipantId(2), 0.0);
        let out = run(
            &mut m,
            &[stream(1, 440.0, 100), stream(2, 880.0, 100)],
            300,
            |_, _| {},
        );
        let w = &out[48_000..96_000];
        assert!(goertzel(w, 440.0) > 0.08, "{}", goertzel(w, 440.0));
        assert!(goertzel(w, 880.0) < 0.01, "muted for me");
        let mut m = Mixer::new(Arc::new(RopusCodec));
        m.set_gain(ParticipantId(2), 2.0);
        let out = run(
            &mut m,
            &[stream(1, 440.0, 100), stream(2, 880.0, 100)],
            300,
            |_, _| {},
        );
        let w = &out[48_000..96_000];
        let (a, b) = (goertzel(w, 440.0), goertzel(w, 880.0));
        assert!(b > a * 1.3 && b < a * 3.0, "{a} {b}");
    }

    #[test]
    fn gain_is_clamped_and_deafen_silences() {
        let mut m = Mixer::new(Arc::new(RopusCodec));
        m.set_gain(ParticipantId(1), 9.0);
        assert_eq!(m.gain(ParticipantId(1)), consts::MAX_PARTICIPANT_GAIN);
        m.set_gain(ParticipantId(1), f32::NAN);
        assert_eq!(m.gain(ParticipantId(1)), 1.0);
        let out = run(&mut m, &[stream(1, 440.0, 100)], 300, |m, t| {
            m.set_deafened(t >= 100);
        });
        assert!(
            out[(150 * 480)..].iter().all(|x| x.abs() < 1e-6),
            "deaf is silent"
        );
        assert!(out[..100 * 480].iter().any(|x| x.abs() > 0.05));
    }

    #[test]
    fn many_sources_never_exceed_full_scale() {
        let mut m = Mixer::new(Arc::new(RopusCodec));
        let streams: Vec<_> = (1..=7)
            .map(|i| stream(i, 200.0 + 100.0 * f32::from(i), 80))
            .collect();
        for i in 1..=7 {
            m.set_gain(ParticipantId(i), 2.0);
        }
        let out = run(&mut m, &streams, 250, |_, _| {});
        assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        assert!(out.iter().any(|x| x.abs() > 0.5));
        assert_eq!(m.participants(), 7);
    }

    #[test]
    fn speaking_events_follow_the_stream() {
        let mut m = Mixer::new(Arc::new(RopusCodec));
        let s = stream(3, 440.0, 50); // 1 s of speech
        let mut buf = [0.0f32; FRAME_10MS];
        let mut ch = Vec::new();
        for t in 0..300 {
            let now = t * 10_000;
            if now % 20_000 == 0
                && let Some(p) = s.get((now / 20_000) as usize)
            {
                m.push_packet(p, now);
            }
            m.mix(now, &mut buf, &mut ch);
        }
        assert_eq!(ch.first(), Some(&(ParticipantId(3), true)));
        assert_eq!(ch.last(), Some(&(ParticipantId(3), false)));
    }
}
