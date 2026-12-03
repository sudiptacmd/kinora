//! Kinora media layer: demux/decode abstraction, threaded pipeline, synthetic test source and
//! the FFmpeg backend (cargo feature `ffmpeg`).
//!
//! `unsafe` is only permitted when the `ffmpeg` feature is enabled (FFmpeg and decoder IPC), and every block carries a
//! `// SAFETY:` comment.
#![cfg_attr(not(feature = "ffmpeg"), forbid(unsafe_code))]

mod error;
mod kind;
mod pipeline;
mod reader;
mod screenshot;
mod source;
mod subtitle;
mod synthetic;

#[cfg(feature = "ffmpeg")]
pub mod ffmpeg;
#[cfg(feature = "ffmpeg")]
pub mod remote;
#[cfg(feature = "ffmpeg")]
pub mod rt;
#[cfg(feature = "ffmpeg")]
pub mod transcode;

pub use error::{MediaError, Result};
pub use kind::{MediaKind, UriKind, classify_uri, media_kind_from_path};
pub use pipeline::{Pipeline, PipelineConfig, PipelineEvent, Stamped};
pub use reader::ReadSeek;
pub use screenshot::{encode_png, frame_to_rgba, frame_to_rgba_width, save_frame_png, save_png};
pub use source::{
    AudioDecoder, AudioTarget, InterruptHandle, MediaSource, Packet, PacketPayload, StreamKind,
    SubtitleDecoder, TrackSwitch, VideoDecoder,
};
pub use subtitle::Subtitle;
pub use synthetic::SyntheticSource;

/// Open `uri` (the string carried by `Command::Open`) as a [`MediaSource`].
///
/// `synthetic://...` always works; files and network URLs need the `ffmpeg` feature.
pub fn open_source(uri: &str, target: AudioTarget) -> Result<Box<dyn MediaSource>> {
    match classify_uri(uri) {
        UriKind::Synthetic => Ok(Box::new(SyntheticSource::from_uri(uri, target)?)),
        #[cfg(feature = "ffmpeg")]
        UriKind::File(_) | UriKind::Network { .. } => {
            Ok(Box::new(ffmpeg::FfmpegSource::open(uri)?))
        }
        #[cfg(not(feature = "ffmpeg"))]
        UriKind::File(_) | UriKind::Network { .. } => Err(MediaError::Unsupported(
            "this build of Kinora has no FFmpeg support; only synthetic://test can be played"
                .into(),
        )),
        UriKind::Unknown { scheme } => Err(MediaError::Unsupported(format!(
            "unknown URL scheme: {scheme}"
        ))),
    }
}

/// Open a source backed by a Rust reader (Watch Together's remote file, in-memory data, ...)
/// through a custom FFmpeg `AVIOContext`.
///
/// `name_hint` (e.g. `"movie.mkv"`) helps format probing; `size` is the total length in bytes
/// when known (it makes FFmpeg's size probing free). The reader should be positioned at 0 and
/// must block rather than return `WouldBlock`. `Pipeline::stop` interrupts a blocked read as
/// soon as the reader returns. Local and remote protocols are unreachable from the data.
pub fn open_source_reader(
    reader: Box<dyn ReadSeek + Send>,
    name_hint: Option<&str>,
    size: Option<u64>,
) -> Result<Box<dyn MediaSource>> {
    #[cfg(feature = "ffmpeg")]
    {
        let sized = reader::SizedReader::new(reader, size);
        Ok(Box::new(ffmpeg::FfmpegSource::from_reader(
            sized, name_hint,
        )?))
    }
    #[cfg(not(feature = "ffmpeg"))]
    {
        let _ = (reader, name_hint, size);
        Err(MediaError::Unsupported(
            "this build of Kinora has no FFmpeg support".into(),
        ))
    }
}

/// Probe `uri` without starting playback.
pub fn probe(uri: &str) -> Result<kinora_core::MediaInfo> {
    Ok(open_source(uri, AudioTarget::default())?.info().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const T: Duration = Duration::from_secs(5);

    fn start(secs: u32) -> Pipeline {
        let src = open_source(
            &format!("synthetic://test?duration={secs}"),
            AudioTarget::default(),
        )
        .unwrap();
        Pipeline::start(src, AudioTarget::default()).unwrap()
    }

    #[test]
    fn open_errors_are_reported_not_panics() {
        #[cfg(not(feature = "ffmpeg"))]
        assert!(matches!(
            open_source("movie.mkv", AudioTarget::default()),
            Err(MediaError::Unsupported(_))
        ));
        assert!(matches!(
            open_source("gopher://x", AudioTarget::default()),
            Err(MediaError::Unsupported(_))
        ));
        let e = open_source("gopher://x", AudioTarget::default())
            .err()
            .unwrap();
        assert!(matches!(e.to_event(), kinora_core::Event::Error(_)));
    }

    #[test]
    fn probe_synthetic() {
        let info = probe("synthetic://test").unwrap();
        assert_eq!((info.width, info.height), (1280, 720));
        assert_eq!(info.duration, Some(60_000_000));
        assert!(info.seekable);
        assert_eq!(info.chapters.len(), 6);
    }

    #[test]
    fn pipeline_plays_to_end() {
        let p = start(2);
        let (mut frames, mut chunks) = (Vec::new(), Vec::new());
        let mut ended = (false, false);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !(ended.0 && ended.1) && std::time::Instant::now() < deadline {
            while let Some(f) = p.recv_video_timeout(Duration::from_millis(1)) {
                frames.push(f.pts);
            }
            while let Some(c) = p.recv_audio_timeout(Duration::from_millis(1)) {
                chunks.push(c);
            }
            while let Ok(e) = p.events().try_recv() {
                match e {
                    PipelineEvent::VideoEnded { .. } => ended.0 = true,
                    PipelineEvent::AudioEnded { .. } => ended.1 = true,
                    PipelineEvent::Error(e) => panic!("{e}"),
                    PipelineEvent::Buffering(_) => {}
                }
            }
        }
        assert!(ended.0 && ended.1, "no end-of-stream");
        // Drain whatever was produced right before the end events.
        while let Some(f) = p.recv_video_timeout(Duration::from_millis(50)) {
            frames.push(f.pts);
        }
        while let Some(c) = p.recv_audio_timeout(Duration::from_millis(50)) {
            chunks.push(c);
        }
        assert_eq!(frames.len(), 60);
        assert!(frames.windows(2).all(|w| w[0] < w[1]));
        assert!(chunks.windows(2).all(|w| w[0].pts < w[1].pts));
        assert_eq!(
            chunks.iter().map(|c| c.samples.len()).sum::<usize>(),
            2 * 48_000 * 2
        );
    }

    #[test]
    fn backpressure_bounds_queues() {
        let p = start(30);
        std::thread::sleep(Duration::from_millis(300));
        assert!(p.video_rx().len() <= 8);
        assert!(p.audio_rx().len() <= 24);
        assert_eq!(
            p.video_rx().len(),
            8,
            "queue should be full without a consumer"
        );
        // Nothing was lost: first frame is still frame 0.
        assert_eq!(p.recv_video_timeout(T).unwrap().pts, 0);
    }

    #[test]
    fn seek_non_exact_lands_on_keyframe() {
        let p = start(60);
        std::thread::sleep(Duration::from_millis(50));
        let s = p.seek(10_300_000, false);
        assert_eq!(s, p.serial());
        assert_eq!(p.recv_video_timeout(T).unwrap().pts, 10_000_000);
        let a = p.recv_audio_timeout(T).unwrap();
        assert!((a.pts - 10_000_000).abs() < 1_000);
    }

    #[test]
    fn seek_exact_discards_before_target() {
        let p = start(60);
        p.seek(10_300_000, true);
        let f = p.recv_video_timeout(T).unwrap();
        assert!(
            f.pts >= 10_300_000 && f.pts < 10_300_000 + 34_000,
            "pts {}",
            f.pts
        );
        let a = p.recv_audio_timeout(T).unwrap();
        assert!(
            a.pts >= 10_300_000 - 1 && a.pts < 10_300_000 + 22_000,
            "audio pts {}",
            a.pts
        );
    }

    #[test]
    fn stale_generation_is_discarded() {
        let p = start(60);
        // Let the queues fill with generation 1 data.
        std::thread::sleep(Duration::from_millis(200));
        assert!(!p.video_rx().is_empty());
        let new = p.seek(30_000_000, false);
        // Raw queue: anything still tagged with an older serial must never reach the consumer.
        for _ in 0..20 {
            let f = p.recv_video_timeout(T).unwrap();
            assert!(f.pts >= 30_000_000, "stale frame leaked: {}", f.pts);
        }
        assert_eq!(p.serial(), new);
        // Two quick seeks: only the latest generation is delivered.
        p.seek(5_000_000, false);
        let last = p.seek(40_000_000, false);
        let f = p.recv_video_timeout(T).unwrap();
        assert_eq!(f.pts, 40_000_000);
        assert_eq!(p.serial(), last);
    }

    #[test]
    fn stamped_items_carry_serial() {
        let p = start(60);
        let first = p.video_rx().recv_timeout(T).unwrap();
        assert_eq!(first.serial, 1);
        let s = p.seek(20_000_000, false);
        let mut seen_new = false;
        for _ in 0..50 {
            let f = p.video_rx().recv_timeout(T).unwrap();
            if f.serial == s {
                seen_new = true;
                break;
            }
        }
        assert!(seen_new);
    }

    #[test]
    fn seek_after_end_restarts_playback() {
        let p = start(1);
        let t0 = std::time::Instant::now();
        while p.events().recv_timeout(Duration::from_millis(5)).is_err()
            || t0.elapsed() < Duration::from_millis(0)
        {
            let _ = p.recv_video_timeout(Duration::from_millis(1));
            let _ = p.recv_audio_timeout(Duration::from_millis(1));
            if t0.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
        p.seek(0, true);
        assert_eq!(p.recv_video_timeout(T).unwrap().pts, 0);
    }

    #[test]
    fn stop_joins_quickly_even_when_blocked() {
        let mut p = start(60);
        std::thread::sleep(Duration::from_millis(100));
        let t0 = std::time::Instant::now();
        p.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
        p.stop(); // idempotent
    }

    #[test]
    fn synthetic_track_model() {
        let info = probe("synthetic://test").unwrap();
        let kinds = |k| info.tracks.iter().filter(|t| t.kind == k).count();
        assert_eq!(kinds(kinora_core::TrackKind::Audio), 2);
        assert_eq!(kinds(kinora_core::TrackKind::Subtitle), 1);
        assert_eq!(info.chapters[0].end, info.chapters[1].start);
        assert_eq!(info.chapters.last().unwrap().end, 60_000_000);
    }

    fn tone_hz(chunks: &[kinora_core::AudioChunk]) -> usize {
        let mono: Vec<f32> = chunks
            .iter()
            .flat_map(|c| c.samples.chunks(2).map(|f| f[0]))
            .collect();
        let secs = mono.len() as f64 / 48_000.0;
        let crossings = mono
            .windows(2)
            .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
            .count();
        (crossings as f64 / secs).round() as usize
    }

    #[test]
    fn select_audio_track_switches_decoder_and_continues_at_position() {
        use kinora_core::TrackKind;
        let p = start(60);
        let first = p.recv_audio_timeout(T).unwrap();
        assert!(first.pts < 1_000_000);
        assert_eq!(p.selected_track(TrackKind::Audio), Some(1));
        p.seek(20_000_000, true);
        p.recv_video_timeout(T).unwrap();
        let serial = p.select_track(TrackKind::Audio, Some(2)).unwrap();
        assert_eq!(serial, p.serial());
        // New track starts at the current position (~20 s), not at 0.
        let v = p.recv_video_timeout(T).unwrap();
        assert!((20_000_000..21_000_000).contains(&v.pts), "{}", v.pts);
        let chunks: Vec<_> = (0..50).map(|_| p.recv_audio_timeout(T).unwrap()).collect();
        assert!(chunks[0].pts >= 20_000_000 - 25_000 && chunks[0].pts < 21_000_000);
        assert!(
            (875..=885).contains(&tone_hz(&chunks)),
            "{}",
            tone_hz(&chunks)
        );
        assert_eq!(p.selected_track(TrackKind::Audio), Some(2));
        assert!(p.select_track(TrackKind::Audio, Some(77)).is_err());
        // Disable audio.
        p.select_track(TrackKind::Audio, None).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        while p.recv_audio_timeout(Duration::from_millis(50)).is_some() {}
        assert!(p.recv_video_timeout(T).is_some());
        assert!(p.recv_audio_timeout(Duration::from_millis(100)).is_none());
    }

    #[test]
    fn synthetic_subtitles_flow_and_filter_stale_tracks() {
        use kinora_core::{SubtitlePayload, TrackKind};
        let p = start(10);
        assert!(p.try_recv_subtitle().is_none());
        assert_eq!(p.selected_track(TrackKind::Subtitle), None);
        let serial = p.serial();
        assert_eq!(
            p.select_track(TrackKind::Subtitle, Some(3)).unwrap(),
            serial
        );
        p.seek(0, true);
        let ev = p.recv_subtitle_timeout(T).expect("cue");
        assert_eq!((ev.start, ev.end), (0, 1_500_000));
        assert!(matches!(&ev.payload, SubtitlePayload::Text(t, true) if t.ends_with("Cue 0")));
        assert!(p.subtitle_header().unwrap().contains("[Script Info]"));
        // The demuxer only gets to the next cue once video is consumed.
        let ev = loop {
            let _ = p.recv_audio_timeout(Duration::ZERO);
            let _ = p.recv_video_timeout(Duration::from_millis(5));
            if let Some(ev) = p.try_recv_subtitle() {
                break ev;
            }
        };
        assert_eq!(ev.start, 2_000_000);
        // Switching off drops whatever is queued and nothing new arrives.
        p.select_track(TrackKind::Subtitle, None).unwrap();
        p.seek(0, true);
        while p.recv_video_timeout(Duration::from_millis(100)).is_some() {}
        assert!(
            p.recv_subtitle_timeout(Duration::from_millis(100))
                .is_none()
        );
    }

    #[test]
    fn unconsumed_subtitles_never_stall_playback() {
        let src = open_source("synthetic://test?duration=600", AudioTarget::default()).unwrap();
        let cfg = PipelineConfig {
            subtitle_events: 4,
            ..PipelineConfig::default()
        };
        let p = Pipeline::start_with(src, AudioTarget::default(), cfg).unwrap();
        p.select_track(kinora_core::TrackKind::Subtitle, Some(3))
            .unwrap();
        p.seek(0, true);
        // Seek far ahead: ~200 cues are produced while nobody reads them.
        p.seek(400_000_000, true);
        for _ in 0..10 {
            p.recv_video_timeout(T).unwrap();
        }
        let mut last = 0;
        for _ in 0..30 {
            last = p.recv_video_timeout(T).unwrap().pts;
        }
        assert!(last > 400_000_000);
        assert!(p.subtitle_queue_len() <= 4);
    }

    #[test]
    fn step_back_and_forward_on_synthetic() {
        let p = start(60);
        p.seek(10_000_000, true);
        let pts: Vec<_> = (0..5)
            .map(|_| p.recv_video_timeout(T).unwrap().pts)
            .collect();
        p.step_back().unwrap();
        assert_eq!(p.recv_video_timeout(T).unwrap().pts, pts[3]);
        assert_eq!(p.recv_video_timeout(T).unwrap().pts, pts[4]);
        // Across the synthetic keyframe (every 60 frames = 2 s): from the keyframe itself.
        p.seek(10_000_000, true);
        let key = p.recv_video_timeout(T).unwrap().pts;
        assert_eq!(key, 10_000_000);
        p.step_back_from(key);
        let prev = p.recv_video_timeout(T).unwrap().pts;
        assert_eq!(prev, 9_966_666);
        assert_eq!(p.recv_video_timeout(T).unwrap().pts, key);
        assert_eq!(p.step_forward().unwrap().pts, 10_033_333);
        // Before anything was delivered there is nothing to step back from.
        let fresh = start(10);
        assert!(fresh.step_back().is_none());
    }
}
