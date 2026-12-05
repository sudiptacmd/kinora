//! Exercises the same single-executable child entry point as the desktop app.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kinora_core::{SubtitlePayload, TrackKind};
use kinora_media::ffmpeg::FfmpegSource;
use kinora_media::remote::{self, SandboxedSource, SandboxedThumbnail};
use kinora_media::{AudioTarget, InterruptHandle, MediaSource, Pipeline, PipelineEvent};

const WAIT: Duration = Duration::from_secs(10);

fn main() {
    remote::run_if_requested();
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(OsStr::to_str) {
        Some("--benchmark") => {
            benchmark(
                Path::new(&args.next().expect("1080p fixture")),
                Path::new(&args.next().expect("4K60 fixture")),
            );
            return;
        }
        Some("--trace-decode") => {
            let path = args.next().expect("video fixture");
            eprintln!("{:?}", decode(Path::new(&path), false, true));
            return;
        }
        Some("--trace-sandbox") => {
            let path = args.next().expect("video fixture");
            eprintln!("{:?}", decode(Path::new(&path), true, true));
            return;
        }
        _ => {}
    }
    #[cfg(all(target_os = "linux", debug_assertions))]
    enforce_policy();

    if !Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
    {
        eprintln!("ffmpeg CLI unavailable; skipping decoder playback");
        return;
    }

    let dir = Fixture::new();
    let path = dir.0.join("sample.mkv");
    play_and_seek(&path);
    reader_sources(&path);
    #[cfg(target_os = "linux")]
    {
        decoder_outlives_its_setup_thread(&path);
        crash(&path);
        network(&path);
        stop_during_network_open();
    }
    let mut preview = SandboxedThumbnail::open(path.to_str().unwrap(), 120).unwrap();
    let image = preview.poster().unwrap();
    assert_eq!((image.width, image.height), (120, 68));
    assert_eq!(image.data.len(), 120 * 68 * 4);
    assert_eq!(
        preview.thumbnail_at(2_000_000).unwrap().data.len(),
        image.data.len()
    );
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("kinora-decoder-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let fixture = Self(dir);
        fs::write(
            fixture.0.join("cue.srt"),
            "1\n00:00:00,500 --> 00:00:02,000\nisolated cue\n",
        )
        .unwrap();
        fs::write(
            fixture.0.join("chapters"),
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=Chapter 1\n",
        )
        .unwrap();
        assert!(
            Command::new("ffmpeg")
                .current_dir(&fixture.0)
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-filter_threads",
                    "1",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=30:duration=4",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=4",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=880:sample_rate=48000:duration=4",
                    "-i",
                    "cue.srt",
                    "-f",
                    "ffmetadata",
                    "-i",
                    "chapters",
                    "-map",
                    "0:v",
                    "-map",
                    "1:a",
                    "-map",
                    "2:a",
                    "-map",
                    "3:s",
                    "-map_chapters",
                    "4",
                    "-c:v",
                    "mpeg4",
                    "-threads:v",
                    "2",
                    "-g",
                    "30",
                    "-c:a",
                    "pcm_s16le",
                    "-c:s",
                    "srt",
                    "sample.mkv",
                ])
                .status()
                .unwrap()
                .success()
        );
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn source(path: &Path) -> SandboxedSource {
    SandboxedSource::open_file(path, InterruptHandle::new()).unwrap()
}

#[cfg(target_os = "linux")]
fn decoder_outlives_its_setup_thread(path: &Path) {
    let path = path.to_owned();
    let source = std::thread::spawn(move || source(&path)).join().unwrap();
    let pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    assert!(pipeline.recv_video_timeout(WAIT).is_some());
}

fn play_and_seek(path: &Path) {
    let source = source(path);
    assert_eq!((source.info().width, source.info().height), (320, 180));
    assert_eq!(source.info().chapters[0].title, "Chapter 1");
    let subtitle = source
        .info()
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Subtitle)
        .unwrap()
        .id;
    let audio = source
        .info()
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .nth(1)
        .unwrap()
        .id;
    let target = AudioTarget {
        sample_rate: 44_100,
        channels: 2,
    };
    let pipeline = Pipeline::start(Box::new(source), target).unwrap();
    pipeline
        .select_track(TrackKind::Subtitle, Some(subtitle))
        .unwrap();
    pipeline.seek(0, true);
    let start = Instant::now();
    let mut video = 0;
    let mut samples = 0;
    let mut cue = false;
    while (video < 30 || samples < 4800 || !cue) && start.elapsed() < WAIT {
        if let Some(frame) = pipeline.recv_video_timeout(Duration::from_millis(2)) {
            assert_eq!((frame.width, frame.height), (320, 180));
            assert!(!frame.planes[0].data.is_empty());
            video += 1;
        }
        while let Some(chunk) = pipeline.recv_audio_timeout(Duration::ZERO) {
            assert_eq!((chunk.sample_rate, chunk.channels), (44_100, 2));
            samples += chunk.samples.len();
        }
        while let Some(event) = pipeline.try_recv_subtitle() {
            cue |= matches!(event.payload, SubtitlePayload::Text(text, _) if text.contains("isolated cue"));
        }
        for event in pipeline.events().try_iter() {
            assert!(!matches!(event, PipelineEvent::Error(_)), "{event:?}");
        }
    }
    assert!(
        video >= 30 && samples >= 4800 && cue,
        "video={video} audio={samples} cue={cue}"
    );
    pipeline
        .select_track(TrackKind::Audio, Some(audio))
        .unwrap();
    let serial = pipeline.seek(2_000_000, true);
    let start = Instant::now();
    let frame = loop {
        while pipeline.recv_audio_timeout(Duration::ZERO).is_some() {}
        if let Some(frame) = pipeline.recv_video_timeout(Duration::from_millis(5)) {
            break frame;
        }
        assert!(start.elapsed() < WAIT);
        for event in pipeline.events().try_iter() {
            assert!(!matches!(event, PipelineEvent::Error(_)), "{event:?}");
        }
    };
    assert!(frame.pts >= 2_000_000);
    assert_eq!(pipeline.serial(), serial);
    assert_eq!(pipeline.selected_track(TrackKind::Audio), Some(audio));
}

#[cfg(all(target_os = "linux", debug_assertions))]
fn enforce_policy() {
    use std::os::unix::process::ExitStatusExt;

    for operation in ["socket", "open", "landlock", "camera-memory"] {
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--decoderd-policy-test",
                &std::process::id().to_string(),
                operation,
            ])
            .status()
            .unwrap();
        if operation == "landlock" || operation == "camera-memory" {
            assert!(
                status.success(),
                "Landlock allowed opening an unrelated file: {status}"
            );
        } else {
            assert_eq!(status.signal(), Some(libc::SIGSYS), "{operation}: {status}");
        }
    }
}

#[cfg(target_os = "linux")]
fn crash(path: &Path) {
    let source = source(path);
    let pid = source.child_pid();
    let mut pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    assert!(pipeline.recv_video_timeout(WAIT).is_some());
    assert!(
        Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    let deadline = Instant::now() + WAIT;
    loop {
        let event = pipeline
            .events()
            .recv_deadline(deadline)
            .expect("decoder crash was not reported");
        if let PipelineEvent::Error(error) = event {
            assert_eq!(error, remote::DECODER_STOPPED);
            break;
        }
    }
    pipeline.stop();
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "decoder was not reaped"
    );

    let replacement = self::source(path);
    let pid = replacement.child_pid();
    let pipeline = Pipeline::start(Box::new(replacement), AudioTarget::default()).unwrap();
    assert!(pipeline.recv_video_timeout(WAIT).is_some());
    drop(pipeline);
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "normal close did not reap the decoder"
    );
}

#[cfg(target_os = "linux")]
fn network(path: &Path) {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let data = fs::read(path).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&stream);
        while {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap() != 0 && line != "\r\n"
        } {}
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            data.len()
        )
        .unwrap();
        let _ = stream.write_all(&data);
    });
    let source = SandboxedSource::open(
        &format!("http://localhost:{port}/sample.mkv"),
        InterruptHandle::new(),
    )
    .unwrap();
    let pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    assert!(pipeline.recv_video_timeout(WAIT).is_some());
    server.join().unwrap();
}

#[cfg(target_os = "linux")]
fn stop_during_network_open() {
    use std::io::Read;
    use std::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/stall.mkv", listener.local_addr().unwrap());
    let interrupt = InterruptHandle::new();
    let pending = interrupt.clone();
    let open = std::thread::spawn(move || SandboxedSource::open(&url, pending));
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + WAIT;
    let mut connection = loop {
        match listener.accept() {
            Ok((connection, _)) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "the URL worker did not connect");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("{error}"),
        }
    };
    connection.set_nonblocking(false).unwrap();
    connection.set_read_timeout(Some(WAIT)).unwrap();
    assert_ne!(connection.read(&mut [0; 32]).unwrap(), 0);
    let before = Instant::now();
    interrupt.interrupt();
    assert!(matches!(
        open.join().unwrap(),
        Err(kinora_media::MediaError::DecoderStopped)
    ));
    assert!(before.elapsed() < Duration::from_secs(2));
}

fn decode(path: &Path, isolated: bool, all: bool) -> (Duration, Duration, usize) {
    let begin = Instant::now();
    let source: Box<dyn MediaSource> = if isolated {
        Box::new(source(path))
    } else {
        let mut ff = FfmpegSource::open(path.to_str().unwrap()).unwrap();
        ff.set_hw_decode(false);
        Box::new(ff)
    };
    let pipeline = Pipeline::start(source, AudioTarget::default()).unwrap();
    let mut first = None;
    let mut frames = 0;
    let mut ended = false;
    loop {
        while pipeline.recv_audio_timeout(Duration::ZERO).is_some() {}
        if pipeline
            .recv_video_timeout(Duration::from_millis(2))
            .is_some()
        {
            first.get_or_insert_with(|| begin.elapsed());
            frames += 1;
            if !all {
                break;
            }
        }
        for event in pipeline.events().try_iter() {
            match event {
                PipelineEvent::Error(error) => panic!("{error}"),
                PipelineEvent::VideoEnded { .. } => ended = true,
                _ => {}
            }
        }
        if ended && pipeline.video_rx().is_empty() {
            break;
        }
        assert!(
            begin.elapsed() < Duration::from_secs(60),
            "decode timed out"
        );
    }
    (first.expect("no video output"), begin.elapsed(), frames)
}

fn benchmark(hd: &Path, uhd: &Path) {
    let mut baseline = Vec::new();
    let mut sandbox = Vec::new();
    for _ in 0..15 {
        baseline.push(decode(hd, false, false).0);
        sandbox.push(decode(hd, true, false).0);
    }
    baseline.sort_unstable();
    sandbox.sort_unstable();
    println!(
        "1080p first frame: in-process median {:?}, sandbox median {:?}",
        baseline[7], sandbox[7]
    );
    for isolated in [false, true] {
        let (first, elapsed, frames) = decode(uhd, isolated, true);
        println!(
            "4K60 isolated={isolated}: first={first:?}, total={elapsed:?}, frames={frames}, {:.1} fps",
            frames as f64 / elapsed.as_secs_f64()
        );
    }
}

/// A reader that serves `data` until `blocked` is set, then never returns.
struct Stalling {
    data: std::io::Cursor<Vec<u8>>,
    blocked: Arc<AtomicBool>,
}

impl Read for Stalling {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.blocked.load(Ordering::SeqCst) {
            std::thread::park_timeout(Duration::from_secs(3600));
        }
        self.data.read(buf)
    }
}

impl Seek for Stalling {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.data.seek(from)
    }
}

fn first_frame(pipeline: &Pipeline) -> kinora_core::VideoFrame {
    let start = Instant::now();
    loop {
        if let Some(frame) = pipeline.recv_video_timeout(Duration::from_millis(5)) {
            return frame;
        }
        assert!(start.elapsed() < WAIT, "no frame");
        for event in pipeline.events().try_iter() {
            assert!(!matches!(event, PipelineEvent::Error(_)), "{event:?}");
        }
    }
}

/// Plays through the sandbox from a parent-held reader: in memory, from a file, with random seeks.
fn reader_sources(path: &Path) {
    let data = fs::read(path).unwrap();
    let len = data.len() as u64;
    let readers: [(&str, Box<dyn kinora_media::ReadSeek + Send>, Option<u64>); 3] = [
        (
            "cursor",
            Box::new(std::io::Cursor::new(data.clone())),
            Some(len),
        ),
        ("file", Box::new(fs::File::open(path).unwrap()), Some(len)),
        (
            "unsized",
            Box::new(std::io::Cursor::new(data.clone())),
            None,
        ),
    ];
    for (label, reader, size) in readers {
        let source =
            SandboxedSource::open_reader(reader, Some("sample.mkv"), size, InterruptHandle::new())
                .unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(
            (source.info().width, source.info().height),
            (320, 180),
            "{label}"
        );
        let pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
        assert_eq!(first_frame(&pipeline).width, 320);
        let mut random = 0x2545_f491u32;
        for _ in 0..6 {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            let to = i64::from(random % 3_500) * 1_000;
            let serial = pipeline.seek(to, true);
            let frame = first_frame(&pipeline);
            assert!(frame.pts >= to, "{label}: seek to {to} gave {}", frame.pts);
            assert_eq!(pipeline.serial(), serial);
        }
    }

    // A reader that blocks before the open completes: interrupt must not wait for it.
    let blocked = Arc::new(AtomicBool::new(true));
    let stalled = Stalling {
        data: std::io::Cursor::new(data.clone()),
        blocked: Arc::clone(&blocked),
    };
    let interrupt = InterruptHandle::new();
    let pending = interrupt.clone();
    let open = std::thread::spawn(move || {
        SandboxedSource::open_reader(Box::new(stalled), None, Some(len), pending)
    });
    std::thread::sleep(Duration::from_millis(500));
    let before = Instant::now();
    interrupt.interrupt();
    assert!(matches!(
        open.join().unwrap(),
        Err(kinora_media::MediaError::DecoderStopped)
    ));
    assert!(
        before.elapsed() < Duration::from_secs(2),
        "interrupt waited for the reader"
    );

    // A reader that stalls mid-playback: stop must not wait for it either.
    let blocked = Arc::new(AtomicBool::new(false));
    let stalled = Stalling {
        data: std::io::Cursor::new(data),
        blocked: Arc::clone(&blocked),
    };
    let source =
        SandboxedSource::open_reader(Box::new(stalled), None, Some(len), InterruptHandle::new())
            .unwrap();
    let pid = source.child_pid();
    let mut pipeline = Pipeline::start(Box::new(source), AudioTarget::default()).unwrap();
    first_frame(&pipeline);
    blocked.store(true, Ordering::SeqCst);
    pipeline.seek(3_000_000, true);
    std::thread::sleep(Duration::from_millis(300));
    let before = Instant::now();
    pipeline.stop();
    assert!(
        before.elapsed() < Duration::from_secs(2),
        "stop waited for the reader"
    );
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "decoder was not reaped"
    );
    let _ = pid;
}
