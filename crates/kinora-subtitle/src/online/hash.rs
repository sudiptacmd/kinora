//! OpenSubtitles movie hash: file size + 64-bit little-endian word sum of the first and last
//! 64 KiB, wrapping.

use crate::error::{Error, Result};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const CHUNK: u64 = 64 * 1024;

/// Compute the 16-hex-digit OpenSubtitles hash of a file. Files under 128 KiB are rejected with
/// [`Error::FileTooSmall`].
pub fn moviehash(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path)?;
    let size = f.metadata()?.len();
    moviehash_from_reader(&mut f, size)
}

/// Hash any seekable reader of known `size`.
pub fn moviehash_from_reader<R: Read + Seek>(r: &mut R, size: u64) -> Result<String> {
    if size < CHUNK * 2 {
        return Err(Error::FileTooSmall);
    }
    let mut hash = size;
    let mut buf = vec![0u8; CHUNK as usize];
    for offset in [0, size - CHUNK] {
        r.seek(SeekFrom::Start(offset))?;
        r.read_exact(&mut buf)?;
        for w in buf.as_chunks::<8>().0 {
            hash = hash.wrapping_add(u64::from_le_bytes(*w));
        }
    }
    Ok(format!("{hash:016x}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn zero_file_hash_is_size() {
        let size = 300_000usize;
        let hash = moviehash_from_reader(&mut Cursor::new(vec![0u8; size]), size as u64).unwrap();
        assert_eq!(hash, format!("{size:016x}"));
    }

    #[test]
    fn constructed_pattern() {
        // First 64 KiB: word i = i (8192 words). Last 64 KiB: every word = u64::MAX.
        let size = 200_000usize;
        let mut data = vec![0u8; size];
        for i in 0..8192u64 {
            data[(i * 8) as usize..(i * 8 + 8) as usize].copy_from_slice(&i.to_le_bytes());
        }
        for b in &mut data[size - 65_536..] {
            *b = 0xFF;
        }
        let first: u64 = (0..8192u64).sum();
        let last = u64::MAX.wrapping_mul(8192);
        let expected = (size as u64).wrapping_add(first).wrapping_add(last);
        let hash = moviehash_from_reader(&mut Cursor::new(data), size as u64).unwrap();
        assert_eq!(hash, format!("{expected:016x}"));
    }

    #[test]
    fn too_small_and_missing() {
        assert!(matches!(
            moviehash_from_reader(&mut Cursor::new(vec![0u8; 1000]), 1000),
            Err(Error::FileTooSmall)
        ));
        assert!(matches!(
            moviehash(Path::new("/nonexistent/x.mkv")),
            Err(Error::Io(_))
        ));
    }

    #[test]
    fn file_roundtrip() {
        let p = std::env::temp_dir().join(format!("kinora-hash-{}.bin", std::process::id()));
        std::fs::write(&p, vec![1u8; 131_072]).unwrap();
        let h = moviehash(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        // 131072 + 2 * 8192 * 0x0101010101010101
        let expected = 131_072u64.wrapping_add(0x0101_0101_0101_0101u64.wrapping_mul(16_384));
        assert_eq!(h, format!("{expected:016x}"));
    }
}
