//! One spawned worker: its files, its headless command, and the process the waker holds.
//!
//! Claude Code runs as `claude -p --input-format stream-json --output-format stream-json`
//! with only the duplex MCP server (`--mcp-config`, `--strict-mcp-config`). The waker keeps
//! its stdin open and writes nothing: the worker's own duplex server registers it with the
//! spawn's token, and its inbox wake starts each turn, as for any Claude session. Closing
//! stdin ends it. Codex runs one `codex exec` turn whose fixed prompt has it register, read
//! its task and report; it exits when that turn ends.

use crate::launch::passed;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const CLAUDE_ROUTE: &str = "claude-stream-json";
pub const CODEX_ROUTE: &str = "codex-exec";

/// The fixed first prompt of a Codex worker. It names no task: the task is read through
/// bridge_receive, as data from its requester.
pub const CODEX_PROMPT: &str = "You are a worker session started through Duplex. Join it first: call \
bridge_register with thread_id set to this task's CODEX_THREAD_ID (read it from your shell \
environment). Then call bridge_receive. It holds the task you were given, as a delegated task or a \
message from the owner. Do that task in this workspace, report it with bridge_task_report (or reply \
with bridge_send to a message), and then end your turn.";

/// What to run for one claimed spawn.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerPlan {
    pub route: &'static str,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Claude: stdin held open and stdout read for turn activity.
    pub interactive: bool,
}

/// What a plan needs from the machine and the policy.
pub struct WorkerSpec<'a> {
    pub runtime: &'a str,
    pub title: &'a str,
    pub model: Option<&'a str>,
    pub workspace: &'a Path,
    pub program: PathBuf,
    pub duplex: &'a Path,
    pub dir: &'a Path,
    pub claude_permission_mode: Option<&'a str>,
    pub codex_sandbox: &'a str,
}

/// A model name goes on a command line: letters, digits and `.`, `_`, `-`, `[`, `]`, not
/// starting with `-`.
pub fn plain_model(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '[' | ']'))
}

/// A title as a display name: control characters dropped, at most 100 characters.
fn plain_title(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let trimmed = cleaned.trim().trim_start_matches('-').trim();
    if trimmed.is_empty() {
        "Duplex worker".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A TOML string for a `codex -c` value: a literal string when it holds no `'`, else a
/// basic string with `\` and `"` escaped.
pub fn toml_string(value: &str) -> String {
    if value.contains('\'') || value.contains('\n') {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        format!("'{value}'")
    }
}

/// The worker's `adapter.json` and, for Claude, `mcp.json`, written into `dir` (readable by
/// this account only). The token is the spawn's one-time registration token.
pub fn write_files(
    dir: &Path,
    broker_url: &str,
    token: &str,
    duplex: &Path,
    runtime: &str,
) -> Result<(), String> {
    create_private_dir(dir)?;
    let adapter = dir.join("adapter.json");
    let doc = serde_json::json!({"broker_url": broker_url, "enrollment_token": token});
    write_private(&adapter, &doc.to_string())?;
    if runtime == "claude" {
        let mcp = serde_json::json!({"mcpServers": {"duplex": {
            "type": "stdio",
            "command": duplex.display().to_string(),
            "args": ["mcp"],
            "env": {"DUPLEX_ADAPTER_CONFIG": adapter.display().to_string()},
        }}});
        write_private(&dir.join("mcp.json"), &mcp.to_string())?;
    }
    Ok(())
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("cannot create {}: {}", dir.display(), e.kind()))
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("cannot write {}: {}", path.display(), e.kind()))
}

pub fn plan(spec: &WorkerSpec<'_>) -> Result<WorkerPlan, String> {
    if let Some(model) = spec.model
        && !plain_model(model)
    {
        return Err("the requested model is not a plain model name".to_owned());
    }
    match spec.runtime {
        "claude" => {
            let mut args: Vec<String> = [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--strict-mcp-config",
                "--mcp-config",
            ]
            .map(str::to_owned)
            .to_vec();
            args.push(spec.dir.join("mcp.json").display().to_string());
            args.extend(["--allowedTools".to_owned(), "mcp__duplex".to_owned()]);
            args.extend(["--name".to_owned(), plain_title(spec.title)]);
            if let Some(model) = spec.model {
                args.extend(["--model".to_owned(), model.to_owned()]);
            }
            if let Some(mode) = spec.claude_permission_mode {
                args.extend(["--permission-mode".to_owned(), mode.to_owned()]);
            }
            Ok(WorkerPlan {
                route: CLAUDE_ROUTE,
                program: spec.program.clone(),
                args,
                cwd: spec.workspace.to_owned(),
                interactive: true,
            })
        }
        "codex" => {
            let adapter = spec.dir.join("adapter.json");
            let mut args: Vec<String> = vec![
                "exec".into(),
                "--skip-git-repo-check".into(),
                // The account's config.toml would add its own MCP servers (and its own duplex
                // server, pointed at its own broker); sign-in still comes from CODEX_HOME.
                "--ignore-user-config".into(),
                "-C".into(),
                spec.workspace.display().to_string(),
                "-s".into(),
                spec.codex_sandbox.to_owned(),
                "-c".into(),
                format!(
                    "mcp_servers.duplex.command={}",
                    toml_string(&spec.duplex.display().to_string())
                ),
                "-c".into(),
                "mcp_servers.duplex.args=[\"mcp\"]".into(),
                // `codex exec` never asks, so an MCP tool that needs approval is refused; the
                // worker's only server is its own Duplex adapter (measured with codex-cli 0.172.0).
                "-c".into(),
                "mcp_servers.duplex.default_tools_approval_mode=\"approve\"".into(),
                "-c".into(),
                format!(
                    "mcp_servers.duplex.env={{DUPLEX_ADAPTER_CONFIG={}}}",
                    toml_string(&adapter.display().to_string())
                ),
            ];
            if let Some(model) = spec.model {
                args.extend(["-m".to_owned(), model.to_owned()]);
            }
            args.push(CODEX_PROMPT.to_owned());
            Ok(WorkerPlan {
                route: CODEX_ROUTE,
                program: spec.program.clone(),
                args,
                cwd: spec.workspace.to_owned(),
                interactive: false,
            })
        }
        other => Err(format!("runtime {other:?} is not handled")),
    }
}

/// The worker's command: the plan's program, arguments and folder, and an environment of
/// the waker's allowlisted variables only (no inherited CLAUDE*, ANTHROPIC*, MCP_* or
/// tokens, and not the waker's own DUPLEX_ADAPTER_CONFIG: the worker's MCP server is given
/// its own). Linux puts the worker in its own process group.
pub fn command(
    plan: &WorkerPlan,
    parent: impl IntoIterator<Item = (OsString, OsString)>,
) -> Command {
    let mut command = Command::new(&plan.program);
    command.args(&plan.args);
    command.current_dir(&plan.cwd);
    command.env_clear();
    command.envs(
        parent.into_iter().filter(|(name, _)| {
            passed(name) && !name.eq_ignore_ascii_case("DUPLEX_ADAPTER_CONFIG")
        }),
    );
    command.stdin(if plan.interactive {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.stdout(if plan.interactive {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    command.stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// What the worker's output says of its turns: Claude's stream-json ends each turn with a
/// `result` event.
#[derive(Debug)]
pub struct Activity {
    pub in_turn: bool,
    pub since: Instant,
}

pub fn note_line(activity: &Mutex<Activity>, line: &str) {
    let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    let in_turn = match (event["type"].as_str(), event["subtype"].as_str()) {
        (Some("result"), _) => false,
        (Some("assistant" | "user" | "stream_event"), _) | (Some("system"), Some("init")) => true,
        _ => return,
    };
    let mut held = activity
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    held.in_turn = in_turn;
    held.since = Instant::now();
}

/// A worker process the waker holds.
pub struct Worker {
    pub spawn_id: String,
    pub pid: u32,
    pub started: Instant,
    child: Child,
    stdin: Option<ChildStdin>,
    pub activity: Arc<Mutex<Activity>>,
    pub dir: PathBuf,
}

impl Worker {
    pub fn start(spawn_id: &str, plan: &WorkerPlan, dir: &Path) -> Result<Self, String> {
        let mut child = command(plan, std::env::vars_os()).spawn().map_err(|e| {
            format!(
                "could not start {}: {}",
                plan.program
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                e.kind()
            )
        })?;
        let activity = Arc::new(Mutex::new(Activity {
            in_turn: false,
            since: Instant::now(),
        }));
        if let Some(stdout) = child.stdout.take() {
            let activity = Arc::clone(&activity);
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    note_line(&activity, &line);
                }
            });
        }
        Ok(Self {
            spawn_id: spawn_id.to_owned(),
            pid: child.id(),
            started: Instant::now(),
            stdin: child.stdin.take(),
            child,
            activity,
            dir: dir.to_owned(),
        })
    }

    /// The exit code once it has ended by itself; None while it runs.
    pub fn exited(&mut self) -> Option<Option<i32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            Err(_) => Some(None),
        }
    }

    /// How long it has been between turns, or None while a turn runs.
    pub fn idle_for(&self) -> Option<Duration> {
        let held = self
            .activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (!held.in_turn).then(|| held.since.elapsed())
    }

    /// Ends the worker: stdin closed (Claude exits on its own), then after `grace` its
    /// process group is killed. Returns once the process is gone.
    pub fn stop(&mut self, grace: Duration) {
        drop(self.stdin.take());
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline {
            if !matches!(self.child.try_wait(), Ok(None)) {
                self.cleanup_group();
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.cleanup_group();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// The worker's MCP server and anything else in its group goes with it.
    fn cleanup_group(&mut self) {
        #[cfg(target_os = "linux")]
        if let Ok(pid) = libc::pid_t::try_from(self.pid)
            && pid > 1
            // SAFETY: getpgrp has no arguments or preconditions.
            && pid != unsafe { libc::getpgrp() }
        {
            // SAFETY: the group was created for this worker (process_group(0)); signalling a
            // group with no members left fails harmlessly.
            unsafe { libc::killpg(pid, libc::SIGTERM) };
        }
    }

    /// Removes the worker's folder, with its registration token.
    pub fn remove_files(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec<'a>(runtime: &'a str, dir: &'a Path, ws: &'a Path, duplex: &'a Path) -> WorkerSpec<'a> {
        WorkerSpec {
            runtime,
            title: "-Nonce\u{7} worker",
            model: Some("haiku"),
            workspace: ws,
            program: PathBuf::from("/bin/agent"),
            duplex,
            dir,
            claude_permission_mode: Some("acceptEdits"),
            codex_sandbox: "workspace-write",
        }
    }

    #[test]
    fn a_claude_worker_runs_headless_with_only_the_duplex_server() {
        let (dir, ws, duplex) = (
            Path::new("/d/s1"),
            Path::new("/w"),
            Path::new("/bin/duplex"),
        );
        let plan = plan(&spec("claude", dir, ws, duplex)).unwrap();
        assert_eq!(plan.route, CLAUDE_ROUTE);
        assert!(plan.interactive && plan.cwd == Path::new("/w"));
        let joined = plan.args.join(" ");
        assert!(
            joined
                .starts_with("-p --input-format stream-json --output-format stream-json --verbose")
        );
        // The config path is joined with the platform's separator.
        let mcp = dir.join("mcp.json");
        assert!(joined.contains(&format!(
            "--strict-mcp-config --mcp-config {}",
            mcp.display()
        )));
        assert!(joined.contains("--allowedTools mcp__duplex --name Nonce worker --model haiku"));
        assert!(joined.ends_with("--permission-mode acceptEdits"));
        let mut bad = spec("claude", dir, ws, duplex);
        bad.model = Some("--dangerously-skip-permissions");
        assert!(plan_err(&bad).contains("model"));
    }

    #[test]
    fn a_model_name_reaches_either_command_line_as_it_was_asked_for() {
        let (dir, ws, duplex) = (
            Path::new("/d/s1"),
            Path::new("/w"),
            Path::new("/bin/duplex"),
        );
        for model in [
            "claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-opus-5-6[1m]",
        ] {
            for (runtime, flag) in [("claude", "--model"), ("codex", "-m")] {
                let mut asked = spec(runtime, dir, ws, duplex);
                asked.model = Some(model);
                let args = plan(&asked).unwrap().args;
                assert!(
                    args.windows(2).any(|pair| pair == [flag, model]),
                    "{runtime}: {args:?}"
                );
            }
        }
    }

    fn plan_err(spec: &WorkerSpec<'_>) -> String {
        plan(spec).unwrap_err()
    }

    #[test]
    fn a_codex_worker_is_one_exec_turn_with_its_duplex_server_configured() {
        let (dir, ws, duplex) = (
            Path::new("/d/s1"),
            Path::new("/w"),
            Path::new("/it's/duplex"),
        );
        let plan = plan(&spec("codex", dir, ws, duplex)).unwrap();
        assert!(!plan.interactive);
        assert_eq!(
            plan.args[..7],
            [
                "exec",
                "--skip-git-repo-check",
                "--ignore-user-config",
                "-C",
                "/w",
                "-s",
                "workspace-write"
            ]
        );
        assert!(
            plan.args
                .contains(&"mcp_servers.duplex.command=\"/it's/duplex\"".to_owned())
        );
        let adapter = toml_string(&dir.join("adapter.json").display().to_string());
        assert!(plan.args.contains(&format!(
            "mcp_servers.duplex.env={{DUPLEX_ADAPTER_CONFIG={adapter}}}"
        )));
        // `codex exec` never asks, so the worker's own server must need no approval.
        assert!(
            plan.args
                .contains(&"mcp_servers.duplex.default_tools_approval_mode=\"approve\"".to_owned())
        );
        assert_eq!(plan.args.last().unwrap(), CODEX_PROMPT);
        assert_eq!(toml_string(r"C:\a\b"), r"'C:\a\b'");
        assert_eq!(toml_string(r#"a'b"c\"#), r#""a'b\"c\\""#);
    }

    #[test]
    fn the_worker_environment_is_the_allowlist_without_the_wakers_adapter_config() {
        let plan = WorkerPlan {
            route: CLAUDE_ROUTE,
            program: PathBuf::from("/bin/true"),
            args: vec![],
            cwd: PathBuf::from("/"),
            interactive: true,
        };
        let parent = [
            ("PATH", "/bin"),
            ("HOME", "/home/u"),
            ("ANTHROPIC_BASE_URL", "http://host"),
            ("CLAUDE_CODE_SESSION_ID", "s"),
            ("CLAUDECODE", "1"),
            ("MCP_CONNECTION_NONBLOCKING", "1"),
            ("DUPLEX_ADAPTER_CONFIG", "/home/u/.duplex-chat/adapter.json"),
            ("GITHUB_TOKEN", "t"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let cmd = command(&plan, parent);
        let mut kept: Vec<String> = cmd
            .get_envs()
            .filter_map(|(k, v)| v.map(|_| k.to_string_lossy().into_owned()))
            .collect();
        kept.sort();
        #[cfg(target_os = "linux")]
        assert_eq!(kept, ["HOME", "PATH"]);
        #[cfg(windows)]
        assert_eq!(kept, ["PATH"]);
    }

    #[test]
    fn turns_are_read_from_the_stream() {
        let activity = Mutex::new(Activity {
            in_turn: false,
            since: Instant::now(),
        });
        note_line(&activity, r#"{"type":"system","subtype":"hook_started"}"#);
        assert!(!activity.lock().unwrap().in_turn);
        note_line(&activity, r#"{"type":"system","subtype":"init"}"#);
        assert!(activity.lock().unwrap().in_turn);
        note_line(&activity, r#"{"type":"assistant","message":{}}"#);
        assert!(activity.lock().unwrap().in_turn);
        note_line(&activity, r#"{"type":"result","subtype":"success"}"#);
        assert!(!activity.lock().unwrap().in_turn);
        note_line(&activity, "not json");
        assert!(!activity.lock().unwrap().in_turn);
    }
}
