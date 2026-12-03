//! Bounded real-time headers. The relay treats codec payloads as opaque.

use bytes::Bytes;
use kinora_core::rt::consts::{
    MAX_AUDIO_DATAGRAM, MAX_VIDEO_HEIGHT, MAX_VIDEO_PAYLOAD, MAX_VIDEO_WIDTH,
};
use kinora_core::rt::{
    AudioFlags, AudioPacket, CamTier, EncodedVideoFrame, ParticipantId, VideoCodec,
    VideoFrameHeader,
};

use super::ProtocolError;

const AUDIO_HEADER: usize = 9;
/// Size in bytes of a camera frame header.
pub const VIDEO_HEADER_SIZE: usize = 24;

/// Encode a complete voice datagram, including the nine-byte header.
pub fn encode_audio(packet: &AudioPacket) -> Result<Bytes, ProtocolError> {
    if packet.opus.is_empty() || packet.opus.len() > MAX_AUDIO_DATAGRAM - AUDIO_HEADER {
        return Err(ProtocolError::Invalid("voice datagram size"));
    }
    let mut bytes = Vec::with_capacity(AUDIO_HEADER + packet.opus.len());
    bytes.extend([1, packet.sender.0]);
    bytes.extend(packet.seq.to_be_bytes());
    bytes.extend(packet.ts_20ms.to_be_bytes());
    bytes.push(
        u8::from(packet.flags.vad)
            | u8::from(packet.flags.dtx) << 1
            | u8::from(packet.flags.fec) << 2,
    );
    bytes.extend_from_slice(&packet.opus);
    Ok(bytes.into())
}

/// Decode one bounded voice datagram.
pub fn decode_audio(bytes: &[u8]) -> Result<AudioPacket, ProtocolError> {
    if !(AUDIO_HEADER + 1..=MAX_AUDIO_DATAGRAM).contains(&bytes.len())
        || bytes[0] != 1
        || bytes[8] & !7 != 0
    {
        return Err(ProtocolError::Invalid("voice datagram"));
    }
    Ok(AudioPacket {
        sender: ParticipantId(bytes[1]),
        seq: u16::from_be_bytes(bytes[2..4].try_into().unwrap()),
        ts_20ms: u32::from_be_bytes(bytes[4..8].try_into().unwrap()),
        flags: AudioFlags {
            vad: bytes[8] & 1 != 0,
            dtx: bytes[8] & 2 != 0,
            fec: bytes[8] & 4 != 0,
        },
        opus: bytes[AUDIO_HEADER..].to_vec(),
    })
}

/// Encode the fixed-size camera header for one frame.
/// Flag bit 0 is the keyframe bit, and bits 1–2 preserve the W0 camera tier.
pub fn encode_video_header(
    header: &VideoFrameHeader,
    len: usize,
) -> Result<[u8; VIDEO_HEADER_SIZE], ProtocolError> {
    validate_video(header, len)?;
    let mut out = [0; VIDEO_HEADER_SIZE];
    out[0] = 2;
    out[1] = header.sender.0;
    out[2..6].copy_from_slice(&header.seq.to_be_bytes());
    out[6..14].copy_from_slice(&header.timestamp_us.to_be_bytes());
    out[14] = match header.codec {
        VideoCodec::Vp8 => 0,
        VideoCodec::Vp9 => 1,
        VideoCodec::H264 => 2,
        VideoCodec::Av1 => 3,
    };
    let tier = match header.tier {
        CamTier::Low => 0,
        CamTier::Standard => 1,
        CamTier::High => 2,
    };
    out[15] = u8::from(header.keyframe) | tier << 1;
    out[16..18].copy_from_slice(&header.width.to_be_bytes());
    out[18..20].copy_from_slice(&header.height.to_be_bytes());
    out[20..24].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(out)
}

/// Validate a camera header before allocating or reading its advertised payload.
pub fn decode_video_header(bytes: &[u8]) -> Result<(VideoFrameHeader, usize), ProtocolError> {
    if bytes.len() != VIDEO_HEADER_SIZE || bytes[0] != 2 || bytes[15] & !7 != 0 {
        return Err(ProtocolError::Invalid("video header"));
    }
    let codec = match bytes[14] {
        0 => VideoCodec::Vp8,
        1 => VideoCodec::Vp9,
        2 => VideoCodec::H264,
        3 => VideoCodec::Av1,
        _ => return Err(ProtocolError::Invalid("video codec")),
    };
    let tier = CamTier::ALL
        .get(usize::from(bytes[15] >> 1))
        .copied()
        .ok_or(ProtocolError::Invalid("camera tier"))?;
    let header = VideoFrameHeader {
        sender: ParticipantId(bytes[1]),
        seq: u32::from_be_bytes(bytes[2..6].try_into().unwrap()),
        timestamp_us: i64::from_be_bytes(bytes[6..14].try_into().unwrap()),
        codec,
        keyframe: bytes[15] & 1 != 0,
        width: u16::from_be_bytes(bytes[16..18].try_into().unwrap()),
        height: u16::from_be_bytes(bytes[18..20].try_into().unwrap()),
        tier,
    };
    let len = u32::from_be_bytes(bytes[20..24].try_into().unwrap()) as usize;
    validate_video(&header, len)?;
    Ok((header, len))
}

fn validate_video(header: &VideoFrameHeader, len: usize) -> Result<(), ProtocolError> {
    if !(1..=MAX_VIDEO_PAYLOAD).contains(&len)
        || !(1..=MAX_VIDEO_WIDTH).contains(&header.width)
        || !(1..=MAX_VIDEO_HEIGHT).contains(&header.height)
    {
        return Err(ProtocolError::Invalid("video frame bounds"));
    }
    Ok(())
}

/// Decode exactly one camera frame stream, including its opaque payload.
pub fn decode_video(bytes: Bytes) -> Result<EncodedVideoFrame, ProtocolError> {
    let (header, len) = decode_video_header(bytes.get(..VIDEO_HEADER_SIZE).unwrap_or_default())?;
    if bytes.len() != VIDEO_HEADER_SIZE + len {
        return Err(ProtocolError::Invalid("video payload length"));
    }
    Ok(EncodedVideoFrame {
        header,
        payload: bytes.slice(VIDEO_HEADER_SIZE..),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_datagram_and_video_reassembly_bounds() {
        let packet = AudioPacket {
            sender: ParticipantId(3),
            seq: 0xffff,
            ts_20ms: u32::MAX,
            flags: AudioFlags {
                vad: true,
                dtx: false,
                fec: true,
            },
            opus: vec![11; MAX_AUDIO_DATAGRAM - AUDIO_HEADER],
        };
        let wire = encode_audio(&packet).unwrap();
        assert_eq!(wire.len(), MAX_AUDIO_DATAGRAM);
        assert_eq!(decode_audio(&wire).unwrap(), packet);
        let mut invalid = wire.to_vec();
        invalid[8] |= 8;
        assert!(decode_audio(&invalid).is_err());
        invalid.push(0);
        assert!(decode_audio(&invalid).is_err());

        let header = VideoFrameHeader {
            sender: ParticipantId(3),
            seq: 500,
            timestamp_us: 1000,
            keyframe: true,
            codec: VideoCodec::Vp8,
            width: 640,
            height: 360,
            tier: CamTier::Standard,
        };
        let payload = [23; 89];
        let mut wire = encode_video_header(&header, payload.len())
            .unwrap()
            .to_vec();
        wire.extend(payload);
        assert_eq!(
            decode_video(Bytes::copy_from_slice(&wire)).unwrap(),
            EncodedVideoFrame {
                header,
                payload: Bytes::copy_from_slice(&payload)
            }
        );
        for cut in 0..wire.len() {
            assert!(decode_video(Bytes::copy_from_slice(&wire[..cut])).is_err());
        }
        wire.push(0);
        assert!(decode_video(wire.into()).is_err());
        assert!(encode_video_header(&header, MAX_VIDEO_PAYLOAD + 1).is_err());
        assert!(
            encode_video_header(
                &VideoFrameHeader {
                    width: MAX_VIDEO_WIDTH + 1,
                    ..header
                },
                1
            )
            .is_err()
        );
    }
}
