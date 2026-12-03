//! Proxy endpoints, one per configured model or one-shot command.

use crate::identity::title_problem;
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
}
