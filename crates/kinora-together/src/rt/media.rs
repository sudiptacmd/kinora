use std::time::Duration;

use bytes::Bytes;
use iroh::endpoint::{Connection, RecvStream};
use kinora_core::rt::{EncodedVideoFrame, KeyframeRequest, ParticipantId, PriorityClass};
use tokio::io::AsyncReadExt;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until};

use super::Room;
use crate::protocol::ClosedReason;
use crate::protocol::media::{
    VIDEO_HEADER_SIZE, decode_audio, decode_video_header, encode_video_header,
};
use crate::session::require_end;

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
            let _ = self.connection.send_datagram(wire);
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
) {
    let outbound = send_video(connection, &room, remote, io.keyframes_out, io.deltas_out);
    let inbound = receive_video(connection, &room, remote);
    let voice = async {
        while let Ok(data) = connection.read_datagram().await {
            if let Ok(packet) = decode_audio(&data) {
                room.incoming_audio(remote, packet, data.len());
            }
        }
    };
    tokio::select! {
        _ = outbound => {}
        _ = inbound => {}
        _ = voice => {}
        _ = connection.closed() => {}
    }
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

async fn receive_video(connection: &Connection, room: &Room, remote: Option<ParticipantId>) {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            stream = connection.accept_uni(), if tasks.len() < IN_FLIGHT_VIDEO => {
                let Ok(stream) = stream else { return };
                tasks.spawn(read_video(room.clone(), remote, stream, Instant::now()));
            }
        }
    }
}

async fn read_video(
    room: Room,
    remote: Option<ParticipantId>,
    mut stream: RecvStream,
    started: Instant,
) {
    let mut wire = [0; VIDEO_HEADER_SIZE];
    let mut changes = room.subscribe();
    let Ok(Ok(_)) = tokio::time::timeout_at(
        started + Duration::from_millis(250),
        AsyncReadExt::read_exact(&mut stream, &mut wire),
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
                room.incoming_video(remote, EncodedVideoFrame { header, payload: payload.into() }, deadline);
                return;
            }
        }
    }
    let _ = stream.stop(1u8.into());
}
