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
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            self.terminate();
        }
    }
}

#[cfg(unix)]
pub(super) use unix::*;

#[cfg(windows)]
#[path = "windows.rs"]
mod windows;
#[cfg(windows)]
pub(super) use windows::*;
