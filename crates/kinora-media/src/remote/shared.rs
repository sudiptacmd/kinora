//! Image transport. Memory writable by the decoder is never borrowed as a Rust slice by the player.

#[cfg(unix)]
use bytes::Bytes;
use std::io;

use super::wire::{self, Blob};

const SLOTS: u8 = 16;

#[derive(Debug, Default)]
pub(super) struct Ring(u8);

impl Ring {
    pub fn next(&mut self) -> u8 {
        let slot = self.0;
        self.0 = (slot + 1) % SLOTS;
        slot
    }

    pub fn accept(&mut self, blob: Blob) -> io::Result<()> {
        if blob.slot != self.next() || !(1..=wire::MAX_BLOB).contains(&(blob.len as usize)) {
            return Err(wire::invalid());
        }
        Ok(())
    }
}

#[cfg(unix)]
mod unix {
    use std::io::{self, IoSlice, IoSliceMut};
    use std::mem::MaybeUninit;
    use std::os::fd::{AsFd, OwnedFd};

    use rustix::{cmsg_space, net::*};

    use super::wire;

    pub fn send(socket: impl AsFd, file: impl AsFd, slot: u8) -> io::Result<()> {
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let fds = [file.as_fd()];
        if !control.push(SendAncillaryMessage::ScmRights(&fds))
            || sendmsg(
                socket,
                &[IoSlice::new(&[slot])],
                &mut control,
                SendFlags::empty(),
            )? != 1
        {
            return Err(wire::invalid());
        }
        Ok(())
    }

    pub fn recv(socket: impl AsFd, slot: u8) -> io::Result<OwnedFd> {
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let mut marker = [0];
        #[cfg(target_os = "linux")]
        let flags = RecvFlags::CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = RecvFlags::empty();
        let msg = recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut marker)],
            &mut control,
            flags,
        )?;
        let file = {
            let mut messages = control.drain();
            let Some(RecvAncillaryMessage::ScmRights(mut fds)) = messages.next() else {
                return Err(wire::invalid());
            };
            let file = fds.next().ok_or_else(wire::invalid)?;
            if fds.next().is_some() || messages.next().is_some() {
                return Err(wire::invalid());
            }
            file
        };
        if msg.bytes != 1
            || marker[0] != slot
            || msg
                .flags
                .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
        {
            return Err(wire::invalid());
        }
        Ok(file)
    }
}

#[cfg(target_os = "linux")]
pub(super) mod linux {
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::fd::AsFd;

    use memmap2::MmapOptions;
    use rustix::fs::{self, MemfdFlags, SealFlags};

    use super::{Blob, Bytes, unix, wire};

    const IMMUTABLE: SealFlags = SealFlags::WRITE
        .union(SealFlags::SHRINK)
        .union(SealFlags::GROW);

    pub fn publish(parts: &[&[u8]]) -> io::Result<File> {
        let len = parts.iter().map(|p| p.len()).sum::<usize>();
        if !(1..=wire::MAX_BLOB).contains(&len) {
            return Err(wire::invalid());
        }
        let fd = fs::memfd_create(
            c"kinora-frame",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?;
        let mut file = File::from(fd);
        let mut video_planes = [io::IoSlice::new(&[]); 3];
        let mut bitmap_rects;
        let mut remaining = if parts.len() <= video_planes.len() {
            for (slice, part) in video_planes.iter_mut().zip(parts) {
                *slice = io::IoSlice::new(part);
            }
            &mut video_planes[..parts.len()]
        } else {
            bitmap_rects = parts
                .iter()
                .copied()
                .map(io::IoSlice::new)
                .collect::<Vec<_>>();
            bitmap_rects.as_mut_slice()
        };
        while !remaining.is_empty() {
            match file.write_vectored(remaining) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => io::IoSlice::advance_slices(&mut remaining, n),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        fs::fcntl_add_seals(&file, IMMUTABLE | SealFlags::SEAL)?;
        Ok(file)
    }

    pub fn send(socket: impl AsFd, file: &File, slot: u8) -> io::Result<()> {
        unix::send(socket, file, slot)
    }

    pub fn read(socket: impl AsFd, blob: Blob) -> io::Result<Bytes> {
        let fd = unix::recv(socket, blob.slot)?;
        // Read seals before length, so a compromised worker cannot race the size check or truncate
        // a mapped file (SIGBUS). A write seal also rules out pre-existing writable mappings.
        if !fs::fcntl_get_seals(&fd)?.contains(IMMUTABLE)
            || fs::fstat(&fd)?.st_size != i64::from(blob.len)
        {
            return Err(wire::invalid());
        }
        // SAFETY: the kernel guarantees this regular memfd's contents and length are immutable.
        let memory = unsafe { MmapOptions::new().len(blob.len as usize).map(&fd)? };
        Ok(Bytes::from_owner(memory))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::net::UnixStream;

        #[test]
        fn mutable_and_mis_sized_slots_are_rejected() {
            let (sender, receiver) = UnixStream::pair().unwrap();
            let writable = fs::memfd_create(c"test", MemfdFlags::ALLOW_SEALING).unwrap();
            fs::ftruncate(&writable, 8).unwrap();
            unix::send(&sender, writable, 0).unwrap();
            let blob = Blob { len: 8, slot: 0 };
            assert!(read(&receiver, blob).is_err());

            let sealed = publish(&[b"test"]).unwrap();
            send(&sender, &sealed, 0).unwrap();
            assert!(read(&receiver, blob).is_err());
            send(&sender, &sealed, 0).unwrap();
            assert_eq!(
                &read(&receiver, Blob { len: 4, ..blob }).unwrap()[..],
                b"test"
            );
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) mod macos {
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsFd, FromRawFd};

    use super::{Blob, Bytes, unix, wire};

    pub fn create() -> io::Result<File> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = CString::new(format!("/kn-{:x}-{nonce:x}", std::process::id()))
            .map_err(|_| wire::invalid())?;
        // SAFETY: name is NUL terminated. O_EXCL prevents opening a pre-existing object.
        let fd = unsafe {
            libc::shm_open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
                0o600,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: shm_open returned a new owned descriptor and name is valid.
        let file = unsafe { File::from_raw_fd(fd) };
        // SAFETY: the name still refers to the object created above.
        if unsafe { libc::shm_unlink(name.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        file.set_len(wire::MAX_BLOB as u64)?;
        Ok(file)
    }

    pub fn write(file: &File, parts: &[&[u8]]) -> io::Result<()> {
        use std::io::Write;
        // SAFETY: the child exclusively uses this mapping for writing. The player snapshots it
        // through a kernel copy and never holds a Rust reference into the shared region.
        let mut mapping = unsafe {
            memmap2::MmapOptions::new()
                .len(wire::MAX_BLOB)
                .map_mut(file)?
        };
        let mut dst = &mut mapping[..];
        for part in parts {
            dst.write_all(part)?;
        }
        Ok(())
    }

    pub fn send(socket: impl AsFd, file: &File) -> io::Result<()> {
        unix::send(socket, file, 0)
    }

    pub fn receive(socket: impl AsFd) -> io::Result<File> {
        Ok(File::from(unix::recv(socket, 0)?))
    }

    pub fn read(file: &File, blob: Blob) -> io::Result<Bytes> {
        // Darwin POSIX shm objects cannot be read with pread. Snapshot the map via Mach's kernel
        // copy operation so a hostile peer cannot create a Rust data race or crash us by truncating.
        let mut data = vec![0; blob.len as usize];
        apple_copy(file, &mut data)?;
        Ok(data.into())
    }

    fn apple_copy(fd: &File, data: &mut [u8]) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: these are the Darwin Mach task and VM-copy declarations.
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn mach_vm_read_overwrite(
                task: u32,
                addr: u64,
                size: u64,
                dst: u64,
                copied: *mut u64,
            ) -> i32;
        }
        // SAFETY: read-only raw map; no reference to the decoder's memory is ever constructed.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                data.len(),
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mut copied = 0;
        // SAFETY: the kernel writes only into the live, uniquely borrowed output buffer. It
        // reports failures on invalid pages, including a shortened shared object.
        let result = unsafe {
            mach_vm_read_overwrite(
                mach_task_self_,
                ptr as u64,
                data.len() as u64,
                data.as_mut_ptr() as u64,
                &mut copied,
            )
        };
        // SAFETY: ptr/length describe the live mapping created above.
        unsafe { libc::munmap(ptr, data.len()) };
        if result != 0 || copied != data.len() as u64 {
            return Err(wire::invalid());
        }
        Ok(())
    }
}
