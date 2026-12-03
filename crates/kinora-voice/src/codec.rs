//! Opus behind a trait (`VoiceCodec`), so the pure-Rust `ropus` can be swapped (`opus-rs`, or a
//! libopus cargo feature later) without touching the pipeline.

use std::fmt;

use kinora_core::rt::consts;
use ropus::{Application, Bitrate, Channels, DecodeMode, Decoder, Encoder, InbandFec, Signal};

use crate::FRAME_20MS;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("opus: {0}")]
pub struct CodecError(pub String);

/// Encodes 20 ms mono 48 kHz frames.
pub trait FrameEncoder: Send + fmt::Debug {
    /// Encode exactly [`FRAME_20MS`] samples; returns the packet length written to `out`.
    fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, CodecError>;
    fn set_bitrate(&mut self, bps: u32);
    /// Expected loss, 0..=100, steers the amount of in-band FEC.
    fn set_packet_loss_perc(&mut self, pct: u8);
    /// Discontinuous transmission. On by default; tonal test signals look like non-speech to it
    /// and are muted after a while, so fake microphones turn it off.
    fn set_dtx(&mut self, on: bool);
    /// True when the encoder produces in-band FEC for the previous frame.
    fn fec_enabled(&self) -> bool;
}

/// Decodes to 20 ms mono 48 kHz frames.
pub trait FrameDecoder: Send + fmt::Debug {
    fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, CodecError>;
    /// Recover the frame *before* `next_packet` from its in-band FEC data (falls back to PLC when
    /// the packet carries none).
    fn decode_fec(&mut self, next_packet: &[u8], out: &mut [f32]) -> Result<usize, CodecError>;
    /// Packet-loss concealment: synthesise one frame.
    fn conceal(&mut self, out: &mut [f32]) -> Result<usize, CodecError>;
}

pub trait VoiceCodec: Send + Sync + fmt::Debug {
    fn new_encoder(&self, bitrate_bps: u32) -> Result<Box<dyn FrameEncoder>, CodecError>;
    fn new_decoder(&self) -> Result<Box<dyn FrameDecoder>, CodecError>;
}

/// Pure-Rust Opus (`ropus`): VOIP, mono, VBR, in-band FEC, DTX, complexity 5.
#[derive(Debug, Default, Clone, Copy)]
pub struct RopusCodec;

struct RopusEncoder {
    inner: Encoder,
}

impl fmt::Debug for RopusEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RopusEncoder").finish_non_exhaustive()
    }
}

struct RopusDecoder {
    inner: Decoder,
}

impl fmt::Debug for RopusDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RopusDecoder").finish_non_exhaustive()
    }
}

fn err<E: fmt::Display>(e: E) -> CodecError {
    CodecError(e.to_string())
}

impl FrameEncoder for RopusEncoder {
    fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, CodecError> {
        if pcm.len() != FRAME_20MS {
            return Err(CodecError(format!("expected {FRAME_20MS} samples")));
        }
        self.inner.encode_float(pcm, out).map_err(err)
    }
    fn set_bitrate(&mut self, bps: u32) {
        let bps = bps.clamp(consts::VOICE_BITRATE_MIN_BPS, consts::VOICE_BITRATE_MAX_BPS);
        let _ = self.inner.set_bitrate(Bitrate::Bits(bps));
    }
    fn set_packet_loss_perc(&mut self, pct: u8) {
        let _ = self.inner.set_packet_loss_perc(pct.min(100));
    }
    fn set_dtx(&mut self, on: bool) {
        let _ = self.inner.set_dtx(on);
    }
    fn fec_enabled(&self) -> bool {
        self.inner.inband_fec() != InbandFec::Disabled
    }
}

impl FrameDecoder for RopusDecoder {
    fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, CodecError> {
        self.inner
            .decode_float(packet, out, DecodeMode::Normal)
            .map_err(err)
    }
    fn decode_fec(&mut self, next_packet: &[u8], out: &mut [f32]) -> Result<usize, CodecError> {
        self.inner
            .decode_float(next_packet, out, DecodeMode::Fec)
            .map_err(err)
    }
    fn conceal(&mut self, out: &mut [f32]) -> Result<usize, CodecError> {
        self.inner
            .decode_float(&[], out, DecodeMode::Normal)
            .map_err(err)
    }
}

impl VoiceCodec for RopusCodec {
    fn new_encoder(&self, bitrate_bps: u32) -> Result<Box<dyn FrameEncoder>, CodecError> {
        let bps = bitrate_bps.clamp(consts::VOICE_BITRATE_MIN_BPS, consts::VOICE_BITRATE_MAX_BPS);
        let inner = Encoder::builder(consts::OPUS_SAMPLE_RATE, Channels::Mono, Application::Voip)
            .bitrate(Bitrate::Bits(bps))
            .complexity(5)
            .signal(Signal::Voice)
            .vbr(true)
            .inband_fec(InbandFec::Enabled)
            .packet_loss_perc(8)
            .dtx(true)
            .build()
            .map_err(err)?;
        Ok(Box::new(RopusEncoder { inner }))
    }

    fn new_decoder(&self) -> Result<Box<dyn FrameDecoder>, CodecError> {
        let inner = Decoder::new(consts::OPUS_SAMPLE_RATE, Channels::Mono).map_err(err)?;
        Ok(Box::new(RopusDecoder { inner }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, f: f32, off: usize) -> Vec<f32> {
        (0..n)
            .map(|i| 0.3 * (std::f32::consts::TAU * f * (i + off) as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn round_trip_keeps_the_tone_and_stays_small() {
        let c = RopusCodec;
        let mut enc = c.new_encoder(24_000).unwrap();
        let mut dec = c.new_decoder().unwrap();
        let mut pkt = [0u8; consts::MAX_AUDIO_DATAGRAM];
        let mut max_len = 0;
        let mut out_all = Vec::new();
        for k in 0..50 {
            let pcm = tone(FRAME_20MS, 440.0, k * FRAME_20MS);
            let n = enc.encode(&pcm, &mut pkt).unwrap();
            max_len = max_len.max(n);
            let mut out = vec![0.0; FRAME_20MS];
            assert_eq!(dec.decode(&pkt[..n], &mut out).unwrap(), FRAME_20MS);
            out_all.extend(out);
        }
        assert!(max_len <= consts::MAX_AUDIO_DATAGRAM, "len {max_len}");
        let tail = &out_all[out_all.len() - 4800..];
        let rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(rms > 0.15 && rms < 0.3, "rms {rms}");
    }

    #[test]
    fn conceal_and_fec_produce_frames() {
        let c = RopusCodec;
        let mut enc = c.new_encoder(24_000).unwrap();
        enc.set_packet_loss_perc(15);
        let mut dec = c.new_decoder().unwrap();
        let mut pkts = Vec::new();
        for k in 0..10 {
            let mut p = vec![0u8; 200];
            let n = enc
                .encode(&tone(FRAME_20MS, 300.0, k * FRAME_20MS), &mut p)
                .unwrap();
            p.truncate(n);
            pkts.push(p);
        }
        let mut out = vec![0.0; FRAME_20MS];
        for p in &pkts[..5] {
            dec.decode(p, &mut out).unwrap();
        }
        // Lose packet 5: recover it from packet 6's FEC, then decode 6 normally.
        assert_eq!(dec.decode_fec(&pkts[6], &mut out).unwrap(), FRAME_20MS);
        assert_eq!(dec.decode(&pkts[6], &mut out).unwrap(), FRAME_20MS);
        assert_eq!(dec.conceal(&mut out).unwrap(), FRAME_20MS);
        assert!(out.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn rejects_wrong_frame_size() {
        let mut enc = RopusCodec.new_encoder(24_000).unwrap();
        let mut p = [0u8; 200];
        assert!(enc.encode(&[0.0; 100], &mut p).is_err());
    }
}
