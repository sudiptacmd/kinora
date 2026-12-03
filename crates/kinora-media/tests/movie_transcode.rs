//! Tests the encoder and the real decoder worker without sockets or media devices.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use bytes::Bytes;
use kinora_core::TrackKind;
use kinora_core::rt::Tier;
use kinora_core::rt::movie::{
    MOVIE_GOP_US, MovieAudio, MovieChunk, MovieEncode, MovieEncoder, MovieTracks,
};
use kinora_media::remote::{self, SandboxedSource};
use kinora_media::transcode::{NO_HW_ENV, Transcoder};
use kinora_media::{AudioTarget, InterruptHandle, MediaSource, Pipeline};

fn main() {
    remote::run_if_requested();
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--measure")) {
        let path = args.next().expect("1080p fixture");
        measure(Path::new(&path));
        return;
    }
    if !Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("ffmpeg CLI is unavailable; skipping movie fixtures");
        return;
    }
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let path = tmp.join(format!("movie-transcode-{}.mkv", std::process::id()));
    let _fixture = Fixture(path.clone());
    let generated = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x480:rate=30:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=6",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "mpeg4",
            "-threads:v",
            "2",
            "-g",
            "30",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(&path)
        .status()
        .unwrap();
    assert!(generated.success());
    let mut encoder = Transcoder::probe(&path).unwrap();
    let no_hw = std::env::var_os(NO_HW_ENV).is_some_and(|v| !v.is_empty() && v != "0");
    let Some(name) = encoder.encoder_name(Tier::P360) else {
        eprintln!("FFmpeg has no usable movie encoder; skipping round-trip");
        return;
    };
    eprintln!("360p probe selected {name}");
    if name == "libvpx-vp9" {
        assert_eq!(encoder.encoder_name(Tier::P480), Some("libvpx-vp9"));
        eprintln!("No usable hardware encoder; hardware test skipped");
    }
    if no_hw {
        assert_eq!(encoder.candidates(Tier::P360), [name], "software only");
        assert_eq!(name, "libvpx-vp9");
    }
    assert_eq!(encoder.encoder_name(Tier::P720), None, "never upscale");
    let (init, fragments) = encode(
        &encoder,
        &path,
        MovieEncode {
            tier: Tier::P360,
            start_us: 0,
            tracks: MovieTracks {
                video: None,
                audio: MovieAudio::Track(2),
            },
        },
    );
    assert_eq!(
        fragments.len(),
        3,
        "one independent fragment every two seconds"
    );
    play_fragment(&init, &fragments[1], MOVIE_GOP_US, 880);
    let (init, fragments) = encode(
        &encoder,
        &path,
        MovieEncode {
            tier: Tier::P360,
            start_us: 3_100_000,
            tracks: MovieTracks {
                video: None,
                audio: MovieAudio::Track(1),
            },
        },
    );
    assert_eq!(fragments.len(), 2);
    play_fragment(&init, &fragments[0], 3_100_000, 440);
    // A candidate that cannot open must fall back to the next one without surfacing an error.
    encoder.prefer_unprobed(Tier::P360, "h264_does_not_exist");
    assert_eq!(
        encoder.encoder_name(Tier::P360),
        Some("h264_does_not_exist")
    );
    let (init, fragments) = encode(
        &encoder,
        &path,
        MovieEncode {
            tier: Tier::P360,
            start_us: 0,
            tracks: MovieTracks {
                video: None,
                audio: MovieAudio::Track(2),
            },
        },
    );
    assert_eq!(fragments.len(), 3, "fallback encoder produced the session");
    play_fragment(&init, &fragments[1], MOVIE_GOP_US, 880);
    if !no_hw {
        // CI without GPUs covers the software path through a child run with hardware disabled.
        let status = Command::new(std::env::current_exe().unwrap())
            .env(NO_HW_ENV, "1")
            .status()
            .unwrap();
        assert!(status.success(), "software-only run failed");
    }
}

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn encode(encoder: &Transcoder, path: &Path, request: MovieEncode) -> (Bytes, Vec<Bytes>) {
    let mut init = Bytes::new();
    let mut fragments = Vec::new();
    encoder
        .encode(path, request, &AtomicBool::new(false), &mut |chunk| {
            match chunk {
                MovieChunk::Init(bytes) => init = bytes,
                MovieChunk::Fragment(bytes) => fragments.push(bytes),
            }
            true
        })
        .unwrap();
    assert_eq!(init.get(4..8), Some(b"ftyp".as_slice()));
    assert!(!fragments.is_empty());
    assert!(
        fragments
            .iter()
            .all(|fragment| fragment.get(4..8) == Some(b"moof".as_slice()))
    );
    (init, fragments)
}

fn play_fragment(init: &[u8], fragment: &[u8], start_us: i64, hz: usize) {
    let bytes = [init, fragment].concat();
    let mut source = SandboxedSource::open_live_reader(
        Box::new(Cursor::new(bytes)),
        start_us,
        InterruptHandle::new(),
    )
    .unwrap();
    assert_eq!(source.info().height, 360);
    assert!(!source.info().seekable);
    assert!(source.info().duration.is_none());
    assert!(source.seek(0, true).is_err());
    assert!(source.select_track(TrackKind::Audio, None).is_err());
    let pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    let started = Instant::now();
    let mut frames = Vec::new();
    let mut samples = Vec::new();
    while started.elapsed() < Duration::from_secs(5) {
        if let Some(f) = pipeline.recv_video_timeout(Duration::from_millis(10)) {
            frames.push(f.pts);
        }
        while let Some(a) = pipeline.recv_audio_timeout(Duration::ZERO) {
            samples.extend(a.samples.as_chunks::<2>().0.iter().map(|frame| frame[0]));
        }
        if frames.len() >= 58 && samples.len() > 85_000 {
            break;
        }
    }
    assert!(frames.len() >= 58, "decoded {} frames", frames.len());
    assert!(
        frames[0].abs_diff(start_us) < 40_000,
        "PTS {:?}, boundary {start_us}",
        frames.first()
    );
    assert!(frames.windows(2).all(|w| w[0] < w[1]));
    assert!(
        samples.len() > 85_000,
        "decoded {} audio samples",
        samples.len()
    );
    let crossings = samples
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count();
    let found_hz = crossings * 48_000 / samples.len();
    assert!(
        found_hz.abs_diff(hz) < 20,
        "{found_hz} Hz, expected {hz} Hz"
    );
}

fn measure(path: &Path) {
    let encoder = Transcoder::probe(path).unwrap();
    let tiers = [Tier::P360, Tier::P480];
    let names = tiers.map(|tier| {
        encoder
            .encoder_name(tier)
            .expect("benchmark tier available")
    });
    eprintln!("encoders {names:?}");
    let start = Instant::now();
    #[cfg(target_os = "linux")]
    let ticks_before = cpu_ticks();
    std::thread::scope(|scope| {
        for tier in tiers {
            let encoder = &encoder;
            scope.spawn(move || {
                let mut fragments = 0;
                let mut bytes = 0;
                encoder
                    .encode(
                        path,
                        MovieEncode {
                            tier,
                            start_us: 0,
                            tracks: MovieTracks {
                                video: None,
                                audio: MovieAudio::Default,
                            },
                        },
                        &AtomicBool::new(false),
                        &mut |chunk| {
                            if let MovieChunk::Fragment(chunk) = chunk {
                                fragments += 1;
                                bytes += chunk.len();
                            }
                            true
                        },
                    )
                    .unwrap();
                eprintln!("{tier:?} produced {fragments} fragments and {bytes} bytes");
            });
        }
    });
    eprintln!("Two concurrent tiers completed in {:?}", start.elapsed());
    #[cfg(target_os = "linux")]
    eprintln!(
        "Two-tier encode used {} CPU clock ticks",
        cpu_ticks() - ticks_before
    );
}

#[cfg(target_os = "linux")]
fn cpu_ticks() -> u64 {
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    let (_, fields) = stat.rsplit_once(')').unwrap();
    fields
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(|field| field.parse::<u64>().unwrap())
        .sum()
}
