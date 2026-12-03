use std::time::Instant;

use bytes::Bytes;
use crossbeam_channel::Receiver;
use kinora_core::rt::consts::{CAM_CAP_ENFORCE_FACTOR, MAX_PARTICIPANTS, OPUS_FRAME_MS};
use kinora_core::rt::{
    AudioPacket, EncodedVideoFrame, KeyframeRequest, LinkStats, MediaKind, MediaTransport,
    ParticipantId, RtError, RtResult, Subscription, VideoFrameHeader,
};

use super::{Data, Role, Room, guest_message, legacy};
use crate::protocol::media::{encode_audio, encode_video_header};
use crate::protocol::{JoinMode, Message};
use crate::rt::media::{PeerLink, VideoSend};
use crate::rt::{link_stats, qos};

// A route describes where one room-local stream should go. Today peer links
// all go through the host; local delivery uses the same subscription check.
enum MediaRoute<'a> {
    Local,
    Peer(ParticipantId, &'a PeerLink),
}

impl Room {
    pub(crate) fn incoming_audio(
        &self,
        source: Option<ParticipantId>,
        mut packet: AudioPacket,
        wire_size: usize,
    ) {
        let mut data = self.data();
        if let Some(source) = source {
            if packet.sender != source || !data.can_publish(source, MediaKind::Voice) {
                return;
            }
            let Ok(peer) = data.peer_mut(source) else {
                return;
            };
            let now = Instant::now();
            if !peer
                .voice_frames
                .allow(1_200.0 / f64::from(OPUS_FRAME_MS), 8.0, 1.0, now)
                || !peer.voice.allow(8_000.0, 1_600.0, wire_size as f64, now)
            {
                return;
            }
            packet.sender = source;
            if let Ok(wire) = encode_audio(&packet) {
                self.relay_audio(&data, packet, wire);
            }
        } else if data
            .id()
            .is_some_and(|id| data.accepts(id, packet.sender, MediaKind::Voice))
            && data.can_publish(packet.sender, MediaKind::Voice)
        {
            self.0.audio.push(packet);
        }
    }

    fn relay_audio(&self, data: &Data, packet: AudioPacket, wire: Bytes) {
        for route in data.routes(packet.sender, MediaKind::Voice) {
            match route {
                MediaRoute::Local => self.0.audio.push(packet.clone()),
                MediaRoute::Peer(_, link) => link.send_audio(wire.clone()),
            }
        }
    }

    pub(crate) fn admit_header(
        &self,
        source: Option<ParticipantId>,
        header: &VideoFrameHeader,
        len: usize,
    ) -> bool {
        let mut data = self.data();
        let Some(source) = source else {
            return data
                .id()
                .is_some_and(|id| data.accepts(id, header.sender, MediaKind::Camera))
                && data.valid_video(header);
        };
        if header.sender != source || !data.valid_video(header) {
            return false;
        }
        let budget = data.cam_budget(source);
        let kbps = budget.max_kbps.unwrap_or(budget.tier.target_kbps());
        let rate = f64::from(kbps) * CAM_CAP_ENFORCE_FACTOR * 125.0;
        let Ok(peer) = data.peer_mut(source) else {
            return false;
        };
        let now = Instant::now();
        peer.frames.allow(
            f64::from(budget.tier.fps()) * CAM_CAP_ENFORCE_FACTOR,
            4.0,
            1.0,
            now,
        ) && peer.video.allow(rate, rate, len as f64, now)
    }

    pub(crate) fn incoming_video(
        &self,
        from: Option<ParticipantId>,
        frame: EncodedVideoFrame,
        deadline: tokio::time::Instant,
    ) {
        let data = self.data();
        if !data.valid_video(&frame.header) {
            return;
        }
        if from.is_some() {
            self.relay_video(&data, frame, deadline);
        } else if data
            .id()
            .is_some_and(|id| data.accepts(id, frame.header.sender, MediaKind::Camera))
        {
            self.0.video.push(frame);
        }
    }

    fn relay_video(&self, data: &Data, frame: EncodedVideoFrame, deadline: tokio::time::Instant) {
        for route in data.routes(frame.header.sender, MediaKind::Camera) {
            match route {
                MediaRoute::Local => self.0.video.push(frame.clone()),
                MediaRoute::Peer(id, link) if self.route_video(data, id, &frame.header) => {
                    link.send_video(VideoSend {
                        frame: frame.clone(),
                        deadline,
                    });
                }
                MediaRoute::Peer(_, _) => {}
            }
        }
    }

    fn route_video(&self, data: &Data, to: ParticipantId, header: &VideoFrameHeader) -> bool {
        let Role::Host(host) = &data.role else {
            return true;
        };
        let Some(peer) = host.peers.get(&to) else {
            return false;
        };
        data.accepts(to, header.sender, MediaKind::Camera)
            && qos::video_tier(
                peer.participant.route_quality,
                if peer.mode == JoinMode::Stream {
                    self.0.movie_bps
                } else {
                    0
                },
                data.snapshot.participants.len(),
            )
            .is_some_and(|tier| header.tier <= tier)
    }

    pub(crate) fn allow_inbound_video(&self, header: &VideoFrameHeader) -> bool {
        let data = self.data();
        data.valid_video(header)
            && (matches!(data.role, Role::Host(_))
                || data
                    .id()
                    .is_some_and(|id| data.accepts(id, header.sender, MediaKind::Camera)))
    }

    pub(crate) fn allow_outbound_video(
        &self,
        to: Option<ParticipantId>,
        header: &VideoFrameHeader,
    ) -> bool {
        let data = self.data();
        data.valid_video(header) && to.is_none_or(|id| self.route_video(&data, id, header))
    }
}

impl Data {
    fn routes(
        &self,
        sender: ParticipantId,
        kind: MediaKind,
    ) -> impl Iterator<Item = MediaRoute<'_>> {
        let local = self
            .accepts(ParticipantId::HOST, sender, kind)
            .then_some(MediaRoute::Local);
        let peers = match &self.role {
            Role::Host(host) => Some(host.peers.values()),
            Role::Guest(_) => None,
        };
        local.into_iter().chain(
            peers
                .into_iter()
                .flatten()
                .filter(move |peer| self.accepts(peer.participant.id, sender, kind))
                .map(|peer| MediaRoute::Peer(peer.participant.id, &peer.link)),
        )
    }
}

impl MediaTransport for Room {
    fn send_audio(&self, mut packet: AudioPacket) -> RtResult<()> {
        let data = self.data();
        data.check_open()?;
        packet.sender = data.id().ok_or_else(legacy)?;
        if !data.can_publish(packet.sender, MediaKind::Voice) {
            return Err(RtError::Denied(
                "microphone is off or disabled by the host".into(),
            ));
        }
        let wire = encode_audio(&packet).map_err(|e| RtError::Other(e.to_string()))?;
        match &data.role {
            Role::Host(_) => self.relay_audio(&data, packet, wire),
            Role::Guest(guest) => guest.link.send_audio(wire),
        }
        Ok(())
    }

    fn send_video(&self, mut frame: EncodedVideoFrame) -> RtResult<()> {
        let data = self.data();
        data.check_open()?;
        frame.header.sender = data.id().ok_or_else(legacy)?;
        if !data.valid_video(&frame.header) {
            return Err(RtError::Denied(
                "camera is off or the frame exceeds its camera budget".into(),
            ));
        }
        encode_video_header(&frame.header, frame.payload.len())
            .map_err(|e| RtError::Other(e.to_string()))?;
        let deadline = qos::video_deadline(frame.header.keyframe);
        match &data.role {
            Role::Host(_) => self.relay_video(&data, frame, deadline),
            Role::Guest(guest) => {
                guest.link.send_video(VideoSend { frame, deadline });
            }
        }
        Ok(())
    }

    fn audio_rx(&self) -> Receiver<AudioPacket> {
        self.0.audio.rx.clone()
    }

    fn video_rx(&self) -> Receiver<EncodedVideoFrame> {
        self.0.video.rx.clone()
    }

    fn set_subscriptions(&self, items: Vec<Subscription>) -> RtResult<()> {
        if items.len() > MAX_PARTICIPANTS * 3 {
            return Err(RtError::Other("too many subscriptions".into()));
        }
        let mut data = self.data();
        data.check_open()?;
        let items = data.validate_subscriptions(items);
        if let Role::Guest(guest) = &data.role {
            guest_message(guest, Message::Subscribe(items.clone()))?;
        }
        data.subscriptions = items;
        self.0.changes.send_modify(|_| {});
        Ok(())
    }

    fn request_keyframe(&self, req: KeyframeRequest) -> RtResult<()> {
        let data = self.data();
        data.check_open()?;
        if let Role::Guest(guest) = &data.role {
            return guest_message(guest, Message::KeyframeRequest(req));
        }
        drop(data);
        self.keyframe(ParticipantId::HOST, req);
        Ok(())
    }

    fn keyframe_requests(&self) -> Receiver<KeyframeRequest> {
        self.0.keyframes.rx.clone()
    }

    fn stats(&self) -> LinkStats {
        let data = self.data();
        match &data.role {
            Role::Host(_) => data
                .snapshot
                .participants
                .iter()
                .skip(1)
                .map(|p| p.route_quality)
                .max_by_key(|p| p.rtt_ms)
                .unwrap_or_default(),
            Role::Guest(guest) => {
                let goodput = guest
                    .id
                    .and_then(|id| data.participant(id))
                    .map_or(0, |p| p.route_quality.goodput_bps);
                link_stats(&guest.link.connection, goodput)
            }
        }
    }
}
