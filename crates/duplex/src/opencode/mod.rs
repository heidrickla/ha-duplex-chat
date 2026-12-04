//! Run configured proxy endpoints with a fresh process for each broker delivery.

pub mod config;
pub mod replies;
pub mod server;
pub mod session;
#[cfg(target_os = "linux")]
mod supervisor;

use crate::config::{AdapterConfig, config_dir, default_config_path};
use crate::redact::redact;
use duplex_proto::BrokerClient;
use session::Worker;
use std::fmt::Display;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) const SUPERVISOR_ARG: &str = "--duplex-proxy-child";

/// The Linux delivery supervisor runs before the CLI reads any configuration.
pub fn maybe_supervise_child() -> Option<std::process::ExitCode> {
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() == Some(std::ffi::OsStr::new(SUPERVISOR_ARG)) {
            return Some(supervisor::run(args));
        }
    }
    None
}

const LOG_LIMIT: u64 = 1 << 20;

/// Lines to stderr and, when a file is given, to it with a UTC time. Every line is redacted, so
/// no credential shape reaches either.
pub struct Log {
    file: Option<PathBuf>,
    lock: Mutex<()>,
}

impl Log {
    pub fn new(file: Option<PathBuf>) -> Self {
        Self {
            file,
            lock: Mutex::new(()),
        }
    }

    pub fn info(&self, message: impl Display) {
        self.line(&message.to_string());
    }

    pub fn warn(&self, message: impl Display) {
        self.line(&format!("warning: {message}"));
    }

    fn line(&self, message: &str) {
        let message = redact(message);
        let _held = self
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        eprintln!("[duplex opencode] {message}");
        let Some(path) = &self.file else {
            return;
        };
        if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_LIMIT) {
            let _ = std::fs::rename(path, path.with_extension("log.1"));
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{} {message}", jiff::Timestamp::now());
        }
    }
}

/// How long a starting adapter waits for the one before it to let go of `opencode.lock`: a task
/// restarted at once can start while the stopped process is still exiting.
const LOCK_WAIT: Duration = Duration::from_secs(20);

/// Holds `opencode.lock` for the life of the process, including on Unix.
fn single_instance(path: &PathBuf) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    let file = options.open(path)?;
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(error) => return Err(std::io::Error::other(error)),
        }
    }
}

/// Runs until every proxy binding is retired.
pub fn run() -> Result<(), String> {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log = Log::new(Some(dir.join("opencode.log")));
    let _lock = single_instance(&dir.join("opencode.lock")).map_err(|e| {
        format!(
            "another duplex opencode holds opencode.lock after {} s ({e})",
            LOCK_WAIT.as_secs()
        )
    })?;
    let adapter_path = default_config_path();
    let adapter = AdapterConfig::load(&adapter_path)?.ok_or_else(|| {
        format!(
            "{} is missing: run duplex setup first",
            adapter_path.display()
        )
    })?;
    let executable = std::env::current_exe()
        .map_err(|e| format!("cannot locate the adapter executable: {}", e.kind()))?;
    let endpoints = config::load(&dir.join("opencode.json"))?;
    let old_bindings = config::previous_bindings(&dir.join("opencode-sessions.json"))?;
    let broker =
        BrokerClient::new(&adapter.broker_url, Duration::from_secs(20)).declaring("opencode", None);
    let poll = Duration::from_secs_f64(adapter.poll_seconds.max(0.5));
    log.info(format!("serving {} proxy endpoints", endpoints.len()));
    let log = Arc::new(log);
    let threads: Vec<_> = endpoints
        .into_iter()
        .map(|endpoint| {
            let previous = old_bindings.get(&endpoint.title).map(String::as_str);
            let worker = Worker::new(
                endpoint,
                previous,
                broker.clone(),
                adapter.enrollment_token.clone(),
                adapter.token_dir.clone(),
                session::CALL_TIMEOUT,
                executable.clone(),
            );
            let log = Arc::clone(&log);
            std::thread::spawn(move || worker.serve(poll, &log))
        })
        .collect();
    for thread in threads {
        let _ = thread.join();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_adapter_waits_for_the_stopping_one_to_let_go_of_the_lock() {
        let dir = std::env::temp_dir().join(format!("duplex-oc-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("opencode.lock");
        let held = single_instance(&path).unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            drop(held);
        });
        let started = std::time::Instant::now();
        assert!(single_instance(&path).is_ok());
        assert!(started.elapsed() >= Duration::from_millis(500));
        releaser.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
