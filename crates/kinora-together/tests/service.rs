//! End-to-end tests of the synchronous facade over loopback iroh (no relay).

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kinora_core::PlaybackState;
use kinora_together::{
    Error, GuestHandle, GuestUiEvent, HostHandle, HostUiEvent, JoinMode, LocalPlayback,
    NetworkMode, Route, SyncAction, TogetherService, local_time_us,
};

const TIMEOUT: Duration = Duration::from_secs(20);

struct TestFile(PathBuf);

impl TestFile {
    fn new(data: &[u8]) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "kinora-service-{}-{}.bin",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        );
        let path = Self(std::env::temp_dir().join(name));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path.0)
            .unwrap()
            .write_all(data)
            .unwrap();
        path
    }
}

impl Drop for TestFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn random_bytes(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn service() -> TogetherService {
    TogetherService::with_network(NetworkMode::Loopback)
}

fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(start.elapsed() < TIMEOUT, "timed out waiting for event");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Start a join and answer the host's prompt. Returns the guest result.
fn join_with(
    host: &HostHandle,
    candidate: Option<PathBuf>,
    allow: bool,
) -> Result<GuestHandle, Error> {
    let pending = service().join_async(host.ticket(), candidate).unwrap();
    let request = wait_for(|| match host.try_recv() {
        Some(HostUiEvent::JoinRequest { peer, mode }) => Some((peer, mode)),
        _ => None,
    });
    assert!(!pending_done(&pending), "join must wait for approval");
    let answered = if allow {
        host.approve(request.0)
    } else {
        host.deny(request.0)
    };
    assert!(answered);
    pending.wait()
}

fn pending_done<T>(pending: &kinora_together::Pending<T>) -> bool {
    // The wake channel holds a signal only once the result is ready.
    !pending.wake().is_empty()
}

#[test]
fn guest_reads_whole_file_with_random_seeks_and_chat_sync_work() {
    let data = random_bytes(5 * 1024 * 1024 + 123, 7);
    let file = TestFile::new(&data);
    let host = service().host(&file.0, 60_000_000).unwrap();
    assert!(host.ticket().starts_with("kinora1-"));
    assert!(host.bandwidth_warning(u64::MAX).is_none());
    // 5 MiB over 60 s is ~0.7 Mbit/s.
    assert!(host.bandwidth_warning(500_000).is_some());

    // A denied guest never gets the file.
    let denied = join_with(&host, None, false);
    assert!(matches!(denied, Err(Error::JoinRejected)), "{denied:?}");

    let guest = join_with(&host, None, true).unwrap();
    assert_eq!(guest.mode(), JoinMode::Stream);
    assert_eq!(guest.file_meta(), host.file_meta());
    let HostUiEvent::Joined { peer, mode } = wait_for(|| host.try_recv()) else {
        panic!("expected Joined");
    };
    assert_eq!(mode, JoinMode::Stream);
    assert_eq!(host.guests(), [peer]);

    // Host broadcasts state; guest receives it through the event queue.
    let sent = host
        .broadcast_sync(PlaybackState::Playing, 1_000_000, 1.0)
        .unwrap();
    let got = wait_for(|| match guest.try_recv() {
        Some(GuestUiEvent::Sync(sync)) if sync.seq == sent.seq => Some(sync),
        _ => None,
    });
    assert_eq!(got, sent);

    // Chat both ways and reactions.
    guest.send_chat("hello host").unwrap();
    let chat = wait_for(|| match host.try_recv() {
        Some(HostUiEvent::Chat { peer, text }) => Some((peer, text)),
        _ => None,
    });
    assert_eq!(chat, (peer, "hello host".to_owned()));
    host.send_chat("hi guest").unwrap();
    host.send_reaction("🎉").unwrap();
    let mut seen = Vec::new();
    wait_for(|| {
        match guest.try_recv() {
            Some(GuestUiEvent::Chat(text)) => seen.push(text),
            Some(GuestUiEvent::Reaction(text)) => seen.push(text),
            _ => {}
        }
        (seen.len() == 2).then_some(())
    });
    assert_eq!(seen, ["hi guest", "🎉"]);
    assert!(guest.send_chat("   ").is_err());

    // Quality on loopback is a direct path.
    let quality = guest.quality();
    assert_eq!(quality.route, Route::Direct);
    assert!(quality.path_rtt.is_some());

    // Read the file through std Read + Seek with random seeks.
    let mut reader = guest.take_remote_reader().unwrap();
    assert!(guest.take_remote_reader().is_none());
    let len = data.len();
    let reader = std::thread::spawn(move || {
        let mut state = 12_345_u32;
        let mut next = move |bound: usize| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as usize % bound
        };
        let mut buf = vec![0; 300_000];
        for _ in 0..40 {
            let start = next(len);
            let want = next(buf.len()).min(len - start);
            reader.seek(SeekFrom::Start(start as u64)).unwrap();
            reader.read_exact(&mut buf[..want]).unwrap();
            assert_eq!(&buf[..want], &data[start..start + want], "at {start}");
        }
        // Then sequentially, the whole file.
        reader.seek(SeekFrom::Start(0)).unwrap();
        let mut all = Vec::new();
        reader.read_to_end(&mut all).unwrap();
        assert_eq!(all, data);
        reader
    })
    .join()
    .unwrap();
    let quality = guest.quality();
    assert!(quality.download_bps > 0);
    assert_eq!(quality.read_errors, 0);
    drop(reader);

    guest.leave().unwrap();
    wait_for(|| match host.try_recv() {
        Some(HostUiEvent::Left { peer: gone }) => Some(gone),
        _ => None,
    });
    assert!(host.guests().is_empty());
    host.stop();
}

#[test]
fn identical_local_copy_joins_sync_only_and_converges() {
    let data = random_bytes(700_000, 3);
    let host_file = TestFile::new(&data);
    let guest_file = TestFile::new(&data);
    let other = TestFile::new(&random_bytes(700_000, 4));
    let host = service().host(&host_file.0, 10_000_000).unwrap();

    let guest = join_with(&host, Some(guest_file.0.clone()), true).unwrap();
    assert_eq!(guest.mode(), JoinMode::SyncOnly);
    assert!(guest.take_remote_reader().is_none());
    assert!(guest.bandwidth_warning().is_none());
    let HostUiEvent::Joined { mode, .. } = wait_for(|| host.try_recv()) else {
        panic!("expected Joined");
    };
    assert_eq!(mode, JoinMode::SyncOnly);

    // A different file with the same size streams instead.
    let streaming = join_with(&host, Some(other.0.clone()), true).unwrap();
    assert_eq!(streaming.mode(), JoinMode::Stream);
    streaming.leave().unwrap();

    // Host plays; the guest's player is 150 ms behind. Run a real-time simulated
    // player that applies the returned actions and check it converges.
    let host_pos = 2_000_000;
    let sent = host
        .broadcast_sync(PlaybackState::Playing, host_pos, 1.0)
        .unwrap();
    wait_for(|| guest.latest_sync().filter(|s| s.seq == sent.seq));
    let offset = guest.quality().clock.offset_us;
    // Loopback shares a process clock, so the offset is tiny.
    assert!(offset.abs() < 20_000, "offset {offset}");
    let target_now = || host_pos + (local_time_us() - sent.host_time_us);
    let mut local = LocalPlayback {
        pos_us: target_now() - 150_000,
        playing: true,
        rate: 1.0,
    };
    let actions = guest.sync_actions(local);
    assert!(
        matches!(actions.as_slice(), [SyncAction::NudgeRate(r)] if *r > 1.0),
        "{actions:?}"
    );
    let mut last = Instant::now();
    let started = Instant::now();
    loop {
        for action in guest.sync_actions(local) {
            match action {
                SyncAction::NudgeRate(r) | SyncAction::SetRate(r) => local.rate = r,
                SyncAction::HardSeek(pos) => local.pos_us = pos,
                SyncAction::MirrorPlayback { playing } => local.playing = playing,
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        local.pos_us += (last.elapsed().as_micros() as f64 * local.rate) as i64;
        last = Instant::now();
        if (target_now() - local.pos_us).abs() < 20_000 {
            break;
        }
        assert!(started.elapsed() < TIMEOUT, "never converged: {local:?}");
    }
    // A gross error produces a seek to the extrapolated host position.
    let behind = LocalPlayback {
        pos_us: 0,
        playing: true,
        rate: 1.0,
    };
    assert!(matches!(
        guest.sync_actions(behind).as_slice(),
        [SyncAction::HardSeek(_)]
    ));

    // Pause is mirrored.
    host.broadcast_sync(PlaybackState::Paused, 5_000_000, 1.0)
        .unwrap();
    wait_for(|| {
        guest
            .latest_sync()
            .filter(|s| s.state == PlaybackState::Paused)
    });
    let actions = guest.sync_actions(LocalPlayback {
        pos_us: 5_000_000,
        playing: true,
        rate: 1.0,
    });
    assert_eq!(actions, [SyncAction::MirrorPlayback { playing: false }]);
    guest.leave().unwrap();
}

#[test]
fn invalid_tickets_fail_fast_and_cancelled_reads_abort() {
    assert!(TogetherService::validate_ticket("nonsense").is_err());
    assert!(service().join_async("kinora1-aaaa", None).is_err());
    assert!(service().join("", None).is_err());

    let data = random_bytes(2 * 1024 * 1024, 11);
    let file = TestFile::new(&data);
    let host = service().host(&file.0, 1_000_000).unwrap();
    assert!(TogetherService::validate_ticket(host.ticket()).is_ok());
    let guest = join_with(&host, None, true).unwrap();
    let mut reader = guest.take_remote_reader().unwrap();
    let canceller = guest.read_canceller().unwrap();
    let mut byte = [0; 1];
    reader.read_exact(&mut byte).unwrap();
    canceller.cancel();
    let error = reader
        .seek(SeekFrom::Start(1_900_000))
        .and_then(|_| reader.read(&mut byte));
    assert_eq!(
        error.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionAborted
    );
}
