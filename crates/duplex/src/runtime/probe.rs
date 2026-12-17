//! Start-time probes: what the adapter can check of its runtime before any message, with no
//! side effect. A probe that runs a binary and ends cleanly is cached by its path and version
//! in `~/.duplex-chat/probes.json`, since its answer is fixed for that binary.

use super::contract::{Clause, Evidence, Observation, Verdict, classify};
use crate::identity::{Participant, Runtime, UNKNOWN, WINDOWS_PIPE_PREFIX, command, run_for};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// The probes for `identity`, with the runtime versions it found. `cache` is `probes.json`.
pub fn at_start(
    identity: &Participant,
    home: &Path,
    runtime: &HashMap<String, String>,
    cache: &Path,
) -> Vec<(Clause, Verdict)> {
    match identity {
        Participant::Codex(task) => {
            let version = runtime.get("codex").map_or(UNKNOWN, String::as_str);
            match queue_help(&task.codex_argv, version, cache) {
                Ok(help) => classify(&Observation::QueueHelp(&help))
                    .into_iter()
                    .collect(),
                Err(evidence) => vec![(Clause::CodexQueueFlags, Verdict::Fault(evidence))],
            }
        }
        Participant::Claude(session) => {
            let (path, token) = session.inbox();
            let mut found = vec![(Clause::ClaudeInboxAccepts, inbox(path, token))];
            found.extend(classify(&Observation::Record(&session.registry(home))));
            found
        }
        Participant::Pull(session) if session.runtime == Runtime::Grok => {
            let id = session.from_env.then_some(session.session_id.as_str());
            vec![(Clause::GrokMcpSessionEnv, grok_session_env(id))]
        }
        Participant::Gui(_) | Participant::Pull(_) => Vec::new(),
    }
}

/// `grok.mcp.session_env`: Grok named the session to its MCP server in `GROK_SESSION_ID`, a
/// non-blank value with no path separator (Grok 1.0.112 gives the session's UUID). `id` is that
/// variable's value, None when it is unset.
pub fn grok_session_env(id: Option<&str>) -> Verdict {
    match id.map(str::trim) {
        Some(id) if !id.is_empty() && !id.contains(['/', '\\']) && id.len() <= 128 => Verdict::Pass,
        Some(_) => Verdict::Breach(Evidence::new(
            "GROK_SESSION_ID is not a session id",
            None,
            "",
        )),
        None => Verdict::Breach(Evidence::new(
            "Grok gave its MCP server no GROK_SESSION_ID",
            None,
            "",
        )),
    }
}

/// The inbox is named and has a token, and its pipe or socket exists. Nothing connects: a
/// Windows pipe is looked for in the pipe namespace, a socket by its path.
pub fn inbox(path: &str, token: &str) -> Verdict {
    let exists = match path.strip_prefix(WINDOWS_PIPE_PREFIX) {
        Some(name) => std::fs::read_dir(WINDOWS_PIPE_PREFIX)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name)),
        None => Path::new(path).exists(),
    };
    if !token.is_empty() && exists {
        return Verdict::Pass;
    }
    let observed = if token.is_empty() {
        "the inbox has no token"
    } else {
        "the inbox pipe or socket does not exist"
    };
    Verdict::Breach(Evidence::new(observed, None, ""))
}

/// What `codex queue --help` prints for this binary: from the cache when the binary and its
/// version were probed before, else run. A run that did not end cleanly (it could not start,
/// timed out, exited non-zero or printed text that is not UTF-8) is a fault and is never
/// kept; only a clean help text of a known version is cached.
fn queue_help(argv: &[String], version: &str, cache: &Path) -> Result<String, Evidence> {
    let binary = argv
        .first()
        .ok_or_else(|| Evidence::new("no codex binary", None, ""))?;
    let key = format!("{binary}|{version}");
    let mut held: Map<String, Value> = std::fs::read_to_string(cache)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if let Some(help) = held.get(&key).and_then(|e| e["queue_help"].as_str()) {
        return Ok(help.to_owned());
    }
    let mut program = argv.to_vec();
    program.extend(["queue", "--help"].map(str::to_owned));
    let (status, out, err) = run_for(command(&program), Duration::from_secs(10))
        .map_err(|e| Evidence::new("codex queue --help did not run", None, &e.to_string()))?;
    let (Ok(out), Ok(err)) = (String::from_utf8(out), String::from_utf8(err)) else {
        return Err(Evidence::new(
            "codex queue --help printed text that is not UTF-8",
            status.code(),
            "",
        ));
    };
    let help = format!("{out}{err}");
    if !status.success() {
        return Err(Evidence::new(
            "codex queue --help exited non-zero",
            status.code(),
            &help,
        ));
    }
    if version != UNKNOWN {
        held.insert(key, serde_json::json!({"queue_help": help}));
        if let Some(dir) = cache.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(cache, Value::Object(held).to_string());
    }
    Ok(help)
}

// The one writer of a test's fake executable, shared with the integration tests.
#[cfg(test)]
#[path = "../../tests/common/mod.rs"]
mod test_common;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::CodexTask;
    use std::path::PathBuf;
    use test_common::write_executable;

    /// A fresh folder for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("duplex-probe-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A `codex` that prints `help` and exits with `code`, counting its runs in `runs.txt`.
    fn fake_codex(dir: &Path, help: &[u8], code: i32) -> String {
        std::fs::write(dir.join("help.txt"), help).unwrap();
        let (name, body) = if cfg!(windows) {
            (
                "codex.cmd",
                format!(
                    "@echo off\r\necho run>> \"%~dp0runs.txt\"\r\ntype \"%~dp0help.txt\"\r\nexit /b {code}\r\n"
                ),
            )
        } else {
            (
                "codex",
                format!(
                    "#!/bin/sh\necho run >> \"$(dirname \"$0\")/runs.txt\"\ncat \"$(dirname \"$0\")/help.txt\"\nexit {code}\n"
                ),
            )
        };
        let path = dir.join(name);
        write_executable(&path, &body);
        path.display().to_string()
    }

    fn runs(dir: &Path) -> usize {
        std::fs::read_to_string(dir.join("runs.txt"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    #[test]
    fn the_queue_probe_runs_once_per_binary_and_version() {
        let dir = scratch("once");
        let argv = vec![fake_codex(&dir, b"--thread --message", 0)];
        let cache = dir.join("probes.json");
        for _ in 0..2 {
            let help = queue_help(&argv, "0.173.0", &cache).unwrap();
            assert!(matches!(
                classify(&Observation::QueueHelp(&help)).unwrap().1,
                Verdict::Breach(_)
            ));
        }
        assert_eq!(runs(&dir), 1, "the second probe is read from the cache");
        queue_help(&argv, UNKNOWN, &cache).unwrap();
        queue_help(&argv, UNKNOWN, &cache).unwrap();
        assert_eq!(runs(&dir), 3, "an unknown version is never cached");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_help_run_is_a_fault_and_is_not_cached() {
        let full = b"--thread --message --resume".as_slice();
        let cases = [
            ("exit", full, 2, "codex queue --help exited non-zero"),
            (
                "utf8",
                b"--thread \xff\xfe --message --resume".as_slice(),
                0,
                "codex queue --help printed text that is not UTF-8",
            ),
        ];
        for (name, help, code, observed) in cases {
            let dir = scratch(name);
            let mut task = CodexTask::new("t-1", "task", ".");
            task.codex_argv = vec![fake_codex(&dir, help, code)];
            let cache = dir.join("probes.json");
            let runtime = HashMap::from([("codex".to_owned(), "0.173.0".to_owned())]);
            for _ in 0..2 {
                let found = at_start(&Participant::Codex(task.clone()), &dir, &runtime, &cache);
                let [(clause, Verdict::Fault(evidence))] = found.as_slice() else {
                    panic!("{name}: {found:?}");
                };
                assert_eq!(*clause, Clause::CodexQueueFlags, "{name}");
                assert_eq!(evidence.observed, observed, "{name}");
            }
            assert_eq!(
                runs(&dir),
                2,
                "{name}: a failed run is run again, never read back"
            );
            assert!(!cache.exists(), "{name}: nothing is written to probes.json");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_grok_server_passes_with_a_session_id_and_breaches_without_one() {
        assert_eq!(
            grok_session_env(Some("3d282896-7751-42a7-905c-d391c95af9d3")),
            Verdict::Pass
        );
        for bad in [None, Some(""), Some("  "), Some("a/b"), Some("a\\b")] {
            assert!(
                matches!(grok_session_env(bad), Verdict::Breach(_)),
                "{bad:?}"
            );
        }
        assert!(matches!(
            grok_session_env(Some(&"x".repeat(129))),
            Verdict::Breach(_)
        ));
    }

    #[test]
    fn an_inbox_needs_its_token_and_its_socket() {
        let missing = if cfg!(windows) {
            r"\\.\pipe\duplex-test-no-such-inbox"
        } else {
            "/nonexistent/duplex.sock"
        };
        assert!(matches!(inbox(missing, "t"), Verdict::Breach(_)));
        let here = std::env::current_dir().unwrap().display().to_string();
        assert_eq!(inbox(&here, "t"), Verdict::Pass);
        assert!(matches!(inbox(&here, ""), Verdict::Breach(_)));
    }
}
