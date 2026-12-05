//! The session's lock: one `duplex mcp` on this machine serves a session, and the one its client
//! calls takes the session over. A host can start a second adapter for a session and keep the
//! first alive without calling it (the Codex app-server did on 2026-12-04), so the holder is not
//! always the process the client talks to.
//!
//! The `<provider>-<key>.lock` file provides exclusive ownership, and the neighboring
//! `<provider>-<key>.holder` file identifies the holder even where the lock makes its file
//! unreadable. A process the client calls writes its own id to `<provider>-<key>.takeover`;
//! the holder lets go at its next watch, and the caller takes the lock and registers.
//! A process the client has not called (a shell in the session that started `duplex mcp`, say)
//! never asks.

use crate::log;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a process the client calls waits for the holder to let go: the holder looks for a
/// request every `WATCH_SECONDS`.
pub const TAKEOVER_WAIT: Duration = Duration::from_secs(10);
const TAKEOVER_POLL: Duration = Duration::from_millis(100);

/// What this process holds of its session's lock.
#[derive(Debug, Default)]
pub enum SessionHold {
    /// Not taken, or let go to a process the client called.
    #[default]
    Unheld,
    Held(HeldLock),
    /// The folder's files cannot be locked: the adapter does without.
    Unlockable,
}

impl SessionHold {
    pub fn serves(&self) -> bool {
        !matches!(self, Self::Unheld)
    }
}

/// Keeps the OS lock held until its diagnostic marker has been removed.
#[derive(Debug)]
pub struct HeldLock {
    _file: File,
    marker: PathBuf,
}

impl HeldLock {
    fn new(file: File, path: &Path) -> Self {
        let marker = holder_path(path);
        let pid = me();
        if let Err(err) = std::fs::write(&marker, &pid) {
            let _ = std::fs::remove_file(&marker);
            log::info(format!(
                "{} does not name its holder: {err}",
                marker.display()
            ));
        }
        name_legacy_holder(&file, path, &pid);
        Self {
            _file: file,
            marker,
        }
    }
}

impl Drop for HeldLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.marker);
    }
}

/// Why the lock was not taken: another process holds it and did not let go.
pub struct HeldElsewhere(pub String);

fn holder_path(lock: &Path) -> PathBuf {
    lock.with_extension("holder")
}

fn request_path(lock: &Path) -> PathBuf {
    lock.with_extension("takeover")
}

fn me() -> String {
    std::process::id().to_string()
}

/// Takes the lock at `path`. With `take_over`, a holder is asked to let go and waited for up to
/// `TAKEOVER_WAIT`; without, a holder refuses at once.
pub fn take(path: &Path, take_over: bool) -> Result<SessionHold, HeldElsewhere> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let file = match OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
    {
        Ok(file) => file,
        Err(err) => {
            log::warn(format!(
                "cannot open the session lock {}: {err}; registering without it",
                path.display()
            ));
            return Ok(SessionHold::Unlockable);
        }
    };
    let deadline = Instant::now() + TAKEOVER_WAIT;
    let mut asked = false;
    loop {
        match file.try_lock() {
            Ok(()) => {
                if asked {
                    withdraw(path);
                }
                return Ok(SessionHold::Held(HeldLock::new(file, path)));
            }
            Err(TryLockError::WouldBlock) => {
                let holder = holder(path);
                if !take_over || Instant::now() >= deadline {
                    if asked {
                        withdraw(path);
                    }
                    let waited = if asked {
                        format!(" and did not let go within {} s", TAKEOVER_WAIT.as_secs())
                    } else {
                        String::new()
                    };
                    return Err(HeldElsewhere(format!(
                        "another duplex adapter on this machine serves this session (process {holder} holds {}){waited}, so this one does not register",
                        path.display()
                    )));
                }
                if !asked {
                    asked = true;
                    if let Err(err) = std::fs::write(request_path(path), me()) {
                        log::warn(format!(
                            "cannot ask process {holder} for this session: {err}"
                        ));
                    } else {
                        log::info(format!(
                            "this session's client calls this process; asked process {holder} to let go of {}",
                            path.display()
                        ));
                    }
                }
                std::thread::sleep(TAKEOVER_POLL);
            }
            Err(TryLockError::Error(err)) => {
                log::warn(format!(
                    "cannot lock {}: {err}; registering without it",
                    path.display()
                ));
                return Ok(SessionHold::Unlockable);
            }
        }
    }
}

/// Whether another process asked for the session held at `path`; the request is consumed.
pub fn asked_for(path: &Path) -> Option<String> {
    let request = request_path(path);
    let asker = std::fs::read_to_string(&request).ok()?.trim().to_owned();
    if asker.is_empty() {
        return None;
    }
    let _ = std::fs::remove_file(&request);
    Some(asker)
}

/// Removes this process's own request, once it holds the lock or has given up.
fn withdraw(path: &Path) {
    let request = request_path(path);
    if std::fs::read_to_string(&request).is_ok_and(|id| id.trim() == me()) {
        let _ = std::fs::remove_file(&request);
    }
}

/// Keeps the old inline PID readable for adapters that still look in the lock itself.
fn name_legacy_holder(mut file: &File, path: &Path, pid: &str) {
    let named = file
        .set_len(0)
        .and_then(|()| file.write_all(pid.as_bytes()));
    if let Err(err) = named {
        log::info(format!(
            "{} does not name its holder: {err}",
            path.display()
        ));
    }
}

/// The PID is diagnostic only. A pre-marker adapter can still name itself through the lock.
fn holder(path: &Path) -> String {
    read_pid(&holder_path(path))
        .or_else(|| read_pid(path))
        .map_or_else(|| "unknown".to_owned(), |pid| pid.to_string())
}

fn read_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid != 0)
}
