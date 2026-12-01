//! Sampled file identity used to decide whether a guest can play a local copy.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::FileIdentity;

const SAMPLE_SIZE: u64 = 1024 * 1024;

/// Hash the file size (little-endian u64), then three samples in order.
/// For a file smaller than 1 MiB, all three samples cover the entire file.
pub fn fingerprint(path: impl AsRef<Path>) -> io::Result<FileIdentity> {
    fingerprint_file(&mut File::open(path)?)
}

pub(crate) fn fingerprint_file(file: &mut File) -> io::Result<FileIdentity> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a regular file",
        ));
    }

    let size = metadata.len();
    let len = size.min(SAMPLE_SIZE);
    let last = size - len;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());
    let mut sample = vec![0; len as usize];
    for offset in [0, last / 2, last] {
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut sample)?;
        hasher.update(&sample);
    }
    Ok(FileIdentity {
        size,
        fingerprint: *hasher.finalize().as_bytes(),
    })
}
