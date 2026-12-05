//! Receive side of the webcam path.
//!
//! [`CamDecoderBackend`] decodes the packets of **one** remote camera. Today
//! [`InProcessBackend`] does it in this process with FFmpeg's native VP8/VP9 decoders; the
//! sandboxed RT worker (W3b) will provide another backend that ships packets over its pipe and
//! returns frames through shared memory, without changing [`CamDecoderClient`] or its users.
//!
//! [`CamDecoderClient`] owns one backend per sender and all stream-level policy: it validates
//! headers and payload sizes, requires a keyframe first, treats a sequence gap or a decode error
//! as "need keyframe" (dropping delta frames until one arrives) and emits rate-limited
//! [`KeyframeRequest`]s for the transport.

use std::collections::HashMap;
use std::time::Instant;

use bytes::Bytes;
use ffmpeg_next::{self as ffmpeg, codec, decoder, frame};
use kinora_core::rt::{
    EncodedVideoFrame, KeyframeRequest, ParticipantId, VideoCodec, VideoFrameHeader, consts,
};
use kinora_core::{ColorRange, ColorSpace, Micros, PixelFormat, Plane, VideoFrame};

use super::keyframe::KeyframeGate;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("invalid camera frame: {0}")]
    Invalid(String),
    #[error("unsupported camera codec {0:?}")]
    Unsupported(VideoCodec),
    #[error("decoder: {0}")]
    Decoder(String),
}

/// A decoded remote camera frame, ready to upload as a texture.
#[derive(Debug, Clone)]
pub struct DecodedCamFrame {
    pub sender: ParticipantId,
    pub seq: u32,
    /// Capture time on the host clock (from the header), microseconds.
    pub timestamp_us: Micros,
    pub header: VideoFrameHeader,
    /// I420, tightly packed (`stride == width`, chroma `width / 2`).
    pub frame: VideoFrame,
}

/// Decoder for one remote camera stream.
pub trait CamDecoderBackend: Send {
    /// Decode one packet. `Ok(None)` means no picture came out (decoder still buffering).
    /// Inputs have already passed [`validate_header`].
    fn decode(
        &mut self,
        header: &VideoFrameHeader,
        payload: &[u8],
    ) -> Result<Option<VideoFrame>, DecodeError>;

    /// Drop all decoder state; the next packet must be a keyframe.
    fn reset(&mut self);
}

/// Check what a sender controls before it reaches any decoder.
pub fn validate_header(header: &VideoFrameHeader, payload_len: usize) -> Result<(), DecodeError> {
    if payload_len == 0 || payload_len > consts::MAX_VIDEO_PAYLOAD {
        return Err(DecodeError::Invalid(format!(
            "payload of {payload_len} bytes"
        )));
    }
    let (w, h) = (header.width, header.height);
    if w < 16
        || h < 16
        || w > consts::MAX_VIDEO_WIDTH
        || h > consts::MAX_VIDEO_HEIGHT
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        return Err(DecodeError::Invalid(format!("frame size {w}x{h}")));
    }
    Ok(())
}

/// FFmpeg decode in the current process.
pub struct InProcessBackend {
    codec: VideoCodec,
    /// Slice-thread count (0 = FFmpeg's choice).
    threads: usize,
    dec: Option<decoder::Video>,
    frame: frame::Video,
}

impl std::fmt::Debug for InProcessBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InProcessBackend")
            .field("codec", &self.codec)
            .finish_non_exhaustive()
    }
}

fn dec_err(e: ffmpeg::Error) -> DecodeError {
    DecodeError::Decoder(e.to_string())
}

impl InProcessBackend {
    pub fn new(codec: VideoCodec) -> Result<Self, DecodeError> {
        Self::with_threads(codec, 0)
    }

    /// Like [`new`](Self::new) with a fixed slice-thread count (the sandboxed worker hosts
    /// several streams and keeps each one small).
    pub fn with_threads(codec: VideoCodec, threads: usize) -> Result<Self, DecodeError> {
        let mut me = Self {
            codec,
            threads,
            dec: None,
            frame: frame::Video::empty(),
        };
        me.open()?;
        Ok(me)
    }

    fn open(&mut self) -> Result<(), DecodeError> {
        crate::ffmpeg::init().map_err(|e| DecodeError::Decoder(e.to_string()))?;
        let id = match self.codec {
            VideoCodec::Vp8 => codec::Id::VP8,
            VideoCodec::Vp9 => codec::Id::VP9,
            other => return Err(DecodeError::Unsupported(other)),
        };
        let c = decoder::find(id).ok_or(DecodeError::Unsupported(self.codec))?;
        let mut ctx = codec::Context::new_with_codec(c);
        // One frame in, one frame out: no frame threading (it adds a frame of delay per thread).
        let mut threading = codec::threading::Config::kind(codec::threading::Type::Slice);
        threading.count = self.threads;
        ctx.set_threading(threading);
        self.dec = Some(
            ctx.decoder()
                .open_as(c)
                .and_then(|o| o.video())
                .map_err(dec_err)?,
        );
        Ok(())
    }
}

impl CamDecoderBackend for InProcessBackend {
    fn decode(
        &mut self,
        header: &VideoFrameHeader,
        payload: &[u8],
    ) -> Result<Option<VideoFrame>, DecodeError> {
        if header.codec != self.codec {
            return Err(DecodeError::Invalid("codec changed mid-stream".into()));
        }
        let dec = self
            .dec
            .as_mut()
            .ok_or_else(|| DecodeError::Decoder("decoder closed".into()))?;
        let mut pkt = ffmpeg::Packet::copy(payload);
        pkt.set_pts(Some(i64::from(header.seq)));
        match dec.send_packet(&pkt) {
            Ok(()) => {}
            Err(e) => return Err(dec_err(e)),
        }
        match dec.receive_frame(&mut self.frame) {
            Ok(()) => {}
            Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::error::EAGAIN => {
                return Ok(None);
            }
            Err(e) => return Err(dec_err(e)),
        }
        let f = &self.frame;
        if f.format() != ffmpeg::format::Pixel::YUV420P
            && f.format() != ffmpeg::format::Pixel::YUVJ420P
        {
            return Err(DecodeError::Decoder(format!(
                "unexpected pixel format {:?}",
                f.format()
            )));
        }
        let (w, h) = (f.width(), f.height());
        if w > u32::from(consts::MAX_VIDEO_WIDTH)
            || h > u32::from(consts::MAX_VIDEO_HEIGHT)
            || w < 2
            || h < 2
        {
            return Err(DecodeError::Invalid(format!("decoded size {w}x{h}")));
        }
        let planes = (0..3)
            .map(|p| {
                let (pw, ph) = if p == 0 {
                    (w as usize, h as usize)
                } else {
                    ((w as usize).div_ceil(2), (h as usize).div_ceil(2))
                };
                let stride = f.stride(p);
                let data = f.data(p);
                let mut v = Vec::with_capacity(pw * ph);
                for r in 0..ph {
                    v.extend_from_slice(&data[r * stride..r * stride + pw]);
                }
                Plane {
                    data: Bytes::from(v),
                    stride: pw as u32,
                }
            })
            .collect();
        Ok(Some(VideoFrame {
            #[cfg(target_os = "linux")]
            dmabuf: None,
            pts: header.timestamp_us,
            width: w,
            height: h,
            format: PixelFormat::I420,
            color_space: ColorSpace::Bt601,
            color_range: if f.format() == ffmpeg::format::Pixel::YUVJ420P
                || matches!(f.color_range(), ffmpeg::color::Range::JPEG)
            {
                ColorRange::Full
            } else {
                ColorRange::Limited
            },
            planes,
        }))
    }

    fn reset(&mut self) {
        if let Err(e) = self.open() {
            tracing::warn!("camera decoder reset failed: {e}");
            self.dec = None;
        }
    }
}

/// What [`CamDecoderClient::push`] produces.
#[derive(Debug, Clone)]
pub enum ClientOutput {
    Frame(DecodedCamFrame),
    /// Send this to the transport (`MediaTransport::request_keyframe`). Already rate limited.
    RequestKeyframe(KeyframeRequest),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecoderStats {
    pub frames_decoded: u64,
    pub frames_dropped: u64,
    pub invalid: u64,
    pub decode_errors: u64,
    pub keyframe_requests: u64,
}

struct Stream {
    backend: Box<dyn CamDecoderBackend>,
    codec: VideoCodec,
    last_seq: Option<u32>,
    need_key: bool,
    gate: KeyframeGate,
}

type BackendFactory =
    Box<dyn Fn(VideoCodec) -> Result<Box<dyn CamDecoderBackend>, DecodeError> + Send>;

/// Per-room decoder state: one stream per sender.
pub struct CamDecoderClient {
    factory: BackendFactory,
    streams: HashMap<ParticipantId, Stream>,
    max_streams: usize,
    stats: DecoderStats,
}

impl std::fmt::Debug for CamDecoderClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CamDecoderClient")
            .field("streams", &self.streams.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl Default for CamDecoderClient {
    fn default() -> Self {
        Self::auto()
    }
}

impl CamDecoderClient {
    /// Decode in this process.
    pub fn in_process() -> Self {
        Self::with_factory(Box::new(|codec| {
            Ok(Box::new(InProcessBackend::new(codec)?) as Box<dyn CamDecoderBackend>)
        }))
    }

    /// Decode in the sandboxed real-time worker (`kinora --decoderd-rt`), one worker process for
    /// every stream of this client. Only usable from an executable that calls
    /// `kinora_media::remote::run_if_requested` first, like the desktop app.
    pub fn sandboxed() -> Self {
        match crate::remote::RtDecoder::new() {
            Ok(worker) => Self::with_worker(&worker),
            Err(e) => Self::with_factory(Box::new(move |_| Err(e.clone()))),
        }
    }

    /// Decode through an existing sandboxed worker handle.
    pub fn with_worker(worker: &crate::remote::RtDecoder) -> Self {
        let worker = worker.clone();
        Self::with_factory(Box::new(move |codec| {
            Ok(Box::new(worker.backend(codec)?) as Box<dyn CamDecoderBackend>)
        }))
    }

    /// The default: sandboxed, unless `KINORA_NO_SANDBOX=1` keeps decoding in this process.
    pub fn auto() -> Self {
        if crate::remote::enabled() {
            Self::sandboxed()
        } else {
            Self::in_process()
        }
    }

    /// Use another backend (the sandboxed worker, or a test double).
    pub fn with_factory(factory: BackendFactory) -> Self {
        Self {
            factory,
            streams: HashMap::new(),
            max_streams: consts::MAX_PARTICIPANTS,
            stats: DecoderStats::default(),
        }
    }

    pub fn stats(&self) -> DecoderStats {
        self.stats
    }

    /// Forget a sender (camera turned off, left the room). Its backend is dropped.
    pub fn remove(&mut self, participant: ParticipantId) {
        self.streams.remove(&participant);
    }

    pub fn stream_count(&self) -> usize {
        self.streams.len()
    }

    pub fn push(&mut self, frame: &EncodedVideoFrame) -> Vec<ClientOutput> {
        self.push_at(frame, Instant::now())
    }

    /// [`push`](Self::push) with an explicit clock (tests).
    pub fn push_at(&mut self, frame: &EncodedVideoFrame, now: Instant) -> Vec<ClientOutput> {
        let mut out = Vec::new();
        let h = frame.header;
        if let Err(e) = validate_header(&h, frame.payload.len()) {
            tracing::debug!("dropping camera frame from {}: {e}", h.sender);
            self.stats.invalid += 1;
            return out;
        }
        if !self.streams.contains_key(&h.sender) {
            if self.streams.len() >= self.max_streams {
                self.stats.invalid += 1;
                return out;
            }
            match (self.factory)(h.codec) {
                Ok(backend) => {
                    self.streams.insert(
                        h.sender,
                        Stream {
                            backend,
                            codec: h.codec,
                            last_seq: None,
                            need_key: true,
                            gate: KeyframeGate::default(),
                        },
                    );
                }
                Err(e) => {
                    tracing::warn!("no decoder for {:?}: {e}", h.codec);
                    self.stats.invalid += 1;
                    return out;
                }
            }
        }
        let st = self.streams.get_mut(&h.sender).expect("just inserted");
        if st.codec != h.codec {
            // A codec switch is only legal on a keyframe: rebuild the backend then.
            if !h.keyframe {
                self.stats.frames_dropped += 1;
                return out;
            }
            match (self.factory)(h.codec) {
                Ok(b) => {
                    st.backend = b;
                    st.codec = h.codec;
                    st.last_seq = None;
                }
                Err(_) => {
                    self.stats.invalid += 1;
                    return out;
                }
            }
        }

        // Duplicates and reordered frames are of no use to a live decoder.
        if let Some(last) = st.last_seq {
            if (h.seq.wrapping_sub(last) as i32) <= 0 {
                self.stats.frames_dropped += 1;
                return out;
            }
            if h.seq != last.wrapping_add(1) && !h.keyframe {
                st.need_key = true;
            }
        }

        if st.need_key && !h.keyframe {
            self.stats.frames_dropped += 1;
            st.gate.request();
            if st.gate.take(now) {
                self.stats.keyframe_requests += 1;
                out.push(ClientOutput::RequestKeyframe(KeyframeRequest {
                    participant: h.sender,
                }));
            }
            return out;
        }

        match st.backend.decode(&h, &frame.payload) {
            Ok(decoded) => {
                st.last_seq = Some(h.seq);
                if h.keyframe {
                    st.need_key = false;
                    st.gate.note_keyframe(now);
                }
                if let Some(vf) = decoded {
                    self.stats.frames_decoded += 1;
                    out.push(ClientOutput::Frame(DecodedCamFrame {
                        sender: h.sender,
                        seq: h.seq,
                        timestamp_us: h.timestamp_us,
                        header: h,
                        frame: vf,
                    }));
                }
            }
            Err(e) => {
                tracing::debug!("camera decode error from {}: {e}", h.sender);
                self.stats.decode_errors += 1;
                st.backend.reset();
                st.last_seq = Some(h.seq);
                st.need_key = true;
                st.gate.request();
                if st.gate.take(now) {
                    self.stats.keyframe_requests += 1;
                    out.push(ClientOutput::RequestKeyframe(KeyframeRequest {
                        participant: h.sender,
                    }));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kinora_core::rt::CamTier;

    use super::*;

    fn header(seq: u32, key: bool) -> VideoFrameHeader {
        VideoFrameHeader {
            sender: ParticipantId(2),
            seq,
            timestamp_us: i64::from(seq) * 66_666,
            keyframe: key,
            codec: VideoCodec::Vp8,
            width: 320,
            height: 180,
            tier: CamTier::Low,
        }
    }

    fn pkt(seq: u32, key: bool) -> EncodedVideoFrame {
        EncodedVideoFrame {
            header: header(seq, key),
            payload: Bytes::from_static(&[1, 2, 3]),
        }
    }

    /// Backend that "decodes" every packet into a tiny frame, failing on payload `[0]`.
    struct Stub;
    impl CamDecoderBackend for Stub {
        fn decode(
            &mut self,
            h: &VideoFrameHeader,
            p: &[u8],
        ) -> Result<Option<VideoFrame>, DecodeError> {
            if p == [0] {
                return Err(DecodeError::Decoder("bad".into()));
            }
            Ok(Some(VideoFrame {
                #[cfg(target_os = "linux")]
                dmabuf: None,
                pts: h.timestamp_us,
                width: 2,
                height: 2,
                format: PixelFormat::I420,
                color_space: ColorSpace::Bt601,
                color_range: ColorRange::Limited,
                planes: vec![],
            }))
        }
        fn reset(&mut self) {}
    }

    fn client() -> CamDecoderClient {
        CamDecoderClient::with_factory(Box::new(|_| {
            Ok(Box::new(Stub) as Box<dyn CamDecoderBackend>)
        }))
    }

    fn frames(o: &[ClientOutput]) -> usize {
        o.iter()
            .filter(|o| matches!(o, ClientOutput::Frame(_)))
            .count()
    }
    fn reqs(o: &[ClientOutput]) -> usize {
        o.iter()
            .filter(|o| matches!(o, ClientOutput::RequestKeyframe(_)))
            .count()
    }

    #[test]
    fn needs_a_keyframe_first_and_rate_limits_requests() {
        let mut c = client();
        let t0 = Instant::now();
        let o = c.push_at(&pkt(5, false), t0);
        assert_eq!((frames(&o), reqs(&o)), (0, 1));
        // More deltas inside the window: dropped, no extra request.
        let o = c.push_at(&pkt(6, false), t0 + Duration::from_millis(100));
        assert_eq!((frames(&o), reqs(&o)), (0, 0));
        // Window elapsed and still no keyframe: ask again.
        let o = c.push_at(&pkt(7, false), t0 + Duration::from_millis(1100));
        assert_eq!(reqs(&o), 1);
        // The keyframe arrives; deltas flow.
        let o = c.push_at(&pkt(8, true), t0 + Duration::from_millis(1200));
        assert_eq!(frames(&o), 1);
        let o = c.push_at(&pkt(9, false), t0 + Duration::from_millis(1300));
        assert_eq!(frames(&o), 1);
        assert_eq!(c.stats().frames_decoded, 2);
        assert_eq!(c.stats().keyframe_requests, 2);
    }

    #[test]
    fn sequence_gap_forces_resync() {
        let mut c = client();
        let t0 = Instant::now();
        c.push_at(&pkt(1, true), t0);
        assert_eq!(frames(&c.push_at(&pkt(2, false), t0)), 1);
        // seq 3 lost.
        let o = c.push_at(&pkt(4, false), t0 + Duration::from_secs(2));
        assert_eq!((frames(&o), reqs(&o)), (0, 1));
        // A keyframe resyncs even across a gap.
        assert_eq!(
            frames(&c.push_at(&pkt(9, true), t0 + Duration::from_secs(3))),
            1
        );
        // Duplicate / reordered frames are ignored silently.
        let o = c.push_at(&pkt(9, false), t0 + Duration::from_secs(3));
        assert!(o.is_empty());
        let o = c.push_at(&pkt(8, true), t0 + Duration::from_secs(3));
        assert!(o.is_empty());
    }

    #[test]
    fn decode_error_resets_and_requests() {
        let mut c = client();
        let t0 = Instant::now();
        c.push_at(&pkt(1, true), t0);
        let bad = EncodedVideoFrame {
            header: header(2, false),
            payload: Bytes::from_static(&[0]),
        };
        let o = c.push_at(&bad, t0 + Duration::from_secs(2));
        assert_eq!((frames(&o), reqs(&o)), (0, 1));
        assert_eq!(c.stats().decode_errors, 1);
        // Until a keyframe, deltas are dropped.
        assert_eq!(
            frames(&c.push_at(&pkt(3, false), t0 + Duration::from_secs(2))),
            0
        );
        assert_eq!(
            frames(&c.push_at(&pkt(4, true), t0 + Duration::from_secs(2))),
            1
        );
    }

    #[test]
    fn validates_untrusted_headers() {
        let mut c = client();
        let mut f = pkt(1, true);
        f.header.width = 4000;
        assert!(c.push(&f).is_empty());
        let mut f = pkt(1, true);
        f.header.height = 0;
        assert!(c.push(&f).is_empty());
        let big = EncodedVideoFrame {
            header: header(1, true),
            payload: Bytes::from(vec![0u8; consts::MAX_VIDEO_PAYLOAD + 1]),
        };
        assert!(c.push(&big).is_empty());
        let empty = EncodedVideoFrame {
            header: header(1, true),
            payload: Bytes::new(),
        };
        assert!(c.push(&empty).is_empty());
        assert_eq!(c.stats().invalid, 4);
        assert_eq!(c.stream_count(), 0);
    }

    #[test]
    fn stream_count_is_bounded() {
        let mut c = client();
        for id in 0..20u8 {
            let mut f = pkt(1, true);
            f.header.sender = ParticipantId(id);
            c.push(&f);
        }
        assert_eq!(c.stream_count(), consts::MAX_PARTICIPANTS);
        c.remove(ParticipantId(0));
        assert_eq!(c.stream_count(), consts::MAX_PARTICIPANTS - 1);
    }
}
