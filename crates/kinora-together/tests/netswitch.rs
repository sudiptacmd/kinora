//! A host that moves to a new endpoint mid-room, and guests that rejoin on their own. Loopback
//! only: nothing here reaches a public relay.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kinora_core::PlaybackState;
use kinora_together::{
    ChangeKind, GuestHandle, GuestUiEvent, HostHandle, HostUiEvent, LinkState, NetworkMode,
    TogetherService,
};

const TIMEOUT: Duration = Duration::from_secs(60);

thread_local! {
    /// Host events this test has consumed, for the timeout dump.
    static HOST_LOG: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn next_host(host: &HostHandle) -> Option<HostUiEvent> {
    let event = host.try_recv()?;
    HOST_LOG.with(|log| log.borrow_mut().push(format!("{event:?}")));
    Some(event)
}
const BLOCK: usize = 256 * 1024;

struct TestFile(PathBuf);

impl TestFile {
    fn new(data: &[u8]) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "kinora-netswitch-{}-{}.bin",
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

fn movie_bytes(blocks: usize) -> Vec<u8> {
    (0..blocks * BLOCK + 9)
        .map(|index| ((index / BLOCK * 37 + index % 239) % 251) as u8)
        .collect()
}

/// Poll `probe` until it yields; on timeout panic naming the step and dumping the guest's state.
fn wait_for<T>(
    label: &str,
    guest: Option<&GuestHandle>,
    mut probe: impl FnMut() -> Option<T>,
) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            start.elapsed() < TIMEOUT,
            "timed out after {:?} waiting for: {label}; guest link {:?}, epoch {}, buffered {:?}, latest sync {:?}; host events so far: {:?}",
            start.elapsed(),
            guest.map(GuestHandle::link_state),
            guest.map_or(0, GuestHandle::reconnect_epoch),
            guest.map(GuestHandle::buffered_ranges),
            guest.and_then(GuestHandle::latest_sync),
            HOST_LOG.with(|log| log.borrow().clone()),
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Host a file and join it with auto-reconnect on, answering the one approval prompt.
fn room(blocks: usize) -> (TestFile, HostHandle, GuestHandle, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("kinora-netswitch-cache-{}", std::process::id()));
    kinora_together::prefetch::set_cache_dir(dir);
    let data = movie_bytes(blocks);
    let file = TestFile::new(&data);
    let host_service = TogetherService::with_network(NetworkMode::Loopback);
    // Two hours of "movie" in a few MiB: the whole file is within the default prefetch.
    let host = host_service.host(&file.0, 7_200_000_000).unwrap();
    let guest_service =
        TogetherService::with_network(NetworkMode::Loopback).with_auto_reconnect(true);
    let pending = guest_service.join_async(host.ticket(), None).unwrap();
    let request = wait_for(
        "the join request prompt on the host",
        None,
        || match next_host(&host) {
            Some(HostUiEvent::JoinRequest { peer, .. }) => Some(peer),
            _ => None,
        },
    );
    assert!(host.approve(request));
    let guest = pending.wait().unwrap();
    wait_for("the host's Joined event", Some(&guest), || {
        matches!(next_host(&host), Some(HostUiEvent::Joined { .. })).then_some(())
    });
    (file, host, guest, data)
}

/// Read from the connection's reader. The reader must stay alive: dropping it stops prefetch.
fn read_some(reader: &mut kinora_together::RemoteFile, len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    reader.read_exact(&mut out).unwrap();
    out
}

#[test]
fn a_moved_host_brings_guests_back_with_state_cache_and_no_second_prompt() {
    let (_file, host, guest, data) = room(40);
    let id_before = guest.room().participant_id().expect("a seat");
    let mut reader = guest.take_remote_reader().expect("a reader");
    assert_eq!(read_some(&mut reader, 1000), data[..1000]);
    // Wait until a good part of the movie is on disk.
    wait_for(
        "the guest to buffer part of the movie",
        Some(&guest),
        || {
            let ranges = guest.buffered_ranges();
            (ranges.first().is_some_and(|r| r.1 > 600_000_000)).then_some(())
        },
    );
    let before = guest.buffered_ranges();
    let first_sync = host
        .broadcast_sync(PlaybackState::Playing, 41_000_000, 1.0)
        .unwrap();
    wait_for("the first sync to reach the guest", Some(&guest), || {
        (guest.latest_sync() == Some(first_sync)).then_some(())
    });
    host.send_chat("before the move").unwrap();
    wait_for(
        "the pre-move chat to reach the guest",
        Some(&guest),
        || match guest.try_recv() {
            Some(GuestUiEvent::Chat(text)) => (text == "before the move").then_some(()),
            _ => None,
        },
    );
    assert_eq!(guest.link_state(), LinkState::Connected);
    assert_eq!(guest.reconnect_epoch(), 0);
    let old_ticket = host.current_ticket().unwrap();

    let moved_at = Instant::now();
    let change = host.restart_endpoint_async().unwrap().wait().unwrap();
    assert_eq!(change.kind, ChangeKind::Rebound);
    assert_ne!(
        change.ticket, old_ticket,
        "a new socket means a new address"
    );
    assert_eq!(host.current_ticket().unwrap(), change.ticket);

    // The guest comes back by itself.
    wait_for(
        "the guest to reconnect after the move (reconnect_epoch 1)",
        Some(&guest),
        || (guest.reconnect_epoch() == 1).then_some(()),
    );
    let stall = moved_at.elapsed();
    println!("rebind stall (host move to guest reconnected): {stall:?}");
    assert!(stall < Duration::from_secs(10), "{stall:?}");
    assert_eq!(guest.link_state(), LinkState::Connected);

    // The host saw the guest leave and come straight back: same seat, no approval prompt.
    let mut saw_joined = false;
    let mut saw_network = false;
    wait_for(
        "the host to report the guest rejoined and the network change",
        Some(&guest),
        || {
            while let Some(event) = next_host(&host) {
                match event {
                    HostUiEvent::JoinRequest { .. } => {
                        panic!("a returning guest must not be asked again")
                    }
                    HostUiEvent::Joined { .. } => saw_joined = true,
                    HostUiEvent::NetworkChanged(change) => {
                        assert_eq!(change.kind, ChangeKind::Rebound);
                        saw_network = true;
                    }
                    _ => {}
                }
            }
            (saw_joined && saw_network).then_some(())
        },
    );
    assert_eq!(guest.room().participant_id(), Some(id_before));
    let roster = host.room().subscribe().borrow().participants.clone();
    assert_eq!(roster.iter().filter(|p| p.id == id_before).count(), 1);

    // Playback state, chat and the prefetch cache survive; the reader is new but the data is not.
    assert_eq!(guest.latest_sync().map(|s| s.pos_us), Some(41_000_000));
    let after = guest.buffered_ranges();
    assert!(
        after.first().map(|r| r.1) >= before.first().map(|r| r.1),
        "the cache was dropped: {before:?} -> {after:?}"
    );
    drop(reader);
    let mut reader = guest
        .take_remote_reader()
        .expect("a new reader after the move");
    assert_eq!(read_some(&mut reader, 5000), data[..5000]);
    let second_sync = host
        .broadcast_sync(PlaybackState::Paused, 50_000_000, 1.0)
        .unwrap();
    wait_for(
        "the post-move sync to reach the guest",
        Some(&guest),
        || (guest.latest_sync() == Some(second_sync)).then_some(()),
    );
    host.send_chat("after the move").unwrap();
    wait_for(
        "the post-move chat to reach the guest",
        Some(&guest),
        || match guest.try_recv() {
            Some(GuestUiEvent::Chat(text)) => (text == "after the move").then_some(()),
            Some(GuestUiEvent::Disconnected) => panic!("the room did not end"),
            _ => None,
        },
    );
    guest.send_chat("from the guest").unwrap();
    wait_for(
        "the guest's chat to reach the host",
        Some(&guest),
        || match next_host(&host) {
            Some(HostUiEvent::Chat { text, .. }) => (text == "from the guest").then_some(()),
            _ => None,
        },
    );
}

#[test]
fn two_moves_in_a_row_still_end_up_connected() {
    let (_file, host, guest, _data) = room(8);
    for round in 1..=2 {
        host.restart_endpoint_async().unwrap().wait().unwrap();
        wait_for("the guest to reconnect (round)", Some(&guest), || {
            (guest.reconnect_epoch() == round).then_some(())
        });
        assert_eq!(guest.link_state(), LinkState::Connected);
    }
}

#[test]
fn a_guest_that_leaves_stays_gone_and_a_host_that_stops_ends_the_room() {
    let (_file, host, guest, _data) = room(4);
    guest.leave().unwrap();
    wait_for("the host to see the guest leave", None, || {
        matches!(next_host(&host), Some(HostUiEvent::Left { .. })).then_some(())
    });

    // A host that ends the room tells its guests, who must not try to come back.
    let (_file, host, guest, _data) = room(4);
    host.stop();
    wait_for("the guest to see Disconnected", Some(&guest), || {
        matches!(guest.try_recv(), Some(GuestUiEvent::Disconnected)).then_some(())
    });
    assert_eq!(guest.link_state(), LinkState::Lost);
    assert_eq!(guest.reconnect_epoch(), 0);
}

#[test]
fn loopback_sessions_cannot_switch_network() {
    let (_file, host, _guest, _data) = room(2);
    let error = host
        .set_network_async(
            NetworkMode::DirectOnly,
            kinora_together::RelayChoice::Nearest,
        )
        .unwrap()
        .wait()
        .unwrap_err();
    assert!(
        matches!(error, kinora_together::Error::Configuration(_)),
        "{error}"
    );
}
