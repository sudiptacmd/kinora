use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kinora_core::PlaybackState;
use kinora_together::{
    Error, GuestOptions, GuestSession, HostEvent, HostSession, JoinMode, NetworkMode,
    SocialMessage, fingerprint::fingerprint, local_time_us,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const BLOCK: usize = 256 * 1024;
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

struct TestFile(PathBuf);

impl TestFile {
    fn new(data: &[u8]) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "kinora-together-{}-{}.bin",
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

#[tokio::test]
async fn streams_and_seeks_over_direct_iroh() {
    let mut state = 87_265_019_u32;
    let data: Vec<_> = (0..6 * 1024 * 1024 + 41)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    let file = TestFile::new(&data);
    let (approval_tx, mut requests) = mpsc::channel(1);
    let host = HostSession::bind(&file.0, 5_000_000, NetworkMode::Loopback, move |request| {
        let approval_tx = approval_tx.clone();
        async move {
            let (respond, decision) = oneshot::channel();
            if approval_tx.send((request, respond)).await.is_err() {
                return false;
            }
            decision.await.unwrap_or(false)
        }
    })
    .await
    .unwrap();
    let mut events = host.subscribe_events();
    let initial = host
        .broadcast_sync(PlaybackState::Paused, 2_000_000, 1.0, local_time_us())
        .unwrap();

    let ticket = host.ticket().unwrap();
    let joining = tokio::spawn(async move {
        GuestSession::connect(
            &ticket,
            GuestOptions {
                network: NetworkMode::Loopback,
                cache_capacity: 6 * BLOCK,
                ..GuestOptions::default()
            },
        )
        .await
    });
    let (request, respond) = timeout(TEST_TIMEOUT, requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(!joining.is_finished());
    assert_eq!(request.mode, JoinMode::Stream);
    respond.send(true).unwrap();
    let mut guest = timeout(TEST_TIMEOUT, joining)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(guest.mode(), JoinMode::Stream);
    assert_eq!(guest.file_meta(), host.file_meta());
    assert!(guest.clock_estimate().offset_us.unsigned_abs() < 1_000_000);
    let HostEvent::Joined(approved) = timeout(TEST_TIMEOUT, events.recv()).await.unwrap().unwrap()
    else {
        panic!("expected approval event");
    };
    assert_eq!(approved, request);

    let mut sync = guest.subscribe_sync();
    assert_eq!(
        *timeout(TEST_TIMEOUT, sync.wait_for(Option::is_some))
            .await
            .unwrap()
            .unwrap(),
        Some(initial)
    );
    let updated = host
        .broadcast_sync(PlaybackState::Playing, 2_500_000, 1.25, local_time_us())
        .unwrap();
    assert_eq!(
        *timeout(
            TEST_TIMEOUT,
            sync.wait_for(|current| *current == Some(updated))
        )
        .await
        .unwrap()
        .unwrap(),
        Some(updated)
    );

    let mut social = guest.subscribe_social();
    let reaction = SocialMessage::Reaction("👍".into());
    host.send_social(reaction.clone()).unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, social.recv()).await.unwrap().unwrap(),
        reaction
    );
    let chat = SocialMessage::Chat("ready".into());
    guest.send_social(chat.clone()).unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, events.recv()).await.unwrap().unwrap(),
        HostEvent::Social {
            peer: approved.peer,
            message: chat
        }
    );

    let mut remote = guest.take_remote_file().unwrap();
    assert!(guest.take_remote_file().is_none());
    tokio::task::spawn_blocking(move || {
        assert_eq!(remote.len(), data.len() as u64);

        // Read beyond the configured cache to exercise eviction and refetches.
        let mut first = vec![0; 9 * BLOCK + 27];
        remote.read_exact(&mut first).unwrap();
        assert_eq!(first, data[..first.len()]);

        let end_pos = remote.seek(SeekFrom::End(-99)).unwrap() as usize;
        let mut tail = Vec::new();
        remote.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data[end_pos..]);
        assert_eq!(remote.read(&mut [0; 1]).unwrap(), 0);

        remote.seek(SeekFrom::Start(BLOCK as u64)).unwrap();
        let pos = remote.seek(SeekFrom::Current(-17)).unwrap() as usize;
        let mut crossing = [0; 301];
        remote.read_exact(&mut crossing).unwrap();
        assert_eq!(&crossing, &data[pos..pos + crossing.len()]);

        assert!(remote.seek(SeekFrom::Start(0)).is_ok());
        assert!(remote.seek(SeekFrom::Current(-1)).is_err());
        assert_eq!(remote.stream_position().unwrap(), 0);
        remote.seek(SeekFrom::End(19)).unwrap();
        assert_eq!(remote.read(&mut [0; 1]).unwrap(), 0);
    })
    .await
    .unwrap();

    guest.leave().await.unwrap();
    assert_eq!(
        timeout(TEST_TIMEOUT, events.recv()).await.unwrap().unwrap(),
        HostEvent::Left(approved.peer)
    );
}

#[tokio::test]
async fn original_prefetch_keeps_filling_while_the_decoder_waits() {
    const CUSHION_BLOCKS: usize = 12;
    let data: Vec<u8> = (0..24 * BLOCK)
        .map(|index| ((index / BLOCK * 37 + index % 251) % 251) as u8)
        .collect();
    let file = TestFile::new(&data);
    let host = HostSession::bind(&file.0, 18_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let mut guest = GuestSession::connect(
        &host.ticket().unwrap(),
        GuestOptions {
            network: NetworkMode::Loopback,
            read_timeout: Duration::from_secs(3),
            ..GuestOptions::default()
        },
    )
    .await
    .unwrap();
    let mut remote = guest.take_remote_file().unwrap();
    let (mut remote, first) = tokio::task::spawn_blocking(move || {
        let mut first = vec![0; BLOCK];
        remote.read_exact(&mut first).unwrap();
        (remote, first)
    })
    .await
    .unwrap();
    assert_eq!(first, data[..BLOCK]);

    // The decoder stops reading. Background downloads must fill more than one batch
    // of range requests and publish a contiguous cushion at the current cursor.
    timeout(TEST_TIMEOUT, async {
        loop {
            let quality = guest.quality();
            assert!(quality.reads_in_flight <= 8);
            if quality.buffered_ahead_bytes >= (CUSHION_BLOCKS * BLOCK) as u64 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("Original did not finish prefetching while the decoder was idle");

    guest.connection().close(0u8.into(), b"test outage");
    let buffered = tokio::task::spawn_blocking(move || {
        let mut buffered = vec![0; CUSHION_BLOCKS * BLOCK];
        remote.read_exact(&mut buffered).unwrap();
        buffered
    })
    .await
    .unwrap();
    assert_eq!(buffered, data[BLOCK..(CUSHION_BLOCKS + 1) * BLOCK]);
}

#[tokio::test]
async fn approval_is_required_and_matching_identity_enables_sync_only() {
    let file = TestFile::new(b"example media");
    let identity = fingerprint(&file.0).unwrap();
    let host = HostSession::bind(&file.0, 1, NetworkMode::Loopback, |request| async move {
        request.mode == JoinMode::SyncOnly
    })
    .await
    .unwrap();
    let ticket = host.ticket().unwrap();
    let mut wrong_identity = identity;
    wrong_identity.fingerprint[0] ^= 1;
    let mut options = GuestOptions {
        network: NetworkMode::Loopback,
        local_file: Some(wrong_identity),
        ..GuestOptions::default()
    };
    assert!(matches!(
        timeout(TEST_TIMEOUT, GuestSession::connect(&ticket, options))
            .await
            .unwrap(),
        Err(Error::JoinRejected)
    ));

    options.local_file = Some(identity);
    let mut guest = timeout(TEST_TIMEOUT, GuestSession::connect(&ticket, options))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(guest.mode(), JoinMode::SyncOnly);
    assert!(guest.take_remote_file().is_none());
    guest.leave().await.unwrap();
}

#[tokio::test]
async fn clock_is_refreshed_and_quality_reports_a_direct_route() {
    let file = TestFile::new(&vec![5; 300_000]);
    let host = HostSession::bind(&file.0, 1, NetworkMode::Loopback, |_| async { true })
        .await
        .unwrap();
    let ticket = host.ticket().unwrap();
    let mut guest = timeout(
        TEST_TIMEOUT,
        GuestSession::connect(
            &ticket,
            GuestOptions {
                network: NetworkMode::Loopback,
                clock_refresh: Duration::from_millis(100),
                ..GuestOptions::default()
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let mut clock = guest.subscribe_clock();
    for _ in 0..3 {
        timeout(TEST_TIMEOUT, clock.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(clock.borrow().offset_us.abs() < 100_000);
    }
    let quality = guest.quality();
    assert_eq!(quality.route, kinora_together::Route::Direct);
    assert_eq!(quality.read_errors, 0);

    // Reads past the cache budget fail fast once cancelled, even mid-session.
    let mut remote = guest.take_remote_file().unwrap();
    let canceller = remote.canceller();
    tokio::task::spawn_blocking(move || {
        let mut byte = [0; 1];
        remote.read_exact(&mut byte).unwrap();
        canceller.cancel();
        assert!(canceller.is_cancelled());
        assert_eq!(
            remote.read(&mut byte).unwrap_err().kind(),
            std::io::ErrorKind::ConnectionAborted
        );
    })
    .await
    .unwrap();
    guest.leave().await.unwrap();
}

/// Send one hand-built frame on a fresh range stream and report whether the host
/// answered with data (true) or tore the connection down (false).
async fn raw_range(guest: &GuestSession, offset: u64, len: u32) -> bool {
    use kinora_together::protocol::{Message, Range, encode_frame};
    // Encode a valid request, then patch in the (possibly invalid) values.
    let mut frame = encode_frame(&Message::RangeV2(Range { offset: 0, len: 1 }, true)).unwrap();
    frame.truncate(frame.len() - 3); // drop the offset, length, and urgency
    let varint = |mut value: u64| {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    };
    frame.extend(varint(offset));
    frame.extend(varint(u64::from(len)));
    frame.push(1); // urgent
    let body = (frame.len() - 4) as u32;
    frame[..4].copy_from_slice(&body.to_be_bytes());

    let connection = guest.connection();
    let Ok((mut send, mut recv)) = connection.open_bi().await else {
        return false;
    };
    if send.write_all(&frame).await.is_err() || send.finish().is_err() {
        return false;
    }
    let mut first = [0; 1];
    matches!(
        timeout(TEST_TIMEOUT, recv.read(&mut first)).await.unwrap(),
        Ok(Some(1))
    )
}

#[tokio::test]
async fn host_refuses_oversized_and_out_of_file_ranges() {
    let file = TestFile::new(&vec![9u8; 1_000_000]);
    let join = |host: &HostSession| {
        let ticket = host.ticket().unwrap();
        async move {
            GuestSession::connect(
                &ticket,
                GuestOptions {
                    network: NetworkMode::Loopback,
                    ..GuestOptions::default()
                },
            )
            .await
            .unwrap()
        }
    };
    let host = HostSession::bind(&file.0, 1, NetworkMode::Loopback, |_| async { true })
        .await
        .unwrap();

    // A well-formed in-file request works.
    let guest = join(&host).await;
    assert!(raw_range(&guest, 999_000, 1000).await);
    // Over 4 MiB, past the end of the file, and overflowing offsets all end the
    // session; nothing outside the shared file is ever served.
    for (offset, len) in [(0, 4 * 1024 * 1024 + 1), (999_001, 1000), (u64::MAX, 8)] {
        let guest = join(&host).await;
        assert!(!raw_range(&guest, offset, len).await, "{offset} {len}");
        timeout(TEST_TIMEOUT, guest.disconnected()).await.unwrap();
    }

    // Sync-only guests may not open range streams at all.
    let identity = fingerprint(&file.0).unwrap();
    let mut options = GuestOptions {
        network: NetworkMode::Loopback,
        local_file: Some(identity),
        ..GuestOptions::default()
    };
    options.clock_refresh = Duration::from_secs(60);
    let sync_only = GuestSession::connect(&host.ticket().unwrap(), options)
        .await
        .unwrap();
    assert_eq!(sync_only.mode(), JoinMode::SyncOnly);
    assert!(!raw_range(&sync_only, 0, 10).await);
    timeout(TEST_TIMEOUT, sync_only.disconnected())
        .await
        .unwrap();
}

fn cache_dir() -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("kinora-together-cache-test-{}", std::process::id()));
    kinora_together::prefetch::set_cache_dir(dir.clone());
    dir
}

#[tokio::test]
async fn guest_fetches_the_whole_movie_to_disk_and_reports_ranges() {
    let dir = cache_dir();
    let data: Vec<u8> = (0..60 * BLOCK + 7)
        .map(|index| ((index / BLOCK * 31 + index % 241) % 251) as u8)
        .collect();
    let file = TestFile::new(&data);
    // Two hours for 15 MiB: the average bitrate is tiny, so a one-minute limit is under a block.
    let host = HostSession::bind(&file.0, 7_200_000_000, NetworkMode::Loopback, |_| async {
        true
    })
    .await
    .unwrap();
    let mut guest = GuestSession::connect(
        &host.ticket().unwrap(),
        GuestOptions {
            network: NetworkMode::Loopback,
            // Far smaller than the movie: only the disk cache can hold all of it.
            cache_capacity: 10 * BLOCK,
            read_timeout: Duration::from_secs(5),
            prefetch: kinora_together::PrefetchConfig::minutes(1),
            ..GuestOptions::default()
        },
    )
    .await
    .unwrap();
    // The host answers the feature bit; only then does deep prefetch start.
    timeout(TEST_TIMEOUT, async {
        while !guest.prefetch_status().unwrap().host_supported {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let mut remote = guest.take_remote_file().unwrap();
    let (mut remote, first) = tokio::task::spawn_blocking(move || {
        let mut first = vec![0; BLOCK];
        remote.read_exact(&mut first).unwrap();
        (remote, first)
    })
    .await
    .unwrap();
    assert_eq!(first, data[..BLOCK]);
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Blocks arrive in parallel and out of order, so a snapshot may still have gaps.
    let limited = guest.buffered_ranges();
    assert_eq!(limited.first().map(|range| range.0), Some(0));
    assert!(
        guest.prefetch_status().unwrap().cached_bytes < (30 * BLOCK) as u64,
        "a one-minute limit stays near the playhead"
    );

    // Lift the limit live: everything from the playhead on arrives and stays.
    guest.set_prefetch(kinora_together::PrefetchConfig::unlimited());
    timeout(TEST_TIMEOUT, async {
        while guest.prefetch_status().unwrap().cached_bytes < data.len() as u64 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the whole movie was not fetched");
    let ranges = guest.buffered_ranges();
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].0, 0);
    assert!(ranges[0].1 > 7_190_000_000, "{ranges:?}");

    // A seek into data fetched long ago reads from disk, even with the host gone.
    guest.connection().close(0u8.into(), b"test outage");
    let (tail, mid) = tokio::task::spawn_blocking(move || {
        let mut mid = vec![0; 3 * BLOCK];
        remote.seek(SeekFrom::Start(20 * BLOCK as u64 + 5)).unwrap();
        remote.read_exact(&mut mid).unwrap();
        let mut tail = Vec::new();
        remote.seek(SeekFrom::Start(55 * BLOCK as u64)).unwrap();
        remote.read_to_end(&mut tail).unwrap();
        (tail, mid)
    })
    .await
    .unwrap();
    assert_eq!(mid, data[20 * BLOCK + 5..23 * BLOCK + 5]);
    assert_eq!(tail, data[55 * BLOCK..]);
    drop(guest);
    // Leaving the session clears the cache (a cut-off guest would keep it for a reconnect).
    let _ = dir;
}
