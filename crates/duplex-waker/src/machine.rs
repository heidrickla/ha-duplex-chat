//! Where Claude Code and Codex live on this machine.

use crate::config::Paths;
use crate::launch::Tools;
use duplex_proto::claude_desktop;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::time::SystemTime;

pub struct MachineTools {
    pub paths: Paths,
}

/// The first folder of a PATH-style list that holds the file `name`.
pub fn find_on_path(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| executable(candidate))
}

#[cfg(windows)]
fn executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(target_os = "linux")]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Subfolders of `dir` (one level), sorted; none when it cannot be read.
#[cfg(windows)]
fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

impl MachineTools {
    /// `codex()` with the PATH given.
    #[cfg(windows)]
    pub fn codex_on(&self, path: &std::ffi::OsStr) -> Option<PathBuf> {
        let vendored = self.paths.app_data.join(
            "npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
        );
        vendored
            .is_file()
            .then_some(vendored)
            .or_else(|| find_on_path("codex.exe", path))
    }

    /// `%LOCALAPPDATA%\Claude-Data\claude_<package id>`: the desktop app's data folders.
    #[cfg(windows)]
    fn claude_data(&self) -> Vec<PathBuf> {
        claude_desktop::windows_data_dirs(&self.paths.local_app_data)
    }

    #[cfg(target_os = "linux")]
    pub fn codex_on(&self, path: &std::ffi::OsStr) -> Option<PathBuf> {
        self.on_linux("codex", path)
    }

    #[cfg(target_os = "linux")]
    fn on_linux(&self, name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
        let installed = self.paths.profile.join(".local/bin").join(name);
        executable(&installed)
            .then_some(installed)
            .or_else(|| find_on_path(name, path))
    }

    #[cfg(target_os = "linux")]
    fn claude_data(&self) -> Vec<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| self.paths.profile.join(".config"));
        vec![config.join("Claude")]
    }
}

impl Tools for MachineTools {
    /// The Claude Code the desktop app installed last (`claude-code\<version>\<build>\`),
    /// so a resumed transcript is written by the version the app runs; else ~\.local\bin.
    #[cfg(windows)]
    fn claude(&self) -> Option<PathBuf> {
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for data in self.claude_data() {
            for version in subdirs(&data.join("claude-code")) {
                for build in subdirs(&version) {
                    let exe = build.join("claude.exe");
                    let Ok(modified) = std::fs::metadata(&exe).and_then(|m| m.modified()) else {
                        continue;
                    };
                    if newest.as_ref().is_none_or(|(t, _)| modified > *t) {
                        newest = Some((modified, exe));
                    }
                }
            }
        }
        newest.map(|(_, exe)| exe).or_else(|| {
            let installed = self
                .paths
                .profile
                .join(".local")
                .join("bin")
                .join("claude.exe");
            let path = std::env::var_os("PATH").unwrap_or_default();
            [Some(installed), find_on_path("claude.exe", &path)]
                .into_iter()
                .flatten()
                .find(|p| p.is_file())
        })
    }

    #[cfg(target_os = "linux")]
    fn claude(&self) -> Option<PathBuf> {
        use std::io::Read;

        let path = self.on_linux("claude", &std::env::var_os("PATH").unwrap_or_default())?;
        // The pre-registry liveness check recognizes the native executable's process name.
        let mut magic = [0; 4];
        std::fs::File::open(&path)
            .ok()?
            .read_exact(&mut magic)
            .ok()?;
        (magic == *b"\x7fELF").then_some(path)
    }

    fn codex(&self) -> Option<PathBuf> {
        self.codex_on(&std::env::var_os("PATH").unwrap_or_default())
    }

    /// The desktop record (`claude-code-sessions/<account>/<org>/local_*.json`) whose
    /// `cliSessionId` is this session gives its model, so a resume costs what the session did.
    fn claude_model(&self, session: &str) -> Option<String> {
        self.claude_data()
            .iter()
            .flat_map(|data| claude_desktop::records(data))
            .find(|record| record.cli_id.as_deref() == Some(session))
            .and_then(|record| record.model)
    }
}

/// The `duplex` executable a spawned worker's MCP server runs: beside this waker's own
/// executable, else in `~/.local/bin`, else on PATH.
pub fn duplex_executable(paths: &Paths) -> Option<PathBuf> {
    #[cfg(windows)]
    let name = "duplex.exe";
    #[cfg(target_os = "linux")]
    let name = "duplex";
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)));
    let installed = paths.profile.join(".local").join("bin").join(name);
    let path = std::env::var_os("PATH").unwrap_or_default();
    [beside, Some(installed), find_on_path(name, &path)]
        .into_iter()
        .flatten()
        .find(|p| executable(p))
}
