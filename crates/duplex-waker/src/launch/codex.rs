//! Codex's exit code confirms queueing, but stderr can report that resuming failed.

use duplex_proto::wake::CODEX_RESUME_WARNING;
use std::io::{self, Read};
use std::process::ChildStderr;

const LIMIT: usize = 64 * 1024;
const ACTIVE_WRITER: &str = "already has an active writer";

pub(super) struct Diagnostic {
    pipe: ChildStderr,
    stderr: Vec<u8>,
}

impl Diagnostic {
    pub(super) fn new(pipe: ChildStderr) -> Self {
        Self {
            pipe,
            stderr: Vec::new(),
        }
    }

    /// Drain what can be read now. A daemon inheriting the pipe cannot hold up the waker.
    pub(super) fn poll(&mut self) -> Result<(), String> {
        let mut chunk = [0; 4096];
        loop {
            let available = pending(&self.pipe).map_err(diagnostic_error)?;
            if available == 0 {
                return Ok(());
            }
            if available > LIMIT - self.stderr.len() {
                return Err("Codex stderr exceeded the resume diagnostic limit".to_owned());
            }
            let count = available.min(chunk.len());
            let read = self
                .pipe
                .read(&mut chunk[..count])
                .map_err(diagnostic_error)?;
            if read == 0 {
                return Ok(());
            }
            self.stderr.extend_from_slice(&chunk[..read]);
        }
    }

    pub(super) fn resume_failed(&self) -> bool {
        String::from_utf8_lossy(&self.stderr)
            .lines()
            .any(|line| line.contains(CODEX_RESUME_WARNING) && !line.contains(ACTIVE_WRITER))
    }
}

fn diagnostic_error(error: io::Error) -> String {
    format!("could not read Codex resume diagnostic: {}", error.kind())
}

#[cfg(target_os = "linux")]
fn pending(pipe: &ChildStderr) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    let mut available: libc::c_int = 0;
    // SAFETY: the pipe's file descriptor is open; FIONREAD writes an int to this pointer.
    if unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut available) } < 0 {
        return Err(io::Error::last_os_error());
    }
    usize::try_from(available).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(windows)]
fn pending(pipe: &ChildStderr) -> io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED};
    use windows_sys::Win32::System::Pipes::PeekNamedPipe;
    let mut available = 0u32;
    // SAFETY: the pipe handle is open; only the valid output pointer is requested.
    let ok = unsafe {
        PeekNamedPipe(
            pipe.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if ok != 0 {
        return Ok(available as usize);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error().map(|e| e as u32) {
        Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
        _ => Err(error),
    }
}
