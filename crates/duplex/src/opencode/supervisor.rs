//! A Linux process per delivery adopts the requests' detached tool processes before teardown.

use nix::errno::Errno;
use nix::sys::prctl::{set_child_subreaper, set_pdeathsig};
use nix::sys::signal::{Signal, kill};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{Pid, getppid};
use std::ffi::OsString;
use std::io;
use std::process::{ExitCode, ExitStatus};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};

const CHILDREN: &str = "/proc/thread-self/children";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(parent) = args
        .next()
        .and_then(|value| value.to_str()?.parse::<i32>().ok())
    else {
        return ExitCode::FAILURE;
    };
    let Some(executable) = args.next() else {
        return ExitCode::FAILURE;
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .and_then(|runtime| runtime.block_on(supervise(Pid::from_raw(parent), executable, args)));
    match result {
        Ok(status) => ExitCode::from(
            status
                .code()
                .and_then(|c| u8::try_from(c).ok())
                .unwrap_or(1),
        ),
        Err(_) => ExitCode::from(125),
    }
}

async fn supervise(
    parent: Pid,
    executable: OsString,
    args: impl Iterator<Item = OsString>,
) -> io::Result<ExitStatus> {
    // Check that the kernel exposes this process's direct children before starting any work.
    std::fs::File::open(CHILDREN)?;
    set_child_subreaper(true)?;
    let mut terminate = signal(SignalKind::terminate())?;
    set_pdeathsig(Signal::SIGTERM)?;
    if getppid() != parent {
        return Err(io::Error::from(io::ErrorKind::BrokenPipe));
    }
    let mut child = Command::new(executable)
        .args(args)
        .kill_on_drop(true)
        .spawn()?;
    let status = tokio::select! {
        status = child.wait() => status,
        _ = terminate.recv() => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    // Once the backend exits, children that started another session are our own direct children.
    // Killing one generation at a time also adopts any descendants those children still hold.
    reap_adopted()?;
    status
}

fn reap_adopted() -> io::Result<()> {
    let any = Pid::from_raw(-1);
    // Give the outer runner time to observe a cleanup failure before its own grace ends.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match waitpid(any, Some(WaitPidFlag::WNOHANG)) {
            Ok(WaitStatus::StillAlive) => {
                let children = std::fs::read_to_string(CHILDREN)?;
                for raw in children.split_whitespace() {
                    let pid = raw.parse::<i32>().map_err(io::Error::other)?;
                    // These PIDs belong to us and cannot be reused until we reap them.
                    match kill(Pid::from_raw(pid), Signal::SIGKILL) {
                        Ok(()) | Err(Errno::ESRCH) => (),
                        Err(error) => return Err(error.into()),
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(_) | Err(Errno::EINTR) => (),
            Err(Errno::ECHILD) => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::from(io::ErrorKind::TimedOut))
}
