//! Proxy endpoints, one per configured model, agent runtime or one-shot command.

use crate::identity::{Runtime, title_problem};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub enum Backend {
    OpenCode {
        executable: PathBuf,
        model: String,
    },
    Command {
        executable: PathBuf,
        args: Vec<String>,
    },
    /// An agent runtime's own one-shot headless mode, a fresh run for each delivery: the
    /// runtime's headless arguments (`headless_args`), then `args`, with the prompt on stdin.
    Runtime {
        runtime: Runtime,
        executable: PathBuf,
        args: Vec<String>,
    },
}

impl Backend {
    /// The broker provider the endpoint registers as: the runtime's own for a runtime backend,
    /// so the panel names it, else `opencode`.
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Runtime { runtime, .. } => runtime.name(),
            _ => "opencode",
        }
    }
}

/// The arguments that run `runtime` once, headless, reading its prompt from stdin, as each
/// runtime's documentation and a measured run on 2026-12-17 give them (docs/runtimes.md).
/// Grok and Gemini CLI answer in JSON; Cursor, Devin and Pi print the answer as plain text.
/// Devin reads a prompt file and not stdin, so its prompt file is the process's stdin, which
/// needs a Unix system.
pub fn headless_args(runtime: Runtime) -> &'static [&'static str] {
    match runtime {
        Runtime::Grok => &["-p", "-", "--output-format", "json"],
        Runtime::Gemini => &["--output-format", "json"],
        Runtime::Cursor => &["--print", "--output-format", "text"],
        Runtime::Devin => &[
            "--print",
            "--prompt-file",
            "/dev/stdin",
            "--process-model",
            "in-process",
        ],
        Runtime::Pi => &["--print", "--no-session"],
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Endpoint {
    pub title: String,
    pub cwd: PathBuf,
    pub backend: Backend,
}

#[derive(Deserialize)]
struct Raw {
    sessions: Vec<RawEndpoint>,
}

#[derive(Deserialize)]
struct RawEndpoint {
    title: String,
    cwd: PathBuf,
    model: Option<String>,
    executable: Option<PathBuf>,
    command: Option<RawCommand>,
    runtime: Option<String>,
    args: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    executable: PathBuf,
    #[serde(default)]
    args: Vec<String>,
}

pub fn load(path: &Path) -> Result<Vec<Endpoint>, String> {
    let file = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {}", path.display(), e.kind()))?;
    let raw: Raw = serde_json::from_str(&file).map_err(|e| {
        format!(
            "invalid endpoint configuration in {} at line {}",
            path.display(),
            e.line()
        )
    })?;
    if raw.sessions.is_empty() {
        return Err(format!("{} names no proxy endpoint", path.display()));
    }

    let mut titles = BTreeSet::new();
    raw.sessions
        .into_iter()
        .map(|entry| {
            let title = entry.title;
            if let Some(problem) = title_problem(&title) {
                return Err(format!("invalid proxy title: {problem}"));
            }
            if !titles.insert(title.clone()) {
                return Err(format!("the title {title:?} is used twice"));
            }
            if entry.cwd.to_string_lossy().trim().is_empty() {
                return Err(format!("{title:?}: cwd is empty"));
            }
            if let Some(name) = entry.runtime {
                let runtime = Runtime::ALL
                    .into_iter()
                    .find(|r| r.name() == name)
                    .ok_or_else(|| {
                        format!("{title:?}: runtime is one of grok, gemini, cursor, devin or pi")
                    })?;
                if entry.model.is_some() || entry.command.is_some() {
                    return Err(format!(
                        "{title:?}: a runtime endpoint takes no model or command; pass a model in args"
                    ));
                }
                let executable = entry
                    .executable
                    .unwrap_or_else(|| PathBuf::from(runtime.program()));
                if executable.components().count() > 1 && !executable.is_absolute() {
                    return Err(format!(
                        "{title:?}: the executable is a name on PATH or an absolute path"
                    ));
                }
                return Ok(Endpoint {
                    title,
                    cwd: entry.cwd,
                    backend: Backend::Runtime {
                        runtime,
                        executable,
                        args: entry.args.unwrap_or_default(),
                    },
                });
            }
            if entry.args.is_some() {
                return Err(format!(
                    "{title:?}: args belong to a runtime endpoint; a command takes its own"
                ));
            }
            let backend = match (entry.model, entry.executable, entry.command) {
                (Some(model), executable, None)
                    if executable.as_ref().is_none_or(|path| path.is_absolute())
                        && model.split_once('/').is_some_and(|(p, m)| !p.is_empty() && !m.is_empty()) =>
                {
                    Backend::OpenCode {
                        executable: executable.unwrap_or_else(|| PathBuf::from("opencode")),
                        model,
                    }
                }
                (None, None, Some(command)) if command.executable.is_absolute() => Backend::Command {
                    executable: command.executable,
                    args: command.args,
                },
                _ => return Err(format!("{title:?}: specify a model as <provider>/<model> or a command, using an absolute path for an explicit executable")),
            };
            Ok(Endpoint {
                title,
                cwd: entry.cwd,
                backend,
            })
        })
        .collect()
}

/// Earlier duplex versions used the OpenCode session ID as the binding ID's native key.
/// Keep those bindings at cutover without starting, reading or extending the old sessions.
pub fn previous_bindings(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("cannot read the old binding map: {}", error.kind())),
    };
    serde_json::from_str(&contents).map_err(|_| "invalid old OpenCode binding map".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_line_names_its_provider_and_model() {
        let dir = std::env::temp_dir().join(format!("duplex-oc-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("opencode.json");
        std::fs::write(
            &path,
            r#"{"sessions":[{"title":"Proxy","cwd":"work","model":"provider/model"}]}"#,
        )
        .unwrap();
        let endpoints = load(&path).unwrap();
        assert_eq!(
            endpoints[0].backend,
            Backend::OpenCode {
                executable: "opencode".into(),
                model: "provider/model".into(),
            }
        );
        for invalid in [
            r#"{"sessions":[{"title":"Proxy ","cwd":"work","model":"provider/model"}]}"#,
            r#"{"sessions":[{"title":"Proxy","cwd":"work","model":"no-provider"}]}"#,
            r#"{"sessions":[{"title":"Proxy","cwd":"work","command":{"executable":"relative"}}]}"#,
            r#"{"sessions":[]}"#,
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(load(&path).is_err());
        }
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn a_runtime_line_names_a_known_runtime_and_runs_its_headless_mode() {
        let dir = std::env::temp_dir().join(format!("duplex-oc-runtime-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("opencode.json");
        // An absolute path on the platform the test runs on: `/opt/...` is not one on Windows.
        let cursor = if cfg!(windows) {
            r"C:\opt\cursor-agent"
        } else {
            "/opt/cursor-agent"
        };
        let config = serde_json::json!({"sessions": [
            {"title": "Grok proxy", "cwd": "work", "runtime": "grok"},
            {"title": "Cursor proxy", "cwd": "work", "runtime": "cursor", "executable": cursor, "args": ["--trust"]},
        ]});
        std::fs::write(&path, config.to_string()).unwrap();
        let endpoints = load(&path).unwrap();
        assert_eq!(
            endpoints[0].backend,
            Backend::Runtime {
                runtime: Runtime::Grok,
                executable: "grok".into(),
                args: vec![],
            }
        );
        assert_eq!(endpoints[0].backend.provider(), "grok");
        assert_eq!(
            endpoints[1].backend,
            Backend::Runtime {
                runtime: Runtime::Cursor,
                executable: cursor.into(),
                args: vec!["--trust".into()],
            }
        );
        assert_eq!(
            headless_args(Runtime::Grok),
            ["-p", "-", "--output-format", "json"]
        );
        for invalid in [
            r#"{"sessions":[{"title":"P","cwd":"w","runtime":"agent"}]}"#,
            r#"{"sessions":[{"title":"P","cwd":"w","runtime":"grok","model":"x/y"}]}"#,
            r#"{"sessions":[{"title":"P","cwd":"w","runtime":"pi","executable":"bin/pi"}]}"#,
            r#"{"sessions":[{"title":"P","cwd":"w","model":"x/y","args":["-v"]}]}"#,
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(load(&path).is_err(), "{invalid}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
