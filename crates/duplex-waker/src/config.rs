//! Where the waker's files are and what `waker.json` holds.

use serde::Deserialize;
use std::fmt;
use std::path::{Path, PathBuf};

/// `~/.duplex-chat/waker.json`: the broker address and the waker's own token, and the name
/// this machine takes spawn requests under (the machine's own name when absent).
#[derive(Deserialize)]
pub struct WakerConfig {
    pub broker_url: String,
    pub token: String,
    #[serde(default)]
    pub host: Option<String>,
}

// The token never reaches a log line, even through a debug print.
impl fmt::Debug for WakerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WakerConfig")
            .field("broker_url", &self.broker_url)
            .field("token", &format_args!("<{} characters>", self.token.len()))
            .field("host", &self.host)
            .finish()
    }
}

impl WakerConfig {
    /// Reads and checks the file; the error names the problem, never a value from it.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e.kind()))?;
        let config: Self = serde_json::from_str(&text)
            .map_err(|_| format!("{} is not {{broker_url, token}} JSON", path.display()))?;
        if !config.broker_url.starts_with("http://") {
            return Err(format!(
                "{}: broker_url must be an http:// address",
                path.display()
            ));
        }
        if config.token.trim().is_empty() {
            return Err(format!("{}: token is empty", path.display()));
        }
        if config
            .host
            .as_deref()
            .is_some_and(|h| host_name(h).as_deref() != Some(h))
        {
            return Err(format!(
                "{}: host must be lower-case letters, digits, '.' and '-'",
                path.display()
            ));
        }
        Ok(config)
    }

    /// The name spawn requests reach this machine by: `host` from the file, else the
    /// machine's name in its plain form.
    pub fn spawn_host(&self) -> Option<String> {
        self.host.clone().or_else(machine_name)
    }
}

/// A machine name in the form the broker takes: lower case, letters, digits, '.' and '-',
/// starting with a letter or digit, at most 63 characters; None when nothing is left.
pub fn host_name(raw: &str) -> Option<String> {
    let name: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        .take(63)
        .collect();
    let name = name.trim_start_matches(['.', '-']).to_owned();
    (!name.is_empty()).then_some(name)
}

/// This machine's own name.
pub fn machine_name() -> Option<String> {
    #[cfg(target_os = "linux")]
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    #[cfg(windows)]
    let raw = std::env::var("COMPUTERNAME").ok()?;
    host_name(&raw)
}

/// `Local\duplex-waker`, or with a `DUPLEX_WAKER_HOME` a name that also holds a hash of it
/// (FNV-1a over the folder's text, case-folded as Windows paths are).
#[cfg(windows)]
pub fn instance_name(home_override: Option<&std::ffi::OsStr>) -> String {
    match home_override {
        None => "Local\\duplex-waker".to_owned(),
        Some(home) => {
            let hash = home
                .to_string_lossy()
                .to_lowercase()
                .bytes()
                .fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
                    (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
                });
            format!("Local\\duplex-waker-{hash:016x}")
        }
    }
}

/// The folders the waker reads, from the user's environment.
#[derive(Clone, Debug)]
pub struct Paths {
    pub profile: PathBuf,
    #[cfg(windows)]
    pub local_app_data: PathBuf,
    #[cfg(windows)]
    pub app_data: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .ok_or_else(|| format!("{name} is not set"))
        };
        #[cfg(target_os = "linux")]
        let profile = {
            let profile = var("HOME")?;
            if !profile.is_absolute() {
                return Err("HOME must be an absolute path".to_owned());
            }
            if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|p| !Path::new(&p).is_absolute()) {
                return Err("CLAUDE_CONFIG_DIR must be an absolute path".to_owned());
            }
            profile
        };
        Ok(Self {
            #[cfg(target_os = "linux")]
            profile,
            #[cfg(windows)]
            profile: var("USERPROFILE")?,
            #[cfg(windows)]
            local_app_data: var("LOCALAPPDATA")?,
            #[cfg(windows)]
            app_data: var("APPDATA")?,
        })
    }

    /// `~/.duplex-chat`, or `DUPLEX_WAKER_HOME` for a waker run beside the
    /// installed one (its own waker.json and log, the same machine otherwise).
    pub fn duplex_dir(&self) -> PathBuf {
        std::env::var_os("DUPLEX_WAKER_HOME")
            .map_or_else(|| self.profile.join(".duplex-chat"), PathBuf::from)
    }

    /// The name of the mutex that keeps one waker per home: the installed one's is fixed, and
    /// a waker run with `DUPLEX_WAKER_HOME` has its own, so it can run beside the installed one.
    #[cfg(windows)]
    pub fn instance_name(&self) -> String {
        instance_name(std::env::var_os("DUPLEX_WAKER_HOME").as_deref())
    }

    pub fn config_file(&self) -> PathBuf {
        self.duplex_dir().join("waker.json")
    }

    pub fn log_file(&self) -> PathBuf {
        self.duplex_dir().join("waker.log")
    }

    /// The spawn policy, the day's starts and each worker's folder.
    pub fn spawn_paths(&self) -> crate::spawn::SpawnPaths {
        crate::spawn::SpawnPaths::under(&self.duplex_dir())
    }

    /// Claude Code's live-process records, `<pid>.json` each.
    pub fn claude_sessions(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
            return PathBuf::from(dir).join("sessions");
        }
        self.profile.join(".claude").join("sessions")
    }
}
