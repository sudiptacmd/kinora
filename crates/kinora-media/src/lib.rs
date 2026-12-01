//! Kinora media layer: demux/decode abstraction, threaded pipeline, synthetic test source and
//! the FFmpeg backend (cargo feature `ffmpeg`).
//!
//! `unsafe` is only permitted when the `ffmpeg` feature is enabled (FFI), and every block carries a
//! `// SAFETY:` comment.
#![cfg_attr(not(feature = "ffmpeg"), forbid(unsafe_code))]

mod error;
mod kind;
mod pipeline;
mod source;
mod subtitle;
mod synthetic;

#[cfg(feature = "ffmpeg")]
pub mod ffmpeg;

pub use error::{MediaError, Result};
pub use kind::{MediaKind, UriKind, classify_uri, media_kind_from_path};
pub use pipeline::{Pipeline, PipelineConfig, PipelineEvent, Stamped};
pub use source::{
    AudioDecoder, AudioTarget, MediaSource, Packet, PacketPayload, StreamKind, VideoDecoder,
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
}
