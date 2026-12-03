#![forbid(unsafe_code)]

use std::io::{self, Read};

use bytes::Bytes;
use kinora_core::rt::consts::MAX_VIDEO_PAYLOAD;
use kinora_together::protocol::Dialect;
use kinora_together::protocol::media::{
    VIDEO_HEADER_SIZE, decode_audio, decode_video, decode_video_header, encode_audio,
    encode_video_header,
};

fn main() -> io::Result<()> {
    let mut data = Vec::new();
    io::stdin()
        .lock()
        .take((MAX_VIDEO_PAYLOAD + VIDEO_HEADER_SIZE + 1) as u64)
        .read_to_end(&mut data)?;
    for dialect in [Dialect::Legacy, Dialect::V2] {
        if let Ok(message) = dialect.decode(&data) {
            assert_eq!(dialect.encode(&message).unwrap(), data);
        }
    }
    if let Ok(packet) = decode_audio(&data) {
        assert_eq!(encode_audio(&packet).unwrap().as_ref(), data);
    }
    if let Some(header) = data.get(..VIDEO_HEADER_SIZE)
        && let Ok((fields, len)) = decode_video_header(header)
    {
        assert_eq!(encode_video_header(&fields, len).unwrap(), header);
    }
    if let Ok(frame) = decode_video(Bytes::from(data)) {
        assert!(frame.payload.len() <= MAX_VIDEO_PAYLOAD);
    }
    Ok(())
}
