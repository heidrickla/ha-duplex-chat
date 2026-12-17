// The waker must never show a window.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "linux"))]
mod run {
    use duplex_waker::broker::HttpBroker;
    use duplex_waker::config::{Paths, WakerConfig};
    use duplex_waker::launch::SystemLauncher;
    use duplex_waker::log::Log;
    use duplex_waker::machine::{MachineTools, duplex_executable};
    #[cfg(target_os = "linux")]
    use duplex_waker::registry::LinuxProcesses as NativeProcesses;
    #[cfg(windows)]
    use duplex_waker::registry::WinProcesses as NativeProcesses;
    use duplex_waker::spawn::{Spawner, SystemStarter};
    use duplex_waker::waker::Waker;
    #[cfg(windows)]
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const POLL: Duration = Duration::from_secs(30);
    /// Spawn requests and running workers are looked at this often.
    const SPAWN_POLL: Duration = Duration::from_secs(5);

    #[cfg(windows)]
    fn single_instance(paths: &Paths) -> Result<Option<OwnedHandle>, String> {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = paths
            .instance_name()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: name is NUL-terminated, and a successful call returns an owned handle.
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if handle.is_null() {
                return Err(format!("cannot open waker mutex: {}", GetLastError()));
            }
            let already_running = GetLastError() == ERROR_ALREADY_EXISTS;
            let mutex = OwnedHandle::from_raw_handle(handle);
            Ok((!already_running).then_some(mutex))
        }
    }

    #[cfg(target_os = "linux")]
    fn single_instance(paths: &Paths) -> Result<Option<std::fs::File>, String> {
        use std::fs::{DirBuilder, OpenOptions, TryLockError};
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

        let home = paths.duplex_dir();
        let result = (|| {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&home)?;
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(home.join("waker.lock"))?;
            match file.try_lock() {
                Ok(()) => Ok(Some(file)),
                Err(TryLockError::WouldBlock) => Ok(None),
                Err(TryLockError::Error(err)) => Err(err),
            }
        })();
        result.map_err(|e| format!("cannot lock {}: {}", home.display(), e))
    }

    pub fn main() {
        let paths = match Paths::from_env() {
            Ok(paths) => paths,
            Err(why) => {
                eprintln!("{why}");
                std::process::exit(1);
            }
        };
        let log = Log::new(&paths.log_file());
        let _instance = match single_instance(&paths) {
            Ok(Some(instance)) => instance,
            Ok(None) => {
                log.line("another waker is running; exiting");
                return;
            }
            Err(why) => {
                eprintln!("{why}");
                std::process::exit(1);
            }
        };
        log.line(&format!("waker {} started", env!("CARGO_PKG_VERSION")));
        // waker.json is read until it is valid, so the task can start before the file exists.
        let mut config_problem: Option<String> = None;
        let config = loop {
            match WakerConfig::load(&paths.config_file()) {
                Ok(config) => break config,
                Err(why) => {
                    if config_problem.as_deref() != Some(why.as_str()) {
                        log.line(&format!("{why}; waiting for it"));
                        config_problem = Some(why);
                    }
                    std::thread::sleep(POLL);
                }
            }
        };
        log.line(&format!("broker {}", config.broker_url));
        let broker = HttpBroker::new(&config.broker_url, &config.token);
        let tools = MachineTools {
            paths: paths.clone(),
        };
        let procs = Arc::new(NativeProcesses);
        let mut launcher = SystemLauncher::new(procs.clone(), log.clone());
        let mut waker = Waker::new(
            &broker,
            &mut launcher,
            procs.as_ref(),
            &tools,
            paths.claude_sessions(),
            &log,
        );
        let host = config.spawn_host();
        match &host {
            Some(host) => log.line(&format!(
                "takes spawn requests as host {host} when spawn.json allows"
            )),
            None => log.line("no host name: spawn requests are not taken"),
        }
        let mut starter = SystemStarter;
        let mut spawner = host.as_deref().map(|host| {
            Spawner::new(
                &broker,
                &mut starter,
                &tools,
                &log,
                host,
                &config.broker_url,
                paths.spawn_paths(),
                duplex_executable(&paths),
            )
        });
        let mut next_wake = Instant::now();
        loop {
            if Instant::now() >= next_wake {
                waker.tick();
                next_wake = Instant::now() + POLL;
            }
            if let Some(spawner) = spawner.as_mut() {
                spawner.tick();
            }
            std::thread::sleep(SPAWN_POLL);
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn main() {
    run::main();
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    eprintln!("duplex-waker runs on Windows and Linux");
    std::process::exit(2);
}
