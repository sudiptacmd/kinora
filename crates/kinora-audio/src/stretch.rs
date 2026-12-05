//! Pitch-preserving time stretch (WSOLA) for playback speed 0.25x-4x.
//!
//! This runs on the **producer side** (decode/feeder thread), never in the cpal callback, so it
//! may allocate. Buffers are reserved up front and only grow if a caller pushes very large
//! chunks.
//!
//! Algorithm: waveform-similarity overlap-add with a Hann window at 50% overlap
//! (frame 40 ms, synthesis hop 20 ms). For every output hop the analysis frame is taken from
//! the input near the nominal position `k * hop * rate`; the exact position is searched
//! (+-8 ms) for the best cross-correlation with the natural continuation of the previous frame.
//! The search correlates all channels together and the *same* splice point is used for all channels, so
//! channels stay phase coherent (a stereo image never smears).
//!
//! * Rate changes are slewed by at most 15% per hop (about 0.45 s for 0.25x -> 4x), so a change
//!   while playing is always click-free.
//! * At exactly 1.0x the stretcher is a bit-exact pass-through with zero latency. Entering and
//!   leaving the bypass is a single cross-faded hop.
//! * Media-time accounting: every call to [`TimeStretcher::process`] returns a [`MediaSpan`], the
//!   range of *input* frames the produced output represents. The nominal analysis grid is exact,
//!   so the cumulative media position never drifts (the audible content is within +-8 ms).
//!   `span / output_frames` is the effective playback rate that the engine uses to keep the
//!   master clock in media time.

/// Slowest supported playback rate.
pub const MIN_RATE: f64 = 0.25;
/// Fastest supported playback rate.
pub const MAX_RATE: f64 = 4.0;
/// Largest relative rate change per synthesis hop.
const SLEW: f64 = 1.15;
const FRAME_S: f64 = 0.040;
const TOLERANCE_S: f64 = 0.008;

/// Range of input frames (counted from the last reset) represented by some produced output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaSpan {
    pub start: f64,
    pub end: f64,
}

impl MediaSpan {
    pub fn len(&self) -> f64 {
        self.end - self.start
    }
    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Bypass,
    Stretch,
}

/// Streaming multichannel WSOLA time stretcher. See the module docs.
#[derive(Debug)]
pub struct TimeStretcher {
    ch: usize,
    hs: usize,
    n: usize,
    delta: usize,
    window: Vec<f32>,
    /// Interleaved input retained for the search, covering `[in_start, in_start + len)`.
    inbuf: Vec<f32>,
    in_start: u64,
    /// Input frames received since reset.
    in_total: u64,
    /// Overlap-add accumulator (`n` frames, interleaved).
    ola: Vec<f32>,
    mode: Mode,
    /// Input frames delivered so far while in bypass.
    bypass_pos: u64,
    nominal: f64,
    /// Natural continuation of the previously placed frame (`None` before the first frame).
    prev_nat: Option<u64>,
    cur_rate: f64,
    target_rate: f64,
}

impl TimeStretcher {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let ch = usize::from(channels.max(1));
        let hs = (((f64::from(sample_rate) * FRAME_S) / 2.0).round() as usize).max(16);
        let n = hs * 2;
        let delta = ((f64::from(sample_rate) * TOLERANCE_S).round() as usize).max(4);
        let window = (0..n)
            .map(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()) as f32)
            .collect();
        let cap = (n + 2 * delta + 4 * hs) * 2;
        Self {
            ch,
            hs,
            n,
            delta,
            window,
            inbuf: Vec::with_capacity(cap * ch),
            in_start: 0,
            in_total: 0,
            ola: vec![0.0; n * ch],
            mode: Mode::Bypass,
            bypass_pos: 0,
            nominal: 0.0,
            prev_nat: None,
            cur_rate: 1.0,
            target_rate: 1.0,
        }
    }

    /// Request a playback rate (clamped to 0.25..=4). Takes effect gradually over the next hops.
    pub fn set_rate(&mut self, rate: f64) {
        if !rate.is_finite() {
            return;
        }
        let r = rate.clamp(MIN_RATE, MAX_RATE);
        self.target_rate = if (r - 1.0).abs() < 1e-6 { 1.0 } else { r };
    }

    pub fn target_rate(&self) -> f64 {
        self.target_rate
    }

    /// True while the stretcher is a pure pass-through.
    pub fn is_bypass(&self) -> bool {
        self.mode == Mode::Bypass
    }

    /// Worst-case extra delay (output frames) between pushing input and hearing it while
    /// stretching.
    pub fn latency_frames(&self) -> usize {
        self.n + self.delta
    }

    /// Drop all state (seek / track switch). Counters restart at zero; the rate target is kept
    /// and the current rate snaps to it, so no ramp follows a flush.
    pub fn reset(&mut self) {
        self.inbuf.clear();
        self.in_start = 0;
        self.in_total = 0;
        self.ola.fill(0.0);
        self.bypass_pos = 0;
        self.nominal = 0.0;
        self.prev_nat = None;
        self.cur_rate = self.target_rate;
        self.mode = if self.target_rate == 1.0 {
            Mode::Bypass
        } else {
            Mode::Stretch
        };
    }

    fn in_end(&self) -> u64 {
        self.in_start + (self.inbuf.len() / self.ch) as u64
    }

    /// Record passthrough frames when the caller can forward their samples directly.
    pub(crate) fn advance_bypass(&mut self, frames: u64) -> Option<MediaSpan> {
        if frames == 0 || self.mode != Mode::Bypass || self.target_rate != 1.0 {
            return None;
        }
        let start = self.bypass_pos as f64;
        self.bypass_pos += frames;
        self.in_total = self.bypass_pos;
        Some(MediaSpan {
            start,
            end: self.bypass_pos as f64,
        })
    }

    /// Feed interleaved input; append produced interleaved output to `out`. Returns the media
    /// span of the *new* output (`None` if nothing was produced). Non-finite samples are
    /// replaced by silence.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) -> Option<MediaSpan> {
        let ch = self.ch;
        let frames = input.len() / ch;
        if frames == 0 {
            return None;
        }
        let input = &input[..frames * ch];
        if let Some(span) = self.advance_bypass(frames as u64) {
            out.extend(input.iter().map(|&s| if s.is_finite() { s } else { 0.0 }));
            return Some(span);
        }
        if self.mode == Mode::Bypass {
            self.mode = Mode::Stretch;
            self.in_start = self.bypass_pos;
            self.in_total = self.bypass_pos;
            self.inbuf.clear();
            self.ola.fill(0.0);
            self.prev_nat = None;
            self.nominal = self.bypass_pos as f64;
            // The first frame has a flat start, so entering at the target rate is seamless.
            self.cur_rate = self.target_rate;
        }
        self.append(input);
        let mut span = None;
        while self.hop(out, &mut span, None) {}
        self.trim();
        span
    }

    /// End of stream: flush the remaining input through the stretcher. The stretcher is reset
    /// afterwards. Returns the media span of the tail.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Option<MediaSpan> {
        if self.mode != Mode::Stretch {
            self.reset();
            return None;
        }
        let real_end = self.in_total as f64;
        let mut span = None;
        if self.nominal < real_end {
            let pad = vec![0.0f32; (self.delta + self.n + 2) * self.ch];
            self.append(&pad);
            while self.hop(out, &mut span, Some(real_end)) {}
        }
        self.reset();
        span
    }

    fn append(&mut self, input: &[f32]) {
        let ch = self.ch;
        let frames = (input.len() / ch) as u64;
        // Frames the analysis grid jumps over (rates > 1) are never needed.
        let skip = self.in_start.saturating_sub(self.in_total).min(frames) as usize;
        self.in_total += frames;
        self.inbuf.extend(
            input[skip * ch..]
                .iter()
                .map(|&s| if s.is_finite() { s } else { 0.0 }),
        );
    }

    /// Drop input no longer reachable by the next search.
    fn trim(&mut self) {
        let center = self.nominal.round() as u64;
        let keep_from = match self.prev_nat {
            Some(p) => p.min(center.saturating_sub(self.delta as u64)),
            None => center,
        };
        if keep_from > self.in_start {
            let drop = ((keep_from - self.in_start) as usize).min(self.inbuf.len() / self.ch);
            self.inbuf.drain(..drop * self.ch);
            self.in_start = keep_from;
        }
    }

    /// Produce one synthesis hop. Returns `false` when more input is needed (or finished).
    fn hop(
        &mut self,
        out: &mut Vec<f32>,
        span: &mut Option<MediaSpan>,
        limit: Option<f64>,
    ) -> bool {
        if self.mode != Mode::Stretch {
            return false;
        }
        if limit.is_some_and(|l| self.nominal >= l) {
            return false;
        }
        let (hs, n, delta) = (self.hs, self.n as u64, self.delta as i64);
        let first = self.prev_nat.is_none();
        let target = self.target_rate;
        let mut cur = self.cur_rate;
        if cur < target {
            cur = (cur * SLEW).min(target);
        } else if cur > target {
            cur = (cur / SLEW).max(target);
        }
        let in_end = self.in_end();
        let to_bypass = limit.is_none() && target == 1.0 && cur == 1.0;
        let c = if to_bypass && first {
            // Nothing has been produced since entering stretch mode: pass straight through.
            self.cur_rate = cur;
            let from = self.in_start.max(self.nominal.round() as u64);
            self.enter_bypass(from, out, span);
            return false;
        } else if to_bypass {
            let p = self.prev_nat.unwrap_or(0);
            if p + n > in_end {
                return false;
            }
            p
        } else if first {
            let c0 = self.nominal.round() as u64;
            if c0 + n > in_end {
                return false;
            }
            c0
        } else {
            let center = self.nominal.round() as i64;
            if (center + delta) as u64 + n > in_end {
                return false;
            }
            self.search(center)
        };
        self.cur_rate = cur;
        self.place(c, first);

        let start = self.nominal;
        let end = if to_bypass {
            (c + hs as u64) as f64
        } else {
            start + hs as f64 * cur
        };
        let mut emit = hs;
        let mut last = false;
        let mut end_out = end;
        if let Some(l) = limit
            && end > l
        {
            let frac = ((l - start) / (end - start)).clamp(0.0, 1.0);
            emit = ((hs as f64 * frac).ceil() as usize).min(hs);
            end_out = l;
            last = true;
        }
        let ch = self.ch;
        out.extend(
            self.ola[..emit * ch]
                .iter()
                .map(|&x| if x.abs() < 1e-20 { 0.0 } else { x }),
        );
        self.ola.copy_within(hs * ch.., 0);
        let tail = (self.n - hs) * ch;
        self.ola[tail..].fill(0.0);
        let s = span.map_or(start, |s: MediaSpan| s.start);
        *span = Some(MediaSpan {
            start: s,
            end: end_out,
        });
        self.prev_nat = Some(c + hs as u64);
        self.nominal = end;

        if to_bypass {
            self.enter_bypass(c + hs as u64, out, span);
            return false;
        }
        !last
    }

    /// Switch to pass-through; frames from absolute position `from` on are copied unchanged.
    fn enter_bypass(&mut self, from: u64, out: &mut Vec<f32>, span: &mut Option<MediaSpan>) {
        let ch = self.ch;
        let off = (from.saturating_sub(self.in_start) as usize).min(self.inbuf.len() / ch);
        let start = (from.max(self.in_start)) as f64;
        out.extend_from_slice(&self.inbuf[off * ch..]);
        let end = self.in_end();
        if end as f64 > start {
            let s = span.map_or(start, |s: MediaSpan| s.start);
            *span = Some(MediaSpan {
                start: s,
                end: end as f64,
            });
        }
        self.bypass_pos = self.in_total;
        self.mode = Mode::Bypass;
        self.inbuf.clear();
        self.in_start = self.bypass_pos;
        self.ola.fill(0.0);
        self.prev_nat = None;
        self.nominal = self.bypass_pos as f64;
    }

    /// Overlap-add the Hann-windowed frame at absolute input position `c`. The very first frame
    /// after a (re)start has a flat first half so the stream does not fade in.
    fn place(&mut self, c: u64, first: bool) {
        let ch = self.ch;
        let off = (c - self.in_start) as usize;
        let src = &self.inbuf[off * ch..(off + self.n) * ch];
        let hs = self.hs;
        for (i, (dst, s)) in self
            .ola
            .chunks_exact_mut(ch)
            .zip(src.chunks_exact(ch))
            .enumerate()
        {
            let w = if first && i < hs { 1.0 } else { self.window[i] };
            for (d, x) in dst.iter_mut().zip(s) {
                *d += x * w;
            }
        }
    }

    /// Normalised cross-correlation (independent of the stride) of the candidate at `c` against
    /// the reference, summed over all channels (so anti-phase channels cannot cancel out) on
    /// every `stride`-th frame.
    fn score(&self, c: i64, refseg: &[f32], stride: usize) -> f32 {
        let ch = self.ch;
        let off = (c - self.in_start as i64) as usize;
        let cand = &self.inbuf[off * ch..(off + self.hs) * ch];
        let (mut dot, mut e, mut er) = (0.0f32, 0.0f32, 0.0f32);
        for (a, b) in refseg
            .chunks_exact(ch * stride)
            .zip(cand.chunks_exact(ch * stride))
        {
            for (x, y) in a[..ch].iter().zip(&b[..ch]) {
                dot += x * y;
                e += y * y;
                er += x * x;
            }
        }
        dot / (e * er + 1e-9).sqrt()
    }

    /// Best analysis position within `center +- delta` for the natural continuation of the
    /// previous frame. Coarse pass (lag step 4, frame stride 4) then a fine pass (+-3, stride 2).
    fn search(&self, center: i64) -> u64 {
        let in_start = self.in_start as i64;
        let max_c = self.in_end() as i64 - self.n as i64;
        let lo = (center - self.delta as i64).max(in_start).max(0);
        let hi = (center + self.delta as i64).min(max_c);
        if hi <= lo {
            return lo.min(hi).max(in_start) as u64;
        }
        let Some(p) = self.prev_nat else {
            return center as u64;
        };
        let r0 = (p as i64 - in_start) as usize;
        let refseg = &self.inbuf[r0 * self.ch..(r0 + self.hs) * self.ch];
        let mid = center.clamp(lo, hi);
        let mut best = mid;
        let mut best_score = self.score(mid, refseg, 4);
        let mut c = lo;
        while c <= hi {
            let s = self.score(c, refseg, 4);
            if s > best_score {
                best_score = s;
                best = c;
            }
            c += 4;
        }
        let coarse = best;
        let mut best_score = self.score(coarse, refseg, 2);
        for c in (coarse - 3).max(lo)..=(coarse + 3).min(hi) {
            if c == coarse {
                continue;
            }
            let s = self.score(c, refseg, 2);
            if s > best_score {
                best_score = s;
                best = c;
            }
        }
        best as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(freq: f64, secs: f64, amp: f32, ch: usize) -> Vec<f32> {
        let frames = (secs * f64::from(SR)) as usize;
        let mut v = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let s = (amp as f64 * (std::f64::consts::TAU * freq * i as f64 / f64::from(SR)).sin())
                as f32;
            for c in 0..ch {
                v.push(if c % 2 == 0 { s } else { -s });
            }
        }
        v
    }

    fn run(
        st: &mut TimeStretcher,
        input: &[f32],
        chunk_frames: usize,
    ) -> (Vec<f32>, Vec<MediaSpan>) {
        let ch = st.ch;
        let mut out = Vec::new();
        let mut spans = Vec::new();
        for c in input.chunks(chunk_frames * ch) {
            let before = out.len();
            if let Some(s) = st.process(c, &mut out) {
                assert!(out.len() > before);
                spans.push(s);
            }
        }
        let before = out.len();
        if let Some(s) = st.finish(&mut out) {
            assert!(out.len() > before);
            spans.push(s);
        }
        (out, spans)
    }

    /// Frequency from positive-going zero crossings in the middle of channel 0.
    fn est_freq(out: &[f32], ch: usize) -> f64 {
        let frames = out.len() / ch;
        let (a, b) = (frames / 5, frames * 4 / 5);
        let mut crossings = Vec::new();
        for i in a + 1..b {
            let (p, q) = (out[(i - 1) * ch], out[i * ch]);
            if p < 0.0 && q >= 0.0 {
                crossings.push(i as f64 - 1.0 + f64::from(-p / (q - p)));
            }
        }
        assert!(crossings.len() > 10);
        (crossings.len() - 1) as f64 * f64::from(SR) / (crossings.last().unwrap() - crossings[0])
    }

    #[test]
    fn bypass_is_bit_exact() {
        let mut st = TimeStretcher::new(SR, 2);
        st.set_rate(1.0);
        let input: Vec<f32> = (0..2 * 20_000)
            .map(|i| ((i * 7919 % 2003) as f32 / 1001.5) - 1.0)
            .collect();
        let mut out = Vec::new();
        for c in input.chunks(2 * 777) {
            st.process(c, &mut out).unwrap();
        }
        assert!(st.is_bypass());
        assert_eq!(out.len(), input.len());
        assert!(
            out.iter()
                .zip(&input)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert!(st.finish(&mut out).is_none());
    }

    #[test]
    fn duration_and_pitch_across_rates() {
        for ch in [1usize, 2] {
            for &rate in &[0.25, 0.5, 0.75, 1.25, 1.5, 2.0, 3.0, 4.0] {
                let mut st = TimeStretcher::new(SR, ch as u16);
                st.set_rate(rate);
                let input = sine(440.0, 4.0, 0.5, ch);
                let (out, spans) = run(&mut st, &input, 1000);
                let in_frames = (input.len() / ch) as f64;
                let out_frames = (out.len() / ch) as f64;
                let want = in_frames / rate;
                assert!(
                    (out_frames - want).abs() / want < 0.01,
                    "ch {ch} rate {rate}: out {out_frames} want {want}"
                );
                let f = est_freq(&out, ch);
                assert!((f - 440.0).abs() / 440.0 < 0.02, "rate {rate}: freq {f}");
                assert!(out.iter().all(|x| x.is_finite() && !x.is_subnormal()));
                assert!(out.iter().all(|x| x.abs() <= 0.56), "overshoot at {rate}");
                // Spans are contiguous and cover the whole input.
                for w in spans.windows(2) {
                    assert!(
                        (w[1].start - w[0].end).abs() < 1e-6,
                        "gap {:?} {:?}",
                        w[0],
                        w[1]
                    );
                }
                assert_eq!(spans[0].start, 0.0);
                assert!((spans.last().unwrap().end - in_frames).abs() < 1.0);
                // Level is preserved (sine rms = 0.5 / sqrt 2).
                let mid = &out[out.len() / 4..out.len() * 3 / 4];
                let rms =
                    (mid.iter().map(|x| f64::from(x * x)).sum::<f64>() / mid.len() as f64).sqrt();
                assert!((rms - 0.3536).abs() < 0.03, "rate {rate}: rms {rms}");
            }
        }
    }

    #[test]
    fn channels_share_splice_points() {
        // R = 0.5 * L in the input must give R = 0.5 * L bit-exactly in the output (power-of-two
        // scaling commutes with the windowed sum), i.e. both channels use identical splices.
        let mut st = TimeStretcher::new(SR, 2);
        st.set_rate(1.7);
        let mut mono = sine(330.0, 1.0, 0.4, 1);
        let noise = sine(1234.5, 1.0, 0.1, 1);
        for (a, b) in mono.iter_mut().zip(&noise) {
            *a += b;
        }
        let input: Vec<f32> = mono.iter().flat_map(|&x| [x, 0.5 * x]).collect();
        let (out, _) = run(&mut st, &input, 480);
        assert!(out.len() > 20_000);
        assert!(out.chunks(2).all(|f| f[1] == 0.5 * f[0]));
    }

    #[test]
    fn rate_changes_are_click_free() {
        let mut st = TimeStretcher::new(SR, 1);
        let input = sine(220.0, 6.0, 0.5, 1);
        let mut out = Vec::new();
        let plan = [1.0, 2.0, 0.5, 4.0, 0.25, 1.0, 1.0];
        let per = input.len() / plan.len();
        let mut spans = Vec::new();
        for (i, &r) in plan.iter().enumerate() {
            st.set_rate(r);
            for c in input[i * per..((i + 1) * per).min(input.len())].chunks(512) {
                if let Some(s) = st.process(c, &mut out) {
                    spans.push(s);
                }
            }
        }
        assert!(out.iter().all(|x| x.is_finite() && !x.is_subnormal()));
        // Max sample step of a 220 Hz / 0.5 sine is ~0.014; allow generous slack, but a click
        // (phase jump) would show a step of >0.3.
        let max_step = out
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step < 0.12, "max step {max_step}");
        // No dropouts: every 20 ms window keeps most of the amplitude.
        for w in out[2000..out.len() - 2000].chunks(960) {
            let peak = w.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            assert!(peak > 0.35, "dropout, peak {peak}");
        }
        for w in spans.windows(2) {
            assert!(
                (w[1].start - w[0].end).abs() < 1.0,
                "span gap {:?} {:?}",
                w[0],
                w[1]
            );
        }
    }

    #[test]
    fn returns_to_bit_exact_bypass_after_stretching() {
        let mut st = TimeStretcher::new(SR, 2);
        st.set_rate(2.0);
        let input = sine(500.0, 3.0, 0.5, 2);
        let mut out = Vec::new();
        let half = input.len() / 2;
        for c in input[..half].chunks(960) {
            st.process(c, &mut out);
        }
        assert!(!st.is_bypass());
        st.set_rate(1.0);
        let mut settled_at = None;
        for (i, c) in input[half..].chunks(960).enumerate() {
            let before = out.len();
            st.process(c, &mut out);
            if st.is_bypass() && settled_at.is_none() {
                settled_at = Some((i, before));
            }
        }
        let (i, _) = settled_at.expect("must reach bypass");
        assert!(i < 40, "bypass reached after {i} chunks");
        // Last chunk in pass-through is an exact copy.
        let tail = &input[input.len() - 1920..];
        assert!(out.ends_with(tail));
        let left: Vec<f32> = out.chunks(2).map(|f| f[0]).collect();
        let max_step = left
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step < 0.12, "max step {max_step}");
    }

    #[test]
    fn handles_silence_nan_and_tiny_input() {
        let mut st = TimeStretcher::new(SR, 2);
        st.set_rate(0.5);
        let mut input = vec![0.0f32; 2 * 10_000];
        input[100] = f32::NAN;
        input[101] = f32::INFINITY;
        let (out, _) = run(&mut st, &input, 3);
        assert!(out.iter().all(|x| *x == 0.0));
        st.set_rate(3.0);
        let mut o = Vec::new();
        assert!(st.process(&[], &mut o).is_none());
        assert!(st.process(&[0.1, 0.1], &mut o).is_none());
        assert!(st.finish(&mut o).is_some() || o.is_empty());
    }

    #[test]
    fn reset_restarts_cleanly() {
        let mut st = TimeStretcher::new(SR, 1);
        st.set_rate(1.5);
        let input = sine(300.0, 1.0, 0.5, 1);
        let mut out = Vec::new();
        st.process(&input[..20_000], &mut out);
        st.reset();
        out.clear();
        let s = st.process(&input[..20_000], &mut out).unwrap();
        assert_eq!(s.start, 0.0);
        assert!(
            (out[0] - input[0]).abs() < 1e-6,
            "no fade-in artefact after reset"
        );
    }

    #[test]
    fn rate_is_clamped() {
        let mut st = TimeStretcher::new(SR, 1);
        st.set_rate(100.0);
        assert_eq!(st.target_rate(), MAX_RATE);
        st.set_rate(0.0);
        assert_eq!(st.target_rate(), MIN_RATE);
        st.set_rate(f64::NAN);
        assert_eq!(st.target_rate(), MIN_RATE);
        st.set_rate(1.0000000001);
        assert_eq!(st.target_rate(), 1.0);
    }
}
