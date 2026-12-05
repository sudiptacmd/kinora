//! Integration tests for the M1 media features. Fixtures are generated with the `ffmpeg` CLI at
//! test time; every test skips (passes) when it is not installed.
#![cfg(feature = "ffmpeg")]
#![allow(clippy::unwrap_used, clippy::chunks_exact_to_as_chunks)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use kinora_core::{SubtitleEvent, SubtitlePayload, TrackKind};
use kinora_media::ffmpeg::{FfmpegSource, OpenOptions, ThumbnailExtractor, poster_frame};
use kinora_media::{
    AudioTarget, InterruptHandle, MediaError, Pipeline, PipelineEvent, frame_to_rgba, open_source,
    open_source_reader, probe, save_png,
};

const T: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- fixtures

struct Fixtures {
    multi: PathBuf,
    clip: PathBuf,
    mov_text: PathBuf,
    long_ts: PathBuf,
    black: PathBuf,
}

fn ffmpeg(args: &[&str], cwd: &Path) -> bool {
    Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-nostdin"])
        .args(args)
        .current_dir(cwd)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn fixtures() -> Option<&'static Fixtures> {
    static F: OnceLock<Option<Fixtures>> = OnceLock::new();
    F.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("media-fixtures");
        std::fs::create_dir_all(&dir).ok()?;
        if !Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            eprintln!("ffmpeg CLI not found: skipping");
            return None;
        }
        let w = |n: &str, c: &str| std::fs::write(dir.join(n), c).unwrap();
        w(
            "subs.srt",
            "1\n00:00:01,000 --> 00:00:02,500\nHello SRT\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond line\n",
        );
        w(
            "subs.ass",
            "[Script Info]\nScriptType: v4.00+\nPlayResX: 320\nPlayResY: 240\n\n\
             [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour\nStyle: Default,Arial,20,&H00FFFFFF\n\n\
             [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,Hello ASS\n",
        );
        w(
            "chapters.ffmeta",
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=Intro\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\ntitle=Middle\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=4000\nEND=6000\ntitle=Finale\n",
        );
        let v = |d: u32| format!("testsrc2=size=320x240:rate=25:duration={d}");
        let a = |hz: u32, d: u32| format!("sine=frequency={hz}:sample_rate=48000:duration={d}");
        let (v6, a440, a880) = (v(6), a(440, 6), a(880, 6));
        if ["multi.mkv", "clip.mp4", "mov_text.mp4", "long.ts", "black.mp4"]
            .iter()
            .all(|n| dir.join(n).exists())
        {
            return Some(Fixtures {
                multi: dir.join("multi.mkv"),
                clip: dir.join("clip.mp4"),
                mov_text: dir.join("mov_text.mp4"),
                long_ts: dir.join("long.ts"),
                black: dir.join("black.mp4"),
            });
        }
        let ok = ffmpeg(
            &[
                "-f", "lavfi", "-i", &v6, "-f", "lavfi", "-i", &a440, "-f", "lavfi", "-i", &a880,
                "-i", "subs.srt", "-i", "subs.ass", "-i", "chapters.ffmeta", "-map", "0:v", "-map",
                "1:a", "-map", "2:a", "-map", "3:s", "-map", "4:s", "-map_chapters", "5", "-c:v",
                "libx264", "-preset", "ultrafast", "-g", "10", "-pix_fmt", "yuv420p", "-c:a", "aac", "-ac:a:1", "2",
                "-c:s:0", "srt", "-c:s:1", "ass", "-metadata:s:a:0", "language=eng",
                "-metadata:s:a:1", "language=fra", "-metadata:s:a:1", "title=Commentary",
                "-metadata:s:s:0", "language=eng", "-metadata:s:s:1", "language=deu",
                "-disposition:s:1", "+forced", "multi.mkv",
            ],
            &dir,
        );
        let (v3, a3) = (v(3), a(440, 3));
        let (v20, a20) = (v(20), a(440, 20));
        let ok = ok
            && ffmpeg(
                &[
                    "-f", "lavfi", "-i", &v3, "-f", "lavfi", "-i", &a3, "-c:v", "libx264", "-preset", "ultrafast", "-g",
                    "10", "-pix_fmt", "yuv420p", "-c:a", "aac", "-movflags", "+faststart",
                    "clip.mp4",
                ],
                &dir,
            )
            && ffmpeg(
                &[
                    "-f", "lavfi", "-i", &v3, "-i", "subs.srt", "-c:v", "libx264", "-preset", "ultrafast", "-g", "10",
                    "-pix_fmt", "yuv420p", "-c:s", "mov_text", "mov_text.mp4",
                ],
                &dir,
            )
            && ffmpeg(
                &[
                    "-f", "lavfi", "-i", &v20, "-f", "lavfi", "-i", &a20, "-c:v", "libx264", "-preset", "ultrafast", "-g",
                    "10", "-pix_fmt", "yuv420p", "-c:a", "aac", "-f", "mpegts", "long.ts",
                ],
                &dir,
            )
            && ffmpeg(
                &[
                    "-f", "lavfi", "-i", "color=c=black:size=320x240:rate=25:duration=3", "-c:v",
                    "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "black.mp4",
                ],
                &dir,
            );
        if !ok {
            eprintln!("could not generate fixtures (ffmpeg without libx264?): skipping");
            return None;
        }
        Some(Fixtures {
            multi: dir.join("multi.mkv"),
            clip: dir.join("clip.mp4"),
            mov_text: dir.join("mov_text.mp4"),
            long_ts: dir.join("long.ts"),
            black: dir.join("black.mp4"),
        })
    })
    .as_ref()
}

macro_rules! fx {
    () => {
        match fixtures() {
            Some(f) => f,
            None => return,
        }
    };
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn start(p: &Path) -> Pipeline {
    let src = open_source(path(p), AudioTarget::default()).unwrap();
    Pipeline::start(src, AudioTarget::default()).unwrap()
}

#[test]
fn native_file_uses_the_open_interrupt_and_can_seek() {
    let f = fx!();
    let cancelled = InterruptHandle::new();
    cancelled.interrupt();
    assert!(matches!(
        FfmpegSource::open_file(&f.clip, cancelled),
        Err(MediaError::DecoderStopped)
    ));

    let source = FfmpegSource::open_file(&f.clip, InterruptHandle::new()).unwrap();
    let pipe = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    assert!(pipe.info().seekable);
    assert!(pipe.recv_video_timeout(T).is_some());
    pipe.seek(1_000_000, true);
    let frame = pipe.recv_video_timeout(T).unwrap();
    assert!(frame.pts >= 1_000_000);
}

#[cfg(unix)]
#[test]
fn native_file_rejects_character_devices() {
    assert!(matches!(
        FfmpegSource::open_file(Path::new("/dev/null"), InterruptHandle::new()),
        Err(MediaError::Unsupported(_))
    ));
}

/// Consume video/audio/subtitles for up to `max` or until `done` returns true.
#[derive(Default)]
struct Pump {
    frames: Vec<i64>,
    audio: Vec<f32>,
    audio_pts: Vec<i64>,
    subs: Vec<SubtitleEvent>,
    events: Vec<PipelineEvent>,
}

fn pump(p: &Pipeline, max: Duration, mut done: impl FnMut(&Pump) -> bool) -> Pump {
    let mut o = Pump::default();
    let t0 = Instant::now();
    while t0.elapsed() < max && !done(&o) {
        let mut any = false;
        while let Some(f) = p.recv_video_timeout(Duration::ZERO) {
            o.frames.push(f.pts);
            any = true;
        }
        while let Some(c) = p.recv_audio_timeout(Duration::ZERO) {
            o.audio_pts.push(c.pts);
            o.audio
                .extend(c.samples.chunks(usize::from(c.channels)).map(|f| f[0]));
            any = true;
        }
        while let Some(s) = p.try_recv_subtitle() {
            o.subs.push(s);
            any = true;
        }
        while let Ok(e) = p.events().try_recv() {
            o.events.push(e);
            any = true;
        }
        if !any {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    o
}

fn play_to_end(p: &Pipeline) -> Pump {
    let mut ended = (!p.has_video(), !p.has_audio());
    pump(p, Duration::from_secs(30), |o| {
        for e in &o.events {
            match e {
                PipelineEvent::VideoEnded { .. } => ended.0 = true,
                PipelineEvent::AudioEnded { .. } => ended.1 = true,
                _ => {}
            }
        }
        // A decoder can enqueue its tail between the pump's queue read and its end event.
        ended.0 && ended.1 && p.video_rx().is_empty() && p.audio_rx().is_empty()
    })
}

fn frequency(samples: &[f32], rate: f64) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count();
    crossings as f64 / (samples.len() as f64 / rate)
}

// ---------------------------------------------------------------- tests

#[test]
fn decoded_planes_outlive_decoder_reuse() {
    let f = fx!();
    let mut source = FfmpegSource::open(path(&f.clip)).unwrap();
    source.set_hw_decode(false);
    let pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    let retained = pipeline.recv_video_timeout(T).unwrap();
    let original = frame_to_rgba(&retained);
    let rest = play_to_end(&pipeline);
    assert_eq!(rest.frames.len(), 74);
    drop(pipeline);
    assert_eq!(frame_to_rgba(&retained), original);
}

#[cfg(target_os = "linux")]
#[test]
fn dmabuf_readback_matches_downloaded_picture() {
    let f = fx!();
    let source = |export| {
        let mut source = FfmpegSource::open(path(&f.clip)).unwrap();
        source.set_dmabuf_output(export);
        Pipeline::start(Box::new(source), AudioTarget::default()).unwrap()
    };
    let baseline = source(false).recv_video_timeout(T).unwrap();
    let exported = source(true).recv_video_timeout(T).unwrap();
    if let Some(surface) = &exported.dmabuf {
        assert!(surface.drm_planes().is_some());
    }
    assert_eq!(exported.pts, baseline.pts);
    assert_eq!(frame_to_rgba(&exported), frame_to_rgba(&baseline));
}

#[test]
fn track_model_and_chapters() {
    let f = fx!();
    let info = probe(path(&f.multi)).unwrap();
    let of = |k: TrackKind| {
        info.tracks
            .iter()
            .filter(|t| t.kind == k)
            .collect::<Vec<_>>()
    };
    let (v, a, s) = (
        of(TrackKind::Video),
        of(TrackKind::Audio),
        of(TrackKind::Subtitle),
    );
    assert_eq!((v.len(), a.len(), s.len()), (1, 2, 2));
    assert_eq!((v[0].width, v[0].height), (Some(320), Some(240)));
    assert_eq!(v[0].codec, "h264");
    assert_eq!(a[0].language.as_deref(), Some("eng"));
    assert_eq!(a[1].language.as_deref(), Some("fra"));
    assert_eq!(a[1].title.as_deref(), Some("Commentary"));
    assert_eq!((a[0].channels, a[0].sample_rate), (Some(1), Some(48_000)));
    assert_eq!(a[1].channels, Some(2));
    assert_eq!(s[0].codec, "subrip");
    assert_eq!(s[1].codec, "ass");
    assert_eq!(s[1].language.as_deref(), Some("deu"));
    assert!(s[1].forced && !s[0].forced);

    assert_eq!(info.chapters.len(), 3);
    assert_eq!(info.chapters[1].title, "Middle");
    assert_eq!(info.chapters[1].start, 2_000_000);
    assert_eq!(info.chapters[1].end, 4_000_000);
    assert_eq!(info.chapters[2].end, 6_000_000);
}

#[test]
fn audio_track_switch_is_seamless() {
    let f = fx!();
    let p = start(&f.multi);
    let ids: Vec<u32> = p
        .info()
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .map(|t| t.id)
        .collect();
    assert_eq!(p.selected_track(TrackKind::Audio), Some(ids[0]));

    let o = pump(&p, T, |o| o.audio.len() > 24_000 && o.frames.len() > 20);
    assert!(
        (frequency(&o.audio[2_000..24_000], 48_000.0) - 440.0).abs() < 15.0,
        "first track should be 440 Hz"
    );
    let pos = p.position_hint().unwrap();
    assert!(pos > 0);

    let serial = p.select_track(TrackKind::Audio, Some(ids[1])).unwrap();
    assert_eq!(serial, p.serial());
    let o = pump(&p, T, |o| o.audio.len() > 24_000 && !o.frames.is_empty());
    assert!(
        (frequency(&o.audio[2_000..24_000], 48_000.0) - 880.0).abs() < 25.0,
        "second track should be 880 Hz, got {}",
        frequency(&o.audio[2_000..24_000], 48_000.0)
    );
    // Continuation: the new tracks start at (or right after) the old position, not at 0.
    assert!(
        o.frames[0] >= pos,
        "video resumed at {} < {pos}",
        o.frames[0]
    );
    assert!(o.frames[0] < pos + 1_000_000);
    assert!(
        o.audio_pts[0] >= pos - 50_000,
        "audio {} vs {pos}",
        o.audio_pts[0]
    );
    assert_eq!(p.selected_track(TrackKind::Audio), Some(ids[1]));

    // Disabling audio keeps video flowing; invalid ids are rejected.
    p.select_track(TrackKind::Audio, None).unwrap();
    let o = pump(&p, T, |o| o.frames.len() > 10);
    assert!(o.audio.is_empty());
    assert!(p.select_track(TrackKind::Audio, Some(9999)).is_err());
    assert!(p.select_track(TrackKind::Video, Some(ids[0])).is_err()); // not a video track
}

fn first_text(subs: &[SubtitleEvent]) -> Option<(&SubtitleEvent, &str, bool)> {
    subs.iter().find_map(|s| match &s.payload {
        SubtitlePayload::Text(t, ass) => Some((s, t.as_str(), *ass)),
        SubtitlePayload::Bitmap { .. } => None,
    })
}

#[test]
fn embedded_subtitles_srt_and_ass() {
    let f = fx!();
    let p = start(&f.multi);
    let subs: Vec<u32> = p
        .info()
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Subtitle)
        .map(|t| t.id)
        .collect();
    assert_eq!(p.selected_track(TrackKind::Subtitle), None);

    // SRT
    p.select_track_at(TrackKind::Subtitle, Some(subs[0]), 0)
        .unwrap();
    p.seek(0, true);
    let o = play_to_end(&p);
    assert_eq!(o.subs.len(), 2, "{:?}", o.subs);
    let (ev, text, ass) = first_text(&o.subs).unwrap();
    assert!(ass, "SRT is delivered as an ASS event line");
    assert!(text.ends_with("Hello SRT"), "{text}");
    assert_eq!(ev.start, 1_000_000);
    assert_eq!(ev.end, 2_500_000);

    // ASS, with its header
    p.select_track_at(TrackKind::Subtitle, Some(subs[1]), 0)
        .unwrap();
    p.seek(0, true);
    let o = play_to_end(&p);
    let (ev, text, ass) = first_text(&o.subs).unwrap();
    assert!(ass && text.ends_with("Hello ASS"), "{text}");
    assert_eq!((ev.start, ev.end), (1_000_000, 2_500_000));
    assert!(p.subtitle_header().unwrap().contains("[V4+ Styles]"));

    // Off
    p.select_track_at(TrackKind::Subtitle, None, 0).unwrap();
    p.seek(0, true);
    let o = play_to_end(&p);
    assert!(o.subs.is_empty());
}

#[test]
fn subtitle_switch_does_not_restart_playback() {
    let f = fx!();
    let p = start(&f.multi);
    let sub = p
        .info()
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Subtitle)
        .unwrap()
        .id;
    pump(&p, T, |o| o.frames.len() > 5);
    let serial = p.serial();
    assert_eq!(
        p.select_track(TrackKind::Subtitle, Some(sub)).unwrap(),
        serial
    );
    assert_eq!(p.serial(), serial);
}

#[test]
fn mov_text_subtitles() {
    let f = fx!();
    let p = start(&f.mov_text);
    let sub = p
        .info()
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Subtitle)
        .unwrap();
    assert_eq!(sub.codec, "mov_text");
    let id = sub.id;
    p.select_track_at(TrackKind::Subtitle, Some(id), 0).unwrap();
    p.seek(0, true);
    let o = play_to_end(&p);
    let (ev, text, ass) = first_text(&o.subs).expect("mov_text cue");
    assert!(ass && text.ends_with("Hello SRT"), "{text}");
    assert_eq!((ev.start, ev.end), (1_000_000, 2_500_000));
}

#[test]
fn thumbnails_have_requested_dimensions() {
    let f = fx!();
    let mut ex =
        ThumbnailExtractor::open_with(path(&f.clip), 160, &OpenOptions::default()).unwrap();
    assert!(ex.duration().unwrap() > 2_500_000);
    let a = ex.thumbnail_at(0).unwrap();
    assert_eq!((a.width, a.height), (160, 120));
    assert_eq!(a.data.len(), 160 * 120 * 4);
    let b = ex.thumbnail_at(2_000_000).unwrap();
    assert_eq!((b.width, b.height), (160, 120));
    assert_ne!(a.data, b.data, "different times give different pictures");
    // Beyond the end is clamped rather than an error.
    ex.thumbnail_at(99_000_000).unwrap();
    // Opaque pixels.
    assert!(a.data.chunks_exact(4).all(|p| p[3] == 255));

    // Never upscales; default width is capped at 240.
    let mut small =
        ThumbnailExtractor::open_with(path(&f.clip), 1000, &OpenOptions::default()).unwrap();
    assert_eq!(small.thumbnail_at(1_000_000).unwrap().width, 320);
    let mut dflt = ThumbnailExtractor::open(path(&f.clip)).unwrap();
    let t = dflt.thumbnail_at(1_000_000).unwrap();
    assert_eq!((t.width, t.height), (240, 180));
    assert!(ThumbnailExtractor::open("synthetic://test").is_err());
}

#[test]
fn thumbnails_run_concurrently_with_playback() {
    let f = fx!();
    let clip = f.clip.clone();
    let worker = std::thread::spawn(move || {
        let mut ex =
            ThumbnailExtractor::open_with(path(&clip), 120, &OpenOptions::default()).unwrap();
        (0..10)
            .map(|i| ex.thumbnail_at(i * 250_000).unwrap().width)
            .collect::<Vec<_>>()
    });
    let p = start(&f.multi);
    let o = play_to_end(&p);
    assert_eq!(o.frames.len(), 150);
    assert_eq!(worker.join().unwrap(), vec![120; 10]);
}

#[test]
fn poster_frame_skips_black_and_black_is_tolerated() {
    let f = fx!();
    let img = poster_frame(path(&f.clip), 200).unwrap();
    assert_eq!(img.width, 200);
    assert!(!kinora_media::ffmpeg::is_mostly_black(&img));
    // An all-black file still yields its (black) frame.
    let b = poster_frame(path(&f.black), 100).unwrap();
    assert!(kinora_media::ffmpeg::is_mostly_black(&b));
}

#[test]
fn frame_step_back_returns_previous_frame() {
    let f = fx!();
    let p = start(&f.clip);
    p.seek(1_000_000, true);
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(p.recv_video_timeout(T).unwrap().pts);
    }
    assert!(seen.windows(2).all(|w| w[0] < w[1]));
    assert!(seen[0] >= 1_000_000);

    let s = p.step_back().expect("a frame was delivered");
    assert_eq!(s, p.serial());
    // Frame before the last delivered one, then the last one again, then onwards.
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, seen[2]);
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, seen[3]);
    let next = p.recv_video_timeout(T).unwrap().pts;
    assert!(next > seen[3]);

    // Repeated back-steps walk backwards one frame at a time.
    p.step_back().unwrap();
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, seen[3]);
    p.step_back().unwrap();
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, seen[2]);
    p.step_back().unwrap();
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, seen[1]);

    // Across a keyframe boundary (gop = 10 frames): step back from the first frame of a GOP.
    p.seek(1_000_000, true);
    let first = p.recv_video_timeout(T).unwrap().pts;
    p.step_back_from(first);
    let prev = p.recv_video_timeout(T).unwrap().pts;
    assert!(prev < first, "{prev} < {first}");
    assert_eq!(first - prev, p.frame_duration());
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, first);

    // step_forward is simply the next frame.
    let n = p.step_forward().unwrap().pts;
    assert!(n > first);

    // At the very start the first frame is delivered again.
    p.seek(0, true);
    let z = p.recv_video_timeout(T).unwrap().pts;
    p.step_back_from(z);
    assert_eq!(p.recv_video_timeout(T).unwrap().pts, z);
}

#[test]
fn screenshot_to_png() {
    let f = fx!();
    let p = start(&f.clip);
    p.seek(500_000, true);
    let frame = p.recv_video_timeout(T).unwrap();
    let img = frame_to_rgba(&frame);
    assert_eq!((img.width, img.height), (320, 240));
    let distinct: std::collections::HashSet<_> = img
        .data
        .chunks_exact(4)
        .step_by(97)
        .map(|p| [p[0], p[1], p[2]])
        .collect();
    assert!(distinct.len() > 8, "testsrc2 is colourful");
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("shot.png");
    save_png(&img, &out).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let dec = png::Decoder::new(std::io::Cursor::new(bytes));
    let reader = dec.read_info().unwrap();
    assert_eq!(reader.info().width, 320);
}

#[test]
fn custom_io_plays_a_file() {
    let f = fx!();
    let len = std::fs::metadata(&f.clip).unwrap().len();
    let file = std::fs::File::open(&f.clip).unwrap();
    let src = open_source_reader(Box::new(file), Some("clip.mp4"), Some(len)).unwrap();
    let p = Pipeline::start(src, AudioTarget::default()).unwrap();
    assert_eq!(p.info().width, 320);
    let o = play_to_end(&p);
    assert_eq!(o.frames.len(), 75);

    // Same through an unsized in-memory reader, with seeking.
    let data = std::fs::read(&f.clip).unwrap();
    let src = open_source_reader(Box::new(std::io::Cursor::new(data)), None, None).unwrap();
    let p = Pipeline::start(src, AudioTarget::default()).unwrap();
    p.seek(2_000_000, true);
    let first = p.recv_video_timeout(T).unwrap().pts;
    assert!((2_000_000..2_100_000).contains(&first));
}

#[test]
fn custom_io_stop_interrupts_blocked_reader() {
    let f = fx!();
    // A reader that serves the head of the file and then blocks.
    struct Stall {
        data: std::io::Cursor<Vec<u8>>,
        limit: u64,
    }
    impl Read for Stall {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            if self.data.position() >= self.limit {
                std::thread::sleep(Duration::from_millis(300));
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
            }
            let n = b.len().min((self.limit - self.data.position()) as usize);
            self.data.read(&mut b[..n])
        }
    }
    impl std::io::Seek for Stall {
        fn seek(&mut self, p: std::io::SeekFrom) -> std::io::Result<u64> {
            self.data.seek(p)
        }
    }
    let data = std::fs::read(&f.clip).unwrap();
    let limit = data.len() as u64 / 2; // faststart: the moov is at the front
    let src = open_source_reader(
        Box::new(Stall {
            data: std::io::Cursor::new(data),
            limit,
        }),
        Some("clip.mp4"),
        None,
    )
    .unwrap();
    let mut p = Pipeline::start(src, AudioTarget::default()).unwrap();
    pump(&p, Duration::from_millis(1500), |_| false);
    let t0 = Instant::now();
    p.stop();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "stop took {:?}",
        t0.elapsed()
    );
}

// ---------------------------------------------------------------- network

struct Server {
    url: String,
    user_agents: Arc<Mutex<Vec<String>>>,
}

/// Minimal HTTP/1.1 file server with Range support. After `stall_at` bytes it pauses for
/// `stall` (forever if `None`) before sending the rest.
fn serve(files: Vec<(&str, Vec<u8>)>, stall_at: Option<usize>, stall: Option<Duration>) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let files: Arc<Vec<(String, Vec<u8>)>> =
        Arc::new(files.into_iter().map(|(n, d)| (n.to_string(), d)).collect());
    let uas = Arc::new(Mutex::new(Vec::new()));
    let uas2 = Arc::clone(&uas);
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let files = Arc::clone(&files);
            let uas = Arc::clone(&uas2);
            std::thread::spawn(move || {
                let _ = handle(conn, &files, &uas, stall_at, stall);
            });
        }
    });
    Server {
        url: format!("http://{addr}"),
        user_agents: uas,
    }
}

fn handle(
    mut c: TcpStream,
    files: &[(String, Vec<u8>)],
    uas: &Mutex<Vec<String>>,
    stall_at: Option<usize>,
    stall: Option<Duration>,
) -> std::io::Result<()> {
    let mut req = Vec::new();
    let mut b = [0u8; 1024];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = c.read(&mut b)?;
        if n == 0 {
            return Ok(());
        }
        req.extend_from_slice(&b[..n]);
    }
    let text = String::from_utf8_lossy(&req).to_string();
    let target = text.split_whitespace().nth(1).unwrap_or("/").to_string();
    let mut range = None;
    for line in text.lines() {
        let l = line.to_ascii_lowercase();
        if let Some(v) = l.strip_prefix("user-agent:") {
            uas.lock().unwrap().push(v.trim().to_string());
        }
        if let Some(v) = l.strip_prefix("range: bytes=") {
            let (a, e) = v.trim().split_once('-').unwrap_or((v, ""));
            range = Some((a.parse::<usize>().unwrap_or(0), e.parse::<usize>().ok()));
        }
    }
    let Some((_, body)) = files.iter().find(|(n, _)| *n == target) else {
        return c.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    };
    let total = body.len();
    let (status, from, to) = match range {
        Some((a, e)) => (
            "206 Partial Content",
            a.min(total),
            e.map_or(total, |e| (e + 1).min(total)),
        ),
        None => ("200 OK", 0, total),
    };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
        to - from
    );
    if range.is_some() {
        head += &format!(
            "Content-Range: bytes {from}-{}/{total}\r\n",
            to.saturating_sub(1)
        );
    }
    head += "\r\n";
    c.write_all(head.as_bytes())?;
    let slice = &body[from..to];
    match stall_at {
        Some(at) if at < slice.len() && from == 0 => {
            c.write_all(&slice[..at])?;
            c.flush()?;
            std::thread::sleep(stall.unwrap_or(Duration::from_secs(120)));
            c.write_all(&slice[at..])?;
        }
        _ => c.write_all(slice)?,
    }
    Ok(())
}

#[test]
fn http_url_playback_sends_user_agent() {
    let f = fx!();
    let srv = serve(
        vec![("/clip.mp4", std::fs::read(&f.clip).unwrap())],
        None,
        None,
    );
    let url = format!("{}/clip.mp4", srv.url);
    let info = probe(&url).unwrap();
    assert_eq!((info.width, info.height), (320, 240));
    assert!(info.seekable);
    let src = open_source(&url, AudioTarget::default()).unwrap();
    let p = Pipeline::start(src, AudioTarget::default()).unwrap();
    let o = play_to_end(&p);
    assert_eq!(o.frames.len(), 75);
    let uas = srv.user_agents.lock().unwrap();
    assert!(
        !uas.is_empty() && uas.iter().all(|u| u == "kinora"),
        "{uas:?}"
    );
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "no Buffering events on macOS CI runners; investigate (see docs/HANDOFF.md)"
)]
fn http_stall_emits_buffering_and_recovers() {
    let f = fx!();
    let data = std::fs::read(&f.long_ts).unwrap();
    let at = data.len() * 6 / 10;
    let srv = serve(
        vec![("/long.ts", data)],
        Some(at),
        Some(Duration::from_millis(1500)),
    );
    let url = format!("{}/long.ts", srv.url);
    let opts = OpenOptions {
        stall_threshold: Duration::from_millis(250),
        ..OpenOptions::default()
    };
    let src = Box::new(FfmpegSource::open_with(&url, &opts).unwrap());
    let p = Pipeline::start(src, AudioTarget::default()).unwrap();
    let o = play_to_end(&p);
    let buf: Vec<u8> = o
        .events
        .iter()
        .filter_map(|e| match e {
            PipelineEvent::Buffering(b) => Some(*b),
            _ => None,
        })
        .collect();
    assert_eq!(buf, vec![0, 100], "events: {:?}", o.events);
    assert!(o.frames.len() >= 450, "got {} frames", o.frames.len());
}

#[test]
fn stop_never_hangs_on_stalled_network_read() {
    let f = fx!();
    let data = std::fs::read(&f.long_ts).unwrap();
    let at = data.len() * 6 / 10;
    let srv = serve(vec![("/long.ts", data)], Some(at), None); // stalls "forever"
    let url = format!("{}/long.ts", srv.url);
    let opts = OpenOptions {
        rw_timeout: Duration::from_secs(120), // only the interrupt can end the stall quickly
        stall_threshold: Duration::from_millis(250),
        ..OpenOptions::default()
    };
    let src = Box::new(FfmpegSource::open_with(&url, &opts).unwrap());
    let mut p = Pipeline::start(src, AudioTarget::default()).unwrap();
    let o = pump(&p, Duration::from_secs(10), |o| {
        o.events
            .iter()
            .any(|e| matches!(e, PipelineEvent::Buffering(0)))
    });
    assert!(
        o.events
            .iter()
            .any(|e| matches!(e, PipelineEvent::Buffering(0))),
        "no buffering event: {:?}",
        o.events
    );
    let t0 = Instant::now();
    p.stop();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "stop took {:?}",
        t0.elapsed()
    );
}

#[test]
fn open_times_out_when_server_never_answers() {
    // Accepts the connection but never replies.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        let conns: Vec<_> = l.incoming().take(4).collect();
        std::thread::sleep(Duration::from_secs(30));
        drop(conns);
    });
    let opts = OpenOptions {
        open_timeout: Duration::from_millis(700),
        ..OpenOptions::default()
    };
    let t0 = Instant::now();
    let r = FfmpegSource::open_with(&format!("http://{addr}/x.mp4"), &opts);
    assert!(r.is_err());
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "took {:?}",
        t0.elapsed()
    );
}

#[test]
#[ignore = "needs outbound routing: connects to a non-routable address"]
fn open_non_routable_address_times_out() {
    let opts = OpenOptions {
        open_timeout: Duration::from_secs(1),
        ..OpenOptions::default()
    };
    let t0 = Instant::now();
    assert!(FfmpegSource::open_with("http://10.255.255.1/", &opts).is_err());
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "took {:?}",
        t0.elapsed()
    );
}

#[test]
fn remote_playlists_cannot_reach_local_files() {
    let f = fx!();
    let local = path(&f.clip).to_string();
    let playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:3\n#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:3.0,\nfile://{local}\n#EXT-X-ENDLIST\n"
    );
    let concat = format!("ffconcat version 1.0\nfile '{local}'\n");
    let srv = serve(
        vec![
            ("/evil.m3u8", playlist.into_bytes()),
            ("/evil.ffconcat", concat.into_bytes()),
        ],
        None,
        None,
    );
    for name in ["evil.m3u8", "evil.ffconcat"] {
        let url = format!("{}/{name}", srv.url);
        let frames = match open_source(&url, AudioTarget::default()) {
            Err(_) => 0,
            Ok(src) => {
                let p = Pipeline::start(src, AudioTarget::default()).unwrap();
                pump(&p, Duration::from_secs(3), |_| false).frames.len()
            }
        };
        assert_eq!(frames, 0, "{name} must not read the local file");
    }
    // Local paths are never parsed as protocol chains.
    assert!(open_source(&format!("concat:{local}|{local}"), AudioTarget::default()).is_err());
    assert!(
        open_source(
            &format!("subfile,,start,0,end,100,,:{local}"),
            AudioTarget::default()
        )
        .is_err()
    );
}
