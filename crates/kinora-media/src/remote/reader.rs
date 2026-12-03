//! Byte service for sandboxed seekable and live reader sources.
//!
//! The parent answers the child's `ReadAt` requests on a dedicated thread. A stalled Watch
//! Together peer can block that reader without blocking the protocol loop or teardown.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError};

use super::process;
use super::wire::{self, Command, MAX_READ, MAX_READ_REPLY, ReadRequest, Reply};
use crate::{InterruptHandle, ReadSeek};

/// Requests that may queue behind a read that is stuck. The child only has more than one when it
/// abandoned an earlier request (cancel); anything beyond this is a protocol violation.
const QUEUE: usize = 4;
const POLL: Duration = Duration::from_millis(20);

/// Checks every child request before it reaches the reader.
pub(super) struct ReadGate {
    size: Option<u64>,
    last_seq: u32,
}

impl ReadGate {
    pub fn new(size: Option<u64>) -> Self {
        Self { size, last_seq: 0 }
    }

    pub fn validate(&mut self, req: ReadRequest) -> io::Result<()> {
        let limit = self.size.unwrap_or(i64::MAX as u64);
        if req.seq <= self.last_seq
            || req.len == 0
            || req.len > MAX_READ
            || req.offset > limit
            || req.offset.checked_add(u64::from(req.len)).is_none()
        {
            return Err(wire::invalid());
        }
        self.last_seq = req.seq;
        Ok(())
    }
}

pub(super) enum Source {
    Seekable(Box<dyn ReadSeek + Send>, Option<u64>),
    Live(Box<dyn Read + Send>),
}

impl Source {
    fn position(&mut self) -> Option<u64> {
        match self {
            Self::Seekable(reader, _) => reader.stream_position().ok(),
            Self::Live(_) => Some(0),
        }
    }

    fn read_at(&mut self, pos: Option<u64>, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Seekable(reader, _) => {
                if pos != Some(offset) {
                    reader.seek(SeekFrom::Start(offset))?;
                }
                reader.read(buf)
            }
            Self::Live(reader) if pos == Some(offset) => reader.read(buf),
            Self::Live(_) => Err(wire::invalid()),
        }
    }
}

/// Parent side: a thread that owns the reader and answers validated requests.
pub(super) struct ReaderServer {
    gate: ReadGate,
    jobs: Sender<ReadRequest>,
}

impl ReaderServer {
    pub fn start(
        reader: Source,
        writer: Arc<Mutex<process::Output>>,
        interrupt: InterruptHandle,
    ) -> io::Result<Self> {
        let size = match &reader {
            Source::Seekable(_, size) => *size,
            Source::Live(_) => None,
        };
        let (jobs, queue) = crossbeam_channel::bounded(QUEUE);
        // Detached on purpose: a read that never returns must not block teardown. The thread
        // ends once the read returns (or is cancelled by the reader's own canceller).
        std::thread::Builder::new()
            .name("kinora-reader-serve".into())
            .spawn(move || serve(reader, &queue, &writer, &interrupt))?;
        Ok(Self {
            gate: ReadGate::new(size),
            jobs,
        })
    }

    pub fn submit(&mut self, req: ReadRequest) -> io::Result<()> {
        self.gate.validate(req)?;
        self.jobs.try_send(req).map_err(|e| match e {
            TrySendError::Full(_) => wire::invalid(),
            TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
        })
    }
}

fn serve(
    mut reader: Source,
    queue: &Receiver<ReadRequest>,
    writer: &Mutex<process::Output>,
    interrupt: &InterruptHandle,
) {
    let mut pos = reader.position();
    let mut buf = vec![0u8; MAX_READ_REPLY];
    while let Ok(mut req) = queue.recv() {
        // Older requests were abandoned by the child (cancel); only the newest matters.
        while let Ok(newer) = queue.try_recv() {
            req = newer;
        }
        if interrupt.is_interrupted() {
            break;
        }
        let len = (req.len as usize).min(MAX_READ_REPLY);
        let result = reader.read_at(pos, req.offset, &mut buf[..len]);
        if let Ok(n) = result {
            pos = Some(req.offset + n as u64);
        } else if matches!(reader, Source::Seekable(..)) {
            pos = None;
        }
        let seq = req.seq;
        let command = match result {
            Ok(0) => Command::ReadEof { seq },
            Ok(n) => Command::ReadData {
                seq,
                data: buf[..n].to_vec(),
            },
            Err(error) => {
                let mut message = error.to_string().replace('\0', "");
                message.truncate(message.floor_char_boundary(1024));
                Command::ReadError { seq, message }
            }
        };
        if interrupt.is_interrupted()
            || wire::write(
                &mut *writer.lock().unwrap_or_else(|e| e.into_inner()),
                &command,
            )
            .is_err()
        {
            break;
        }
    }
}

/// A reply routed from the child's control thread to the blocked reader.
pub(super) enum Chunk {
    Data(u32, Vec<u8>),
    Eof(u32),
    Error(u32, String),
}

impl Chunk {
    pub fn from_command(command: Command) -> Result<Self, Command> {
        match command {
            Command::ReadData { seq, data } => Ok(Self::Data(seq, data)),
            Command::ReadEof { seq } => Ok(Self::Eof(seq)),
            Command::ReadError { seq, message } => Ok(Self::Error(seq, message)),
            other => Err(other),
        }
    }

    fn seq(&self) -> u32 {
        match self {
            Self::Data(seq, _) | Self::Eof(seq) | Self::Error(seq, _) => *seq,
        }
    }
}

/// Child side: `Read + Seek` over the parent's byte service. Seeks only move the cursor.
pub(super) struct IpcReader {
    chunks: Receiver<Chunk>,
    interrupt: InterruptHandle,
    size: Option<u64>,
    pos: u64,
    seq: u32,
    live: bool,
}

impl IpcReader {
    pub fn new(chunks: Receiver<Chunk>, interrupt: InterruptHandle, size: Option<u64>) -> Self {
        Self {
            chunks,
            interrupt,
            size,
            pos: 0,
            seq: 0,
            live: false,
        }
    }

    pub fn live(chunks: Receiver<Chunk>, interrupt: InterruptHandle) -> Self {
        Self {
            live: true,
            ..Self::new(chunks, interrupt, None)
        }
    }
}

fn cancelled() -> io::Error {
    io::Error::other("read cancelled")
}

impl Read for IpcReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.size.is_some_and(|s| self.pos >= s) {
            return Ok(0);
        }
        if self.interrupt.is_interrupted() {
            return Err(cancelled());
        }
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let len = buf.len().min(MAX_READ as usize) as u32;
        let epoch = self.interrupt.cancel_epoch();
        wire::write(
            &mut std::io::stdout().lock(),
            &Reply::ReadAt(ReadRequest {
                seq,
                offset: self.pos,
                len,
            }),
        )?;
        loop {
            match self.chunks.recv_timeout(POLL) {
                Ok(chunk) if chunk.seq() != seq => continue, // answer to an abandoned request
                Ok(Chunk::Data(_, data)) => {
                    if data.is_empty() || data.len() > buf.len() {
                        return Err(wire::invalid());
                    }
                    buf[..data.len()].copy_from_slice(&data);
                    self.pos += data.len() as u64;
                    return Ok(data.len());
                }
                Ok(Chunk::Eof(_)) => return Ok(0),
                Ok(Chunk::Error(_, message)) => return Err(io::Error::other(message)),
                Err(RecvTimeoutError::Timeout) => {
                    if self.interrupt.is_interrupted()
                        || (!self.live && self.interrupt.cancel_epoch() != epoch)
                    {
                        return Err(cancelled());
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }
}

impl Seek for IpcReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        if self.live {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let target = match from {
            SeekFrom::Start(p) => i128::from(p),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => match self.size {
                Some(size) => i128::from(size) + i128::from(d),
                None => return Err(io::ErrorKind::Unsupported.into()),
            },
        };
        self.pos = u64::try_from(target)
            .ok()
            .filter(|p| *p <= i64::MAX as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(seq: u32, offset: u64, len: u32) -> ReadRequest {
        ReadRequest { seq, offset, len }
    }

    #[test]
    fn gate_rejects_out_of_range_requests() {
        let mut gate = ReadGate::new(Some(1000));
        assert!(gate.validate(req(1, 0, 4096)).is_ok());
        assert!(
            gate.validate(req(2, 1000, 10)).is_ok(),
            "read at EOF is legal"
        );
        assert!(gate.validate(req(3, 1001, 10)).is_err(), "past the end");
        assert!(gate.validate(req(3, 0, 0)).is_err(), "empty");
        assert!(gate.validate(req(3, 0, MAX_READ + 1)).is_err(), "too long");
        assert!(gate.validate(req(3, u64::MAX, 1)).is_err(), "overflow");
        assert!(gate.validate(req(2, 0, 10)).is_err(), "replayed sequence");
        assert!(gate.validate(req(3, 10, MAX_READ)).is_ok());
        let mut unknown = ReadGate::new(None);
        assert!(unknown.validate(req(1, i64::MAX as u64 + 1, 1)).is_err());
        assert!(unknown.validate(req(1, 1 << 40, 1)).is_ok());
    }

    #[test]
    fn queue_depth_is_capped() {
        let (jobs, _queue) = crossbeam_channel::bounded(QUEUE);
        let mut server = ReaderServer {
            gate: ReadGate::new(Some(1 << 20)),
            jobs,
        };
        for seq in 1..=QUEUE as u32 {
            assert!(server.submit(req(seq, 0, 16)).is_ok());
        }
        assert!(server.submit(req(QUEUE as u32 + 1, 0, 16)).is_err());
    }

    #[test]
    fn ipc_reader_seeks_without_io() {
        let (_tx, rx) = crossbeam_channel::bounded(1);
        let mut r = IpcReader::new(rx, InterruptHandle::new(), Some(100));
        assert_eq!(r.seek(SeekFrom::End(-10)).unwrap(), 90);
        assert_eq!(r.seek(SeekFrom::Current(5)).unwrap(), 95);
        assert!(r.seek(SeekFrom::Current(-1000)).is_err());
        let mut b = [0u8; 4];
        r.seek(SeekFrom::End(0)).unwrap();
        assert_eq!(r.read(&mut b).unwrap(), 0);
    }

    #[test]
    fn live_reader_accepts_only_sequential_reads() {
        let mut source = Source::Live(Box::new(io::Cursor::new(b"abcdef")));
        let mut bytes = [0; 3];
        let start = source.position();
        assert_eq!(source.read_at(start, 0, &mut bytes).unwrap(), 3);
        assert_eq!(&bytes, b"abc");
        assert!(source.read_at(Some(3), 0, &mut bytes).is_err());
        assert_eq!(source.read_at(Some(3), 3, &mut bytes).unwrap(), 3);
        assert_eq!(&bytes, b"def");

        let (_tx, rx) = crossbeam_channel::bounded(1);
        let mut child = IpcReader::live(rx, InterruptHandle::new());
        assert_eq!(
            child.seek(SeekFrom::Start(0)).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
