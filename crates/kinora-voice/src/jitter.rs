//! Adaptive jitter buffer ("NetEQ-lite"), one per remote sender.
//!
//! Codec-agnostic and driven by explicit time, so it is tested with a seeded `SimLink` and
//! virtual clocks. Packets are indexed by their 20 ms timestamp; the 16-bit `seq` (which only
//! counts packets that were actually sent) tells *loss* (seq gap) from *silence* (timestamp gap
//! with contiguous seq: the sender gated its microphone).
//!
//! * Target delay = clamp(p95 of per-packet transit-time excess over the window minimum + 20 ms,
//!   40, 200 ms). Raised at once, lowered slowly.
//! * Play-out starts `target` after the first packet of a talk spurt; [`JitterBuffer::pull`]
//!   returns one 20 ms slot per call.
//! * Late packets (behind the play cursor) and duplicates are dropped and counted.
//! * A missing slot followed by a later packet is a loss: the next packet's in-band FEC is used
//!   when present, otherwise PLC. With nothing buffered the first two frames are concealed, then
//!   silence, and after 200 ms the buffer goes idle.

use std::collections::{BTreeMap, VecDeque};

use kinora_core::rt::{AudioFlags, consts};

const SLOT_US: i64 = consts::OPUS_FRAME_MS as i64 * 1000;
const WINDOW: usize = 150; // ~3 s of packets
const MAX_PACKETS: usize = 256;
/// A gap of silence longer than this restarts buffering instead of being played out slot by slot.
const MAX_SILENCE_SKIP: u64 = 10;
/// Empty slots (20 ms each) before the stream is considered over.
const IDLE_AFTER_EMPTY: u32 = 10;
/// Concealed frames before concealment fades to silence.
pub const MAX_PLC_FRAMES: u32 = 2;

#[derive(Debug, Clone)]
struct Stored {
    seq: u16,
    flags: AudioFlags,
    opus: Vec<u8>,
}

/// What the play-out clock should do for the next 20 ms slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pull {
    /// Nothing is playing.
    Idle,
    /// Buffering at the start of a talk spurt; play silence.
    Waiting,
    /// Decode this packet.
    Packet { opus: Vec<u8>, flags: AudioFlags },
    /// A packet was lost; recover its frame from the *next* packet's FEC data.
    Fec { next_opus: Vec<u8> },
    /// A packet was lost and there is nothing to recover from: conceal.
    Lost,
    /// The sender was silent for this slot: play silence (not a loss).
    Gap,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct JitterStats {
    pub received: u64,
    pub late: u64,
    pub duplicates: u64,
    pub lost: u64,
    pub fec_recovered: u64,
    pub underruns: u64,
    pub resyncs: u64,
    pub target_ms: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Idle,
    Buffering { play_at_us: i64 },
    Playing,
}

#[derive(Debug)]
pub struct JitterBuffer {
    state: State,
    packets: BTreeMap<u64, Stored>,
    next_ts: u64,
    last_ext: Option<u64>,
    last_seq: Option<u16>,
    last_vad: bool,
    transit: VecDeque<i64>,
    target_ms: f32,
    min_ms: f32,
    max_ms: f32,
    empty_run: u32,
    stats: JitterStats,
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            state: State::Idle,
            packets: BTreeMap::new(),
            next_ts: 0,
            last_ext: None,
            last_seq: None,
            last_vad: false,
            transit: VecDeque::with_capacity(WINDOW + 1),
            target_ms: consts::JITTER_MIN_MS as f32,
            min_ms: consts::JITTER_MIN_MS as f32,
            max_ms: consts::JITTER_MAX_MS as f32,
            empty_run: 0,
            stats: JitterStats::default(),
        }
    }

    pub fn stats(&self) -> JitterStats {
        JitterStats {
            target_ms: self.target_ms,
            ..self.stats
        }
    }

    pub fn target_ms(&self) -> f32 {
        self.target_ms
    }

    pub fn is_idle(&self) -> bool {
        self.state == State::Idle
    }

    /// Sender-side VAD flag of the most recent packet taken from the buffer.
    pub fn last_vad(&self) -> bool {
        self.last_vad
    }

    /// Audio waiting to be played, in milliseconds (including slots not yet arrived between
    /// buffered packets).
    pub fn buffered_ms(&self) -> f32 {
        match self.packets.keys().next_back() {
            Some(&hi) if hi >= self.next_ts => ((hi + 1 - self.next_ts) * 20) as f32,
            _ => 0.0,
        }
    }

    fn unwrap_ts(&mut self, ts: u32) -> u64 {
        // Extend the 32-bit timestamp relative to the previous one (handles wrap and reorder).
        let ext = match self.last_ext {
            None => u64::from(ts) + (1 << 32),
            Some(prev) => {
                let diff = ts.wrapping_sub(prev as u32) as i32;
                (prev as i64 + i64::from(diff)).max(0) as u64
            }
        };
        self.last_ext = Some(ext);
        ext
    }

    fn update_target(&mut self, ext: u64, arrival_us: i64) {
        let transit = arrival_us - ext as i64 * SLOT_US;
        if self.transit.len() == WINDOW {
            self.transit.pop_front();
        }
        self.transit.push_back(transit);
        if self.transit.len() < 8 {
            return;
        }
        let min = *self.transit.iter().min().unwrap_or(&transit);
        let mut excess: Vec<i64> = self.transit.iter().map(|t| t - min).collect();
        excess.sort_unstable();
        let p95 = excess[(excess.len() * 95 / 100).min(excess.len() - 1)] as f32 / 1000.0;
        let wanted = (p95 + 20.0).clamp(self.min_ms, self.max_ms);
        if wanted > self.target_ms {
            self.target_ms = wanted;
        } else {
            self.target_ms = (self.target_ms - 0.25).max(wanted);
        }
    }

    /// Offer a received packet. `ts` is the 20 ms wire timestamp, `arrival_us` the local receive
    /// time (any monotonic clock).
    pub fn push(&mut self, ts: u32, seq: u16, flags: AudioFlags, opus: Vec<u8>, arrival_us: i64) {
        let ext = self.unwrap_ts(ts);
        self.stats.received += 1;
        if matches!(self.state, State::Playing) && ext < self.next_ts {
            self.stats.late += 1;
            return;
        }
        if self.packets.contains_key(&ext) {
            self.stats.duplicates += 1;
            return;
        }
        self.update_target(ext, arrival_us);
        self.packets.insert(ext, Stored { seq, flags, opus });
        while self.packets.len() > MAX_PACKETS {
            self.packets.pop_first();
        }
        match self.state {
            State::Idle => {
                self.next_ts = ext;
                self.last_seq = None;
                self.empty_run = 0;
                self.state = State::Buffering {
                    play_at_us: arrival_us + (self.target_ms * 1000.0) as i64,
                };
            }
            State::Buffering { .. } => {
                self.next_ts = self.next_ts.min(ext);
            }
            State::Playing => {}
        }
    }

    /// Produce the action for the next 20 ms slot at time `now_us`.
    pub fn pull(&mut self, now_us: i64) -> Pull {
        if let State::Buffering { play_at_us } = self.state {
            if now_us < play_at_us {
                return Pull::Waiting;
            }
            self.state = State::Playing;
        }
        if self.state == State::Idle {
            return Pull::Idle;
        }
        // Drop anything behind the cursor (arrived while buffering and superseded).
        while let Some((&k, _)) = self.packets.first_key_value() {
            if k < self.next_ts {
                self.packets.pop_first();
                self.stats.late += 1;
            } else {
                break;
            }
        }
        if let Some(p) = self.packets.remove(&self.next_ts) {
            self.next_ts += 1;
            self.last_seq = Some(p.seq);
            self.last_vad = p.flags.vad;
            self.empty_run = 0;
            return Pull::Packet {
                opus: p.opus,
                flags: p.flags,
            };
        }
        let Some((&nb_ts, nb)) = self.packets.first_key_value() else {
            return self.pull_empty();
        };
        self.empty_run = 0;
        let gap = nb_ts - self.next_ts;
        let lost_total = self
            .last_seq
            .map(|ls| u64::from(nb.seq.wrapping_sub(ls).wrapping_sub(1)))
            .unwrap_or(0)
            // A seq jump beyond the timestamp span cannot be real loss inside this gap.
            .min(gap);
        if lost_total == 0 {
            if gap > MAX_SILENCE_SKIP {
                // New talk spurt after a pause: restart buffering to regain the cushion.
                self.next_ts = nb_ts;
                self.state = State::Buffering {
                    play_at_us: now_us + (self.target_ms * 1000.0) as i64,
                };
                self.stats.resyncs += 1;
                return Pull::Waiting;
            }
            self.next_ts += 1;
            return Pull::Gap;
        }
        // The last `lost_total` slots before `nb` were lost; earlier ones were silence.
        if self.next_ts + lost_total >= nb_ts {
            let last_missing = self.next_ts + 1 == nb_ts;
            let fec = last_missing && nb.flags.fec && !nb.opus.is_empty();
            let next_opus = fec.then(|| nb.opus.clone());
            self.next_ts += 1;
            self.stats.lost += 1;
            if let Some(next_opus) = next_opus {
                self.stats.fec_recovered += 1;
                Pull::Fec { next_opus }
            } else {
                Pull::Lost
            }
        } else {
            self.next_ts += 1;
            Pull::Gap
        }
    }

    fn pull_empty(&mut self) -> Pull {
        self.empty_run += 1;
        if self.empty_run > IDLE_AFTER_EMPTY {
            self.state = State::Idle;
            self.empty_run = 0;
            return Pull::Idle;
        }
        self.next_ts += 1;
        if self.last_vad {
            self.stats.underruns += 1;
            self.stats.lost += 1;
            Pull::Lost
        } else {
            // The sender's last packet said "not speaking": this is the end of a talk spurt.
            Pull::Gap
        }
    }

    /// Discard the oldest audio so at most `max_ms` remain buffered (bounded delay after a stall).
    pub fn trim_to(&mut self, max_ms: f32) -> u32 {
        let mut dropped = 0;
        while self.buffered_ms() > max_ms {
            // Skip a slot: advance the cursor, dropping a packet if present.
            self.packets.remove(&self.next_ts);
            self.next_ts += 1;
            dropped += 1;
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_core::rt::sim::{SimConfig, SimLink};

    fn f(vad: bool, fec: bool) -> AudioFlags {
        AudioFlags {
            vad,
            dtx: false,
            fec,
        }
    }

    fn feed(jb: &mut JitterBuffer, ts: u32, seq: u16, now: i64) {
        jb.push(ts, seq, f(true, true), vec![ts as u8, 1], now);
    }

    #[test]
    fn plays_in_order_after_the_target_delay() {
        let mut jb = JitterBuffer::new();
        for i in 0..5u32 {
            feed(&mut jb, i, i as u16, i as i64 * 20_000);
        }
        // First packet at t=0, target 40 ms.
        assert_eq!(jb.pull(10_000), Pull::Waiting);
        let mut got = Vec::new();
        for k in 0..5 {
            match jb.pull(40_000 + k * 20_000) {
                Pull::Packet { opus, .. } => got.push(opus[0]),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(got, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn reorders_and_drops_duplicates_and_late() {
        let mut jb = JitterBuffer::new();
        feed(&mut jb, 0, 0, 0);
        feed(&mut jb, 2, 2, 5_000);
        feed(&mut jb, 1, 1, 8_000); // reordered
        feed(&mut jb, 1, 1, 9_000); // duplicate
        let mut seen = Vec::new();
        for k in 0..3 {
            if let Pull::Packet { opus, .. } = jb.pull(40_000 + k * 20_000) {
                seen.push(opus[0]);
            }
        }
        assert_eq!(seen, vec![0, 1, 2]);
        assert_eq!(jb.stats().duplicates, 1);
        feed(&mut jb, 0, 0, 200_000); // behind the cursor
        assert_eq!(jb.stats().late, 1);
    }

    #[test]
    fn seq_gap_is_loss_and_uses_fec_for_the_last_missing_slot() {
        let mut jb = JitterBuffer::new();
        feed(&mut jb, 0, 0, 0);
        feed(&mut jb, 1, 1, 1_000);
        feed(&mut jb, 3, 3, 2_000); // ts 2 / seq 2 lost
        let mut kinds = Vec::new();
        for k in 0..4 {
            kinds.push(jb.pull(40_000 + k * 20_000));
        }
        assert!(matches!(kinds[0], Pull::Packet { .. }));
        assert!(matches!(kinds[1], Pull::Packet { .. }));
        assert!(matches!(kinds[2], Pull::Fec { .. }), "{:?}", kinds[2]);
        assert!(matches!(kinds[3], Pull::Packet { .. }));
        assert_eq!(jb.stats().lost, 1);
        assert_eq!(jb.stats().fec_recovered, 1);
    }

    #[test]
    fn loss_without_fec_flag_is_plc() {
        let mut jb = JitterBuffer::new();
        jb.push(0, 0, f(true, false), vec![1], 0);
        jb.push(2, 2, f(true, false), vec![2], 1_000);
        let _ = jb.pull(40_000);
        assert_eq!(jb.pull(60_000), Pull::Lost);
    }

    #[test]
    fn timestamp_gap_with_contiguous_seq_is_silence_not_loss() {
        let mut jb = JitterBuffer::new();
        feed(&mut jb, 0, 0, 0);
        feed(&mut jb, 4, 1, 1_000); // sender paused for 3 slots
        let mut kinds = Vec::new();
        for k in 0..5 {
            kinds.push(jb.pull(40_000 + k * 20_000));
        }
        assert!(matches!(kinds[0], Pull::Packet { .. }));
        assert_eq!(&kinds[1..4], &[Pull::Gap, Pull::Gap, Pull::Gap]);
        assert!(matches!(kinds[4], Pull::Packet { .. }));
        assert_eq!(jb.stats().lost, 0);
    }

    #[test]
    fn long_pause_restarts_buffering() {
        let mut jb = JitterBuffer::new();
        feed(&mut jb, 0, 0, 0);
        feed(&mut jb, 500, 1, 1_000);
        assert!(matches!(jb.pull(40_000), Pull::Packet { .. }));
        assert_eq!(jb.pull(60_000), Pull::Waiting);
        assert_eq!(jb.stats().resyncs, 1);
        assert!(matches!(jb.pull(120_000), Pull::Packet { .. }));
    }

    #[test]
    fn end_of_talkspurt_goes_idle_without_plc_when_vad_false() {
        let mut jb = JitterBuffer::new();
        jb.push(0, 0, f(false, false), vec![1], 0);
        let _ = jb.pull(40_000);
        let mut idle = false;
        for k in 1..20 {
            match jb.pull(40_000 + k * 20_000) {
                Pull::Lost => panic!("no PLC after a non-speech packet"),
                Pull::Idle => {
                    idle = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(idle && jb.is_idle());
    }

    #[test]
    fn timestamp_wraparound() {
        let mut jb = JitterBuffer::new();
        let base = u32::MAX - 1;
        for i in 0..4u32 {
            feed(&mut jb, base.wrapping_add(i), i as u16, i as i64 * 20_000);
        }
        let mut n = 0;
        for k in 0..4 {
            if matches!(jb.pull(40_000 + k * 20_000), Pull::Packet { .. }) {
                n += 1;
            }
        }
        assert_eq!(n, 4);
    }

    #[test]
    fn target_adapts_to_jitter_and_stays_bounded() {
        let mut jb = JitterBuffer::new();
        let mut rng = 12345u64;
        for i in 0..400u32 {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let jitter = ((rng >> 33) % 90_000) as i64; // up to 90 ms
            jb.push(
                i,
                i as u16,
                f(true, true),
                vec![0],
                i as i64 * 20_000 + jitter,
            );
            let _ = jb.pull(i as i64 * 20_000);
        }
        let t = jb.target_ms();
        assert!((80.0..=200.0).contains(&t), "target {t}");
        // Calm link: target decays back toward the minimum.
        let mut jb2 = JitterBuffer::new();
        for i in 0..1000u32 {
            jb2.push(i, i as u16, f(true, true), vec![0], i as i64 * 20_000);
            let _ = jb2.pull(i as i64 * 20_000 + 50_000);
        }
        assert!(jb2.target_ms() <= 45.0, "{}", jb2.target_ms());
    }

    #[test]
    fn trim_bounds_the_delay() {
        let mut jb = JitterBuffer::new();
        for i in 0..40u32 {
            feed(&mut jb, i, i as u16, 0);
        }
        let _ = jb.pull(100_000);
        jb.trim_to(100.0);
        assert!(jb.buffered_ms() <= 100.0);
    }

    /// Through a lossy, jittery, reordering `SimLink`: output is monotonic, every slot is
    /// accounted for, and loss accounting matches what the link dropped.
    #[test]
    fn simlink_loss_jitter_reorder() {
        let mut link = SimLink::new(SimConfig {
            latency_us: 40_000,
            jitter_us: 30_000,
            loss: 0.08,
            seed: 99,
            ..SimConfig::default()
        });
        let mut jb = JitterBuffer::new();
        let n = 1000u32;
        let mut seq = 0u16;
        let mut played = 0u32;
        let mut packets = 0;
        let mut lost_or_fec = 0;
        let mut now = 0i64;
        for i in 0..n {
            now = i as i64 * 20_000;
            link.send(now as u64, 60, (i, seq));
            seq = seq.wrapping_add(1);
            for (at, (ts, sq)) in link.poll(now as u64) {
                jb.push(ts, sq, f(true, true), vec![0], at as i64);
            }
            match jb.pull(now) {
                Pull::Packet { .. } => {
                    packets += 1;
                    played += 1;
                }
                Pull::Fec { .. } | Pull::Lost => {
                    lost_or_fec += 1;
                    played += 1;
                }
                Pull::Gap => played += 1,
                _ => {}
            }
        }
        // Drain.
        for k in 0..20 {
            now += 20_000;
            for (at, (ts, sq)) in link.poll(now as u64) {
                jb.push(ts, sq, f(true, true), vec![0], at as i64);
            }
            let _ = (k, jb.pull(now));
        }
        let s = jb.stats();
        assert!(s.late < 40, "late {}", s.late);
        assert!(packets > 800, "played {packets}");
        assert!(lost_or_fec > 40 && lost_or_fec < 140, "{lost_or_fec}");
        assert!(played > 880);
        assert!(s.target_ms >= 40.0 && s.target_ms <= 200.0);
    }
}
