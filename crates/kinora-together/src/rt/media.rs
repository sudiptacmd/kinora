use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream};
use kinora_core::rt::{EncodedVideoFrame, KeyframeRequest, ParticipantId, PriorityClass};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};

use super::Room;
use super::movie::{GuestMovie, MOVIE_CHUNK_TAG, read_movie_chunk};
use crate::protocol::ClosedReason;
use crate::protocol::media::{
    VIDEO_HEADER_SIZE, decode_audio, decode_video_header, encode_video_header,
};
use crate::session::require_end;

static VOICE_PACKETS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static VOICE_MAX_GAP_US: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static VOICE_SENT: AtomicU64 = AtomicU64::new(0);
static VOICE_SEND_NO_ROOM: AtomicU64 = AtomicU64::new(0);
static VOICE_SEND_ERR: AtomicU64 = AtomicU64::new(0);
static VOICE_DECODE_ERR: AtomicU64 = AtomicU64::new(0);

/// Voice datagrams that reached this process, and the longest silence between two of them since
/// the last call. Measured where they come off the wire, so a stalled player does not hide a gap.
/// For the throttled-link checks; nothing leaves the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceArrivals {
    /// Voice packets received so far.
    pub packets: u64,
    /// Longest gap between consecutive packets since the previous call, in milliseconds.
    pub max_gap_ms: u64,
    /// Voice packets handed to the connection to send.
    pub sent: u64,
    /// Voice packets not sent because the connection had no datagram room for them.
    pub send_no_room: u64,
    /// Voice packets the connection refused.
    pub send_errors: u64,
    /// Datagrams received that were not valid voice packets.
    pub decode_errors: u64,
}

fn arrivals(side: usize) -> VoiceArrivals {
    VoiceArrivals {
        packets: VOICE_PACKETS[side].load(Ordering::Relaxed),
        max_gap_ms: VOICE_MAX_GAP_US[side].swap(0, Ordering::Relaxed) / 1000,
        sent: VOICE_SENT.load(Ordering::Relaxed),
        send_no_room: VOICE_SEND_NO_ROOM.load(Ordering::Relaxed),
        send_errors: VOICE_SEND_ERR.load(Ordering::Relaxed),
        decode_errors: VOICE_DECODE_ERR.load(Ordering::Relaxed),
    }
}

/// Read (and reset) the voice arrival gap of whichever side this process is (a guest hears the
/// host, the host hears its guests).
pub fn voice_arrivals() -> VoiceArrivals {
    let (guest, host) = (arrivals(0), arrivals(1));
    VoiceArrivals {
        packets: guest.packets + host.packets,
        max_gap_ms: guest.max_gap_ms.max(host.max_gap_ms),
        ..guest
    }
}

/// Voice reaching guests from the host, and voice reaching the host from guests, separately
/// (for tests that run both in one process). Each gap is the longest since the previous call.
pub fn voice_arrivals_by_direction() -> (VoiceArrivals, VoiceArrivals) {
    (arrivals(0), arrivals(1))
}

const CAMERA_PROBE_TAG: u8 = 4;
const CAMERA_PROBE_BYTES: usize = 8 * 1024;
const CAMERA_PROBE_EVERY: Duration = Duration::from_secs(3);
const CAMERA_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

const IN_FLIGHT_VIDEO: usize = 8;
const VIDEO_QUEUE: usize = 8;

#[derive(Debug)]
pub(crate) struct VideoSend {
    pub frame: EncodedVideoFrame,
    pub deadline: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct PeerLink {
    pub connection: Connection,
    pub keyframes: mpsc::Sender<KeyframeRequest>,
    keyframes_out: mpsc::Sender<VideoSend>,
    deltas_out: mpsc::Sender<VideoSend>,
    closing: watch::Sender<Option<ClosedReason>>,
}

#[derive(Debug)]
pub(crate) struct IoSide {
    pub keyframes: mpsc::Receiver<KeyframeRequest>,
    pub closing: watch::Receiver<Option<ClosedReason>>,
    pub media: MediaIo,
}

#[derive(Debug)]
pub(crate) struct MediaIo {
    keyframes_out: mpsc::Receiver<VideoSend>,
    deltas_out: mpsc::Receiver<VideoSend>,
}

impl PeerLink {
    pub(crate) fn new(connection: Connection) -> (Self, IoSide) {
        let (keyframes_out, key_out) = mpsc::channel(VIDEO_QUEUE);
        let (deltas_out, delta_out) = mpsc::channel(VIDEO_QUEUE);
        let (keyframes, requests) = mpsc::channel(VIDEO_QUEUE);
        let (close, closing) = watch::channel(None);
        (
            Self {
                connection,
                keyframes,
                keyframes_out,
                deltas_out,
                closing: close,
            },
            IoSide {
                keyframes: requests,
                closing,
                media: MediaIo {
                    keyframes_out: key_out,
                    deltas_out: delta_out,
                },
            },
        )
    }

    pub(crate) fn send_audio(&self, wire: Bytes) {
        if self
            .connection
            .max_datagram_size()
            .is_some_and(|size| wire.len() <= size.min(1000))
        {
            match self.connection.send_datagram(wire) {
                Ok(()) => VOICE_SENT.fetch_add(1, Ordering::Relaxed),
                Err(_) => VOICE_SEND_ERR.fetch_add(1, Ordering::Relaxed),
            };
        } else {
            VOICE_SEND_NO_ROOM.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn send_video(&self, video: VideoSend) {
        let queue = if video.frame.header.keyframe {
            &self.keyframes_out
        } else {
            &self.deltas_out
        };
        let _ = queue.try_send(video);
    }

    pub(crate) fn close(&self, reason: ClosedReason) {
        self.closing.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(reason);
            true
        });
    }
}

pub(crate) async fn run_media(
    connection: &Connection,
    room: Room,
    remote: Option<ParticipantId>,
    io: MediaIo,
    movie: Option<&GuestMovie>,
) {
    let outbound = send_video(connection, &room, remote, io.keyframes_out, io.deltas_out);
    let inbound = receive_media(connection, &room, remote, movie);
    let voice = async {
        let mut last: Option<Instant> = None;
        while let Ok(data) = connection.read_datagram().await {
            let Ok(packet) = decode_audio(&data) else {
                VOICE_DECODE_ERR.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            {
                let now = Instant::now();
                let side = usize::from(remote.is_some());
                if let Some(last) = last.replace(now) {
                    let gap = now.duration_since(last).as_micros() as u64;
                    VOICE_MAX_GAP_US[side].fetch_max(gap, Ordering::Relaxed);
                }
                VOICE_PACKETS[side].fetch_add(1, Ordering::Relaxed);
                #[cfg(all(test, feature = "ffmpeg-tests"))]
                room.record_test_voice(now);
                if remote.is_none() {
                    room.record_received_av(
                        data.len() as u64 + super::qos::VOICE_WIRE_OVERHEAD_BYTES,
                    );
                }
                room.incoming_audio(remote, packet, data.len());
            }
        }
    };
    tokio::select! {
        _ = probe_camera_link(connection, &room, remote) => {}
        _ = outbound => {}
        _ = inbound => {}
        _ = voice => {}
        _ = connection.closed() => {}
    }
}

async fn probe_camera_link(connection: &Connection, room: &Room, remote: Option<ParticipantId>) {
    let mut ticks = tokio::time::interval(CAMERA_PROBE_EVERY);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if !room.should_probe(remote) {
            continue;
        }
        let mut payload = [0; CAMERA_PROBE_BYTES + 1];
        payload[0] = CAMERA_PROBE_TAG;
        let Ok(Ok(mut send)) =
            tokio::time::timeout(CAMERA_PROBE_TIMEOUT, connection.open_uni()).await
        else {
            continue;
        };
        let _ = send.set_priority(PriorityClass::MoviePrefetch.value());
        let sent = tokio::time::timeout(CAMERA_PROBE_TIMEOUT, async {
            #[cfg(test)]
            {
                send.write_all(&payload[..1]).await.ok()?;
                for chunk in payload[1..].chunks(super::qos::RANGE_CHUNK_BYTES) {
                    room.test_link().pace(chunk.len()).await;
                    send.write_all(chunk).await.ok()?;
                }
            }
            #[cfg(not(test))]
            send.write_all(&payload).await.ok()?;
            send.finish().ok()?;
            send.stopped().await.ok()?;
            Some(())
        })
        .await;
        if !matches!(sent, Ok(Some(()))) {
            let _ = send.reset(1u8.into());
        }
    }
}

async fn read_camera_probe(room: &Room, remote: Option<ParticipantId>, stream: &mut RecvStream) {
    if !room.accept_probe(remote) {
        let _ = stream.stop(1u8.into());
        return;
    }
    let started = Instant::now();
    let mut payload = [0; CAMERA_PROBE_BYTES];
    let done = tokio::time::timeout(CAMERA_PROBE_TIMEOUT, async {
        AsyncReadExt::read_exact(stream, &mut payload).await?;
        Ok::<_, std::io::Error>(())
    })
    .await;
    let bps = match done {
        Ok(Ok(())) => {
            (CAMERA_PROBE_BYTES as f64 * 8.0 / started.elapsed().as_secs_f64().max(0.001)) as u64
        }
        _ => {
            let _ = stream.stop(1u8.into());
            // An unfinished probe cannot support even the low camera tier.
            1
        }
    };
    room.camera_probe(remote, bps);
}

async fn send_video(
    connection: &Connection,
    room: &Room,
    remote: Option<ParticipantId>,
    mut keyframes: mpsc::Receiver<VideoSend>,
    mut deltas: mpsc::Receiver<VideoSend>,
) {
    let mut tasks = JoinSet::new();
    let mut delta_tasks = 0;
    loop {
        tokio::select! {
            biased;
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                if matches!(result, Ok(false)) {
                    delta_tasks -= 1;
                }
            }
            Some(frame) = keyframes.recv(), if tasks.len() < IN_FLIGHT_VIDEO => {
                tasks.spawn(write_video(connection.clone(), room.clone(), remote, frame));
            }
            Some(frame) = deltas.recv(), if tasks.len() < IN_FLIGHT_VIDEO && delta_tasks < IN_FLIGHT_VIDEO - 1 => {
                tasks.spawn(write_video(connection.clone(), room.clone(), remote, frame));
                delta_tasks += 1;
            }
            _ = connection.closed() => return,
        }
    }
}

async fn write_video(
    connection: Connection,
    room: Room,
    to: Option<ParticipantId>,
    video: VideoSend,
) -> bool {
    let frame = video.frame;
    let header = frame.header;
    let mut changes = room.subscribe();
    if video.deadline <= Instant::now() || !room.allow_outbound_video(to, &header) {
        return header.keyframe;
    }
    let Ok(wire) = encode_video_header(&header, frame.payload.len()) else {
        return header.keyframe;
    };
    let Ok(Ok(mut send)) = tokio::time::timeout_at(video.deadline, connection.open_uni()).await
    else {
        return header.keyframe;
    };
    let _ = send.set_priority(PriorityClass::for_video(&header).value());
    let invalidated = async {
        loop {
            if !room.allow_outbound_video(to, &header) || changes.changed().await.is_err() {
                return;
            }
        }
    };
    let writing = async {
        send.write_all(&wire).await.ok()?;
        #[cfg(test)]
        for chunk in frame.payload.chunks(super::qos::RANGE_CHUNK_BYTES) {
            room.test_link().pace(chunk.len()).await;
            send.write_all(chunk).await.ok()?;
        }
        #[cfg(not(test))]
        send.write_all(&frame.payload).await.ok()?;
        send.finish().ok()?;
        send.stopped().await.ok()
    };
    // Keep the stream until acknowledged. A completed write can still be queued in QUIC.
    tokio::select! {
        biased;
        _ = invalidated => { let _ = send.reset(1u8.into()); }
        _ = sleep_until(video.deadline) => { let _ = send.reset(1u8.into()); }
        _ = writing => {}
    }
    header.keyframe
}

async fn receive_media(
    connection: &Connection,
    room: &Room,
    remote: Option<ParticipantId>,
    movie: Option<&GuestMovie>,
) {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            stream = connection.accept_uni(), if tasks.len() < IN_FLIGHT_VIDEO => {
                let Ok(stream) = stream else { return };
                tasks.spawn(read_stream(room.clone(), remote, stream, movie.cloned()));
            }
        }
    }
}

async fn read_stream(
    room: Room,
    remote: Option<ParticipantId>,
    mut stream: RecvStream,
    movie: Option<GuestMovie>,
) {
    let started = Instant::now();
    let deadline = started + Duration::from_millis(250);
    let mut wire = [0; VIDEO_HEADER_SIZE];
    if !matches!(
        tokio::time::timeout_at(
            deadline,
            AsyncReadExt::read_exact(&mut stream, &mut wire[..1])
        )
        .await,
        Ok(Ok(1)),
    ) {
        let _ = stream.stop(1u8.into());
        return;
    }
    if wire[0] == CAMERA_PROBE_TAG {
        read_camera_probe(&room, remote, &mut stream).await;
        return;
    }
    if wire[0] == MOVIE_CHUNK_TAG {
        if let Some(movie) = &movie
            && read_movie_chunk(movie, &mut stream).await.is_ok()
        {
            return;
        }
        let _ = stream.stop(1u8.into());
        return;
    }
    let mut changes = room.subscribe();
    let Ok(Ok(_)) = tokio::time::timeout_at(
        started + Duration::from_millis(250),
        AsyncReadExt::read_exact(&mut stream, &mut wire[1..]),
    )
    .await
    else {
        let _ = stream.stop(1u8.into());
        return;
    };
    let Ok((header, len)) = decode_video_header(&wire) else {
        let _ = stream.stop(1u8.into());
        return;
    };
    if !room.admit_header(remote, &header, len) {
        let _ = stream.stop(1u8.into());
        return;
    }

    let deadline = started + super::qos::video_lifetime(header.keyframe);
    let invalidated = async {
        loop {
            if !room.allow_inbound_video(&header) || changes.changed().await.is_err() {
                return;
            }
        }
    };
    let receive = async {
        let mut payload = vec![0; len];
        AsyncReadExt::read_exact(&mut stream, &mut payload)
            .await
            .ok()?;
        require_end(&mut stream).await.ok()?;
        Some(payload)
    };
    tokio::select! {
        biased;
        _ = invalidated => {}
        _ = sleep_until(deadline) => {}
        payload = receive => {
            if let Some(payload) = payload {
                if remote.is_none() {
                    room.record_received_av(super::qos::stream_wire_bytes((VIDEO_HEADER_SIZE + len) as u64));
                }
                room.incoming_video(remote, EncodedVideoFrame { header, payload: payload.into() }, deadline);
                return;
            }
        }
    }
    let _ = stream.stop(1u8.into());
}
