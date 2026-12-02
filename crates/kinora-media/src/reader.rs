//! Custom I/O: adapt any Rust `Read + Seek` to a media source.

use std::io::{self, Read, Seek, SeekFrom};

/// `Read + Seek`, object safe. Implemented for everything that is both.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek + ?Sized> ReadSeek for T {}

/// Wraps a reader with an optionally known total size and *lazy* seeking.
///
/// FFmpeg probes the size with `seek(End(0))` + `seek(Start(pos))` and seeks around a lot while
/// probing; for a remote file (Watch Together) every real seek can mean a network round trip.
/// Seeks only move a logical cursor here; the inner reader is repositioned right before the next
/// `read`, and only if its position actually differs.
#[cfg_attr(not(feature = "ffmpeg"), allow(dead_code))]
pub(crate) struct SizedReader {
    inner: Box<dyn ReadSeek + Send>,
    size: Option<u64>,
    /// Logical position (what the consumer believes).
    pos: u64,
    /// Where `inner` really is.
    inner_pos: u64,
}

#[cfg_attr(not(feature = "ffmpeg"), allow(dead_code))]
impl SizedReader {
    pub fn new(mut inner: Box<dyn ReadSeek + Send>, size: Option<u64>) -> Self {
        let start = inner.stream_position().unwrap_or(0);
        Self {
            inner,
            size,
            pos: start,
            inner_pos: start,
        }
    }
}

impl Read for SizedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.size.is_some_and(|s| self.pos >= s) {
            return Ok(0);
        }
        if self.inner_pos != self.pos {
            self.inner.seek(SeekFrom::Start(self.pos))?;
            self.inner_pos = self.pos;
        }
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        self.inner_pos += n as u64;
        Ok(n)
    }
}

impl Seek for SizedReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(p) => i128::from(p),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => match self.size {
                Some(sz) => i128::from(sz) + i128::from(d),
                None => {
                    let p = self.inner.seek(SeekFrom::End(d))?;
                    self.pos = p;
                    self.inner_pos = p;
                    return Ok(p);
                }
            },
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of stream",
            ));
        }
        self.pos = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// Counts real seeks on the inner reader.
    struct Counting(Cursor<Vec<u8>>, std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Read for Counting {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.0.read(b)
        }
    }
    impl Seek for Counting {
        fn seek(&mut self, p: SeekFrom) -> io::Result<u64> {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.0.seek(p)
        }
    }

    #[test]
    fn size_probe_does_not_touch_inner() {
        let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let data: Vec<u8> = (0..100).collect();
        let mut r = SizedReader::new(
            Box::new(Counting(Cursor::new(data), n.clone())),
            Some(100),
        );
        let base = n.load(std::sync::atomic::Ordering::SeqCst); // stream_position probe
        let mut b = [0u8; 4];
        r.read_exact(&mut b).unwrap();
        assert_eq!(b, [0, 1, 2, 3]);
        let cur = r.stream_position().unwrap();
        assert_eq!(r.seek(SeekFrom::End(0)).unwrap(), 100);
        assert_eq!(r.seek(SeekFrom::Start(cur)).unwrap(), 4);
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), base);
        r.read_exact(&mut b).unwrap();
        assert_eq!(b, [4, 5, 6, 7]);
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), base);
        // A real jump repositions lazily, once.
        r.seek(SeekFrom::Start(50)).unwrap();
        r.read_exact(&mut b).unwrap();
        assert_eq!(b, [50, 51, 52, 53]);
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), base + 1);
        // Reads past the known size hit EOF.
        r.seek(SeekFrom::End(0)).unwrap();
        assert_eq!(r.read(&mut b).unwrap(), 0);
        assert!(r.seek(SeekFrom::Current(-1000)).is_err());
    }
}
