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
