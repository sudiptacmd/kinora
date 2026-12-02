//! Plays a remotely streamed file through kinora-media's FFmpeg backend. Only built
//! with `--features ffmpeg-tests`; skips (passes) when the `ffmpeg` CLI is missing.
#![cfg(feature = "ffmpeg-tests")]

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use kinora_media::{AudioTarget, Pipeline, open_source_reader};
use kinora_together::{HostUiEvent, NetworkMode, TogetherService};

#[test]
fn guest_decodes_video_frames_from_the_remote_reader() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("remote-clip.mp4");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-nostdin", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=3")
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
        ])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .args(["-movflags", "+faststart"])
        .arg(&path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !made {
        eprintln!("ffmpeg CLI cannot make a fixture: skipping");
        return;
    }

    let service = TogetherService::with_network(NetworkMode::Loopback);
    let host = service.host(&path, 3_000_000).unwrap();
    let pending = service.join_async(host.ticket(), None).unwrap();
    let peer = loop {
        if let Some(HostUiEvent::JoinRequest { peer, .. }) = host.try_recv() {
            break peer;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(host.approve(peer));
    let guest = pending.wait().unwrap();

    let meta = guest.file_meta().clone();
    let reader = guest.take_remote_reader().unwrap();
    let source = open_source_reader(Box::new(reader), Some(&meta.name), Some(meta.size)).unwrap();
    let pipeline = Pipeline::start(source, AudioTarget::default()).unwrap();
    assert_eq!(pipeline.info().width, 320);
    let mut frames = 0;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while frames < 50 && std::time::Instant::now() < deadline {
        // Audio must be drained too, or the demuxer backs up behind it.
        while pipeline.recv_audio_timeout(Duration::ZERO).is_some() {}
        if pipeline
            .recv_video_timeout(Duration::from_millis(100))
            .is_some()
        {
            frames += 1;
        }
    }
    assert!(frames >= 50, "decoded only {frames} frames");
    drop(pipeline);
}
