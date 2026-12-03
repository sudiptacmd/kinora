#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::path::Path;
    use std::process::{Child, Command, Stdio};

    pub type Input = UnixStream;
    pub type Output = UnixStream;

    pub struct Decoder(Child);

    impl Decoder {
        pub fn start(exe: &Path, flag: &str) -> io::Result<(Self, Input, Output, Option<String>)> {
            let (parent, child) = UnixStream::pair()?;
            let parent_writer = parent.try_clone()?;
            let stdin = OwnedFd::from(child.try_clone()?);
            let stdout = OwnedFd::from(child);
            let process = Command::new(exe)
                .arg(flag)
                .arg(std::process::id().to_string())
                .stdin(Stdio::from(stdin))
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::null())
                .spawn()?;
            Ok((Self(process), parent, parent_writer, None))
        }

        pub fn running(&mut self) -> io::Result<bool> {
            let status = self.0.try_wait()?;
            if let Some(status) = status {
                tracing::debug!(target: "kinora::decoderd", %status, "decoder child exited");
            }
            Ok(status.is_none())
        }

        pub fn terminate(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }

        pub fn id(&self) -> u32 {
            self.0.id()
        }

        /// Wait for the child and report the signal that ended it (policy tests).
        #[cfg(debug_assertions)]
        pub fn wait_signal(&mut self) -> Option<i32> {
            use std::os::unix::process::ExitStatusExt;
            self.0.wait().ok().and_then(|status| status.signal())
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            self.terminate();
        }
    }
}

#[cfg(unix)]
pub(super) use unix::*;

#[cfg(unix)]
pub fn lower_priority() {
    // SAFETY: increasing the nice value only lowers the calling worker's priority.
    unsafe { libc::nice(10) };
}

#[cfg(target_os = "linux")]
pub(super) mod idle_watch {
    use std::io::{self, Read, Write};
    use std::os::unix::net::UnixStream;

    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::io::Errno;

    pub struct IdleWatch {
        notifications: UnixStream,
        child: UnixStream,
    }

    impl IdleWatch {
        pub fn new(child: &UnixStream) -> io::Result<(Self, UnixStream)> {
            let (notifications, notify) = UnixStream::pair()?;
            notifications.set_nonblocking(true)?;
            notify.set_nonblocking(true)?;
            Ok((
                Self {
                    notifications,
                    child: child.try_clone()?,
                },
                notify,
            ))
        }

        /// Block until the next request or shutdown. Only hangup/error matters on the IPC
        /// socket because its data belongs to the protocol reader.
        pub fn wait(&mut self) -> bool {
            let mut sockets = [
                PollFd::new(&self.notifications, PollFlags::IN),
                PollFd::new(&self.child, PollFlags::RDHUP),
            ];
            loop {
                match poll(&mut sockets, None) {
                    Err(Errno::INTR) => continue,
                    Err(_) => return false,
                    Ok(_) => break,
                }
            }
            if !sockets[1].revents().is_empty() {
                return false;
            }
            let mut bytes = [0; 128];
            while self.notifications.read(&mut bytes).is_ok_and(|n| n > 0) {}
            true
        }
    }

    pub fn wake(mut socket: &UnixStream) {
        // A full socket already has a wake pending.
        while socket
            .write(&[0])
            .is_err_and(|error| error.kind() == io::ErrorKind::Interrupted)
        {}
    }
}

#[cfg(windows)]
#[path = "windows.rs"]
mod windows;
#[cfg(windows)]
pub(super) use windows::*;
