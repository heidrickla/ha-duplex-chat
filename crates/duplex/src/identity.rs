//! Who the adapter serves: a Claude Code session (woken through its inbox) or a Codex task
//! (woken with `codex queue`).

use crate::config::{profile_dir, roaming_app_data};
use crate::runtime::{Exit, WakeOutcome};
use crate::watch::grok::GrokSource;
use crate::watch::sources::{ClaudeSource, CodexSource};
use crate::watch::{Event, Source, Turn};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const WINDOWS_PIPE_PREFIX: &str = r"\\.\pipe\";
pub const UNKNOWN: &str = "unknown";
/// The longest session title the broker takes, in code points (registration and retitle).
pub const TITLE_MAX: usize = 200;

/// A title in the one normal form the broker takes (adapter contract, Session titles), or None
/// when nothing is left: each control character (Unicode Cc) becomes a space, whitespace is
/// trimmed from both ends, and the rest is cut to `TITLE_MAX` and trimmed again. Outside Cc,
/// `char::is_whitespace` and the broker's `str.isspace` are the same set, so the broker finds
/// no edge to object to. Every title the adapter sends goes through this.
pub fn title_form(raw: &str) -> Option<String> {
    let spaced: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let cut: String = spaced.trim().chars().take(TITLE_MAX).collect();
    let title = cut.trim_end();
    (!title.is_empty()).then(|| title.to_owned())
}

/// A name with its case removed, the one way duplex and the broker compare names without case:
/// Unicode full case folding, as the broker's `str.casefold` does it ("Straße" and "STRASSE"
/// fold alike), from the table tools/casefold_table.py writes from that Python. broker_it.rs
/// checks it against the broker's Python for every code point.
pub fn fold_case(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for c in name.chars() {
        match crate::casefold::FOLDS.binary_search_by_key(&c, |&(from, _)| from) {
            Ok(i) => folded.push_str(crate::casefold::FOLDS[i].1),
            Err(_) => folded.push(c),
        }
    }
    folded
}

/// Why the broker would refuse `title`, or None: the broker's `ids.title_problem`, word for
/// word. A title the adapter does not make (an `opencode.json` entry) is checked with this, and
/// refused, never rewritten. `title_form` gives a title this finds no problem with.
pub fn title_problem(title: &str) -> Option<&'static str> {
    if title.is_empty() {
        Some("a session title cannot be empty")
    } else if title.chars().count() > TITLE_MAX {
        Some("a session title is at most 200 characters")
    } else if title.chars().any(char::is_control) {
        Some("a session title cannot hold a control character")
    } else if title.starts_with(char::is_whitespace) || title.ends_with(char::is_whitespace) {
        Some("a session title cannot begin or end with whitespace")
    } else {
        None
    }
}

/// The only variables a process this adapter starts is given: where it finds its own login
/// and tools, never a credential held by the session that runs the adapter.
pub const CHILD_ENV: [&str; 16] = [
    "CODEX_HOME",
    "USERPROFILE",
    "HOME",
    "APPDATA",
    "LOCALAPPDATA",
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SystemDrive",
    "ComSpec",
    "TEMP",
    "TMP",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERNAME",
    "LANG",
];

/// The environment for a process the adapter starts: `CHILD_ENV` names only.
pub fn child_env(source: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    // Windows names are case-insensitive: match them so, and keep the name as the system spells it.
    source
        .filter(|(name, _)| {
            CHILD_ENV
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(name))
        })
        .collect()
}

/// A command with a cleared environment holding only `CHILD_ENV` names from the current one.
pub(crate) fn command(program: &[String]) -> Command {
    let mut command = Command::new(&program[0]);
    command.args(&program[1..]);
    command.env_clear();
    command.envs(child_env(std::env::vars()));
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

/// Runs a command to its end or `limit`, returning its status and the end of its stderr.
pub(crate) fn run_for(
    mut command: Command,
    limit: Duration,
) -> io::Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let drain = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let out = drain(Box::new(child.stdout.take().expect("piped")));
    let err = drain(Box::new(child.stderr.take().expect("piped")));
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            let out = out.join().unwrap_or_default();
            let err = err.join().unwrap_or_default();
            return Ok((status, out, err));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out after {} s", limit.as_secs()),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Writes one message into a Claude Code session's inbox: an auth line, then the message.
/// A Windows named pipe is opened as a file; anything else is a Unix socket.
pub fn post_to_inbox(path: &str, token: &str, text: &str) -> io::Result<()> {
    let payload = format!(
        "{}\n{}\n",
        json!({"type": "auth", "token": token}),
        json!({"type": "user", "message": {"role": "user", "content": text}})
    );
    if path.starts_with(WINDOWS_PIPE_PREFIX) {
        let mut pipe = std::fs::OpenOptions::new().write(true).open(path)?;
        return pipe.write_all(payload.as_bytes());
    }
    #[cfg(unix)]
    {
        let mut socket = std::os::unix::net::UnixStream::connect(path)?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        socket.write_all(payload.as_bytes())
    }
    #[cfg(not(unix))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "an inbox that is not a named pipe needs Unix sockets",
    ))
}

/// A Claude Code session: its inbox and id come from the environment its server inherits.
#[derive(Clone)]
pub struct SessionIdentity {
    pub session_id: String,
    pub pid: String,
    inbox: String,
    inbox_token: String,
}

impl SessionIdentity {
    /// The session id and inbox are required. `CLAUDE_PID` is optional: Claude Code gives it
    /// to Bash but not to MCP servers.
    pub fn from_env(env: &HashMap<String, String>) -> Option<Self> {
        if !missing_inbox_vars(env).is_empty() {
            return None;
        }
        let get = |name: &str| env.get(name).cloned().unwrap_or_default();
        Some(Self {
            session_id: get(SESSION_VARS[0]),
            pid: get("CLAUDE_PID"),
            inbox: get(SESSION_VARS[1]),
            inbox_token: get(SESSION_VARS[2]),
        })
    }

    /// The inbox's path and token.
    pub(crate) fn inbox(&self) -> (&str, &str) {
        (&self.inbox, &self.inbox_token)
    }

    /// This session's record in `~/.claude/sessions`: `<pid>.json` when the pid is known, else
    /// the `*.json` whose sessionId matches. Never the key files.
    pub fn registry(&self, home: &Path) -> Value {
        let folder = home.join(".claude").join("sessions");
        let candidates: Vec<PathBuf> = if self.pid.is_empty() {
            let mut all: Vec<PathBuf> = std::fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "json"))
                .collect();
            all.sort();
            all
        } else {
            vec![folder.join(format!("{}.json", self.pid))]
        };
        for path in candidates {
            let Some(data) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            else {
                continue;
            };
            if data.get("sessionId").and_then(Value::as_str) == Some(&self.session_id) {
                return data;
            }
        }
        json!({})
    }

    pub(crate) fn frontend(&self, home: &Path) -> Option<&'static str> {
        let record = self.registry(home);
        // A standalone CLI can inherit the Desktop entrypoint. Desktop also assigns a host session.
        let host_session = record["hostSessionId"]
            .as_str()
            .is_some_and(|id| id.starts_with("local_") && id.len() > "local_".len());
        match (record["entrypoint"].as_str(), host_session) {
            (Some("claude-desktop"), true) => Some("desktop"),
            (Some("cli"), false) => Some("cli"),
            _ => None,
        }
    }

    fn cwd(&self, home: &Path) -> String {
        self.registry(home)
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
            .map_or_else(current_dir, str::to_owned)
    }
}

fn current_dir() -> String {
    std::env::current_dir().map_or_else(|_| ".".to_owned(), |d| d.display().to_string())
}

/// What `codex --version` reports for the binary the wake runs, or "unknown".
pub fn codex_version(argv: &[String]) -> String {
    let mut program = argv.to_vec();
    program.push("--version".to_owned());
    let Ok((status, out, _)) = run_for(command(&program), Duration::from_secs(10)) else {
        return UNKNOWN.to_owned();
    };
    let out = String::from_utf8_lossy(&out);
    let found = out.split_whitespace().find(|word| {
        word.chars().next().is_some_and(|c| c.is_ascii_digit()) && word.matches('.').count() >= 2
    });
    match (status.success(), found) {
        (true, Some(version)) => version.to_owned(),
        _ => UNKNOWN.to_owned(),
    }
}

/// The program that queues a line into a Codex thread: `DUPLEX_CODEX`, else the vendored
/// binary of the npm package when present, else `codex` from the PATH.
pub fn default_codex_argv() -> Vec<String> {
    if let Some(program) = std::env::var_os("DUPLEX_CODEX").filter(|v| !v.is_empty()) {
        return vec![program.to_string_lossy().into_owned()];
    }
    if let Some(roaming) = roaming_app_data() {
        let vendored = roaming.join(
            "npm/node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
        );
        if vendored.is_file() {
            return vec![vendored.display().to_string()];
        }
    }
    vec!["codex".to_owned()]
}

/// A Codex task that registered itself with `bridge_register`. Codex gives its MCP servers
/// no thread id, so the task passes its own `CODEX_THREAD_ID`. The wake is
/// `codex queue --resume`: the app-server holding the thread runs the queued line once the
/// task is idle, and a thread nothing holds is resumed in the local daemon.
#[derive(Clone)]
pub struct CodexTask {
    pub thread_id: String,
    pub title_text: String,
    pub cwd: String,
    pub codex_argv: Vec<String>,
}

impl CodexTask {
    pub fn new(thread_id: &str, title: &str, cwd: &str) -> Self {
        Self {
            thread_id: thread_id.to_owned(),
            title_text: title.to_owned(),
            cwd: cwd.to_owned(),
            codex_argv: default_codex_argv(),
        }
    }

    /// The raw outcome: how `codex queue` exited and what it printed, or why it could not run
    /// to its end. The runtime contract judges it.
    fn wake(&self, text: &str) -> WakeOutcome {
        let mut program = self.codex_argv.clone();
        program.extend(
            [
                "queue",
                "--thread",
                &self.thread_id,
                "--message",
                text,
                "--resume",
            ]
            .map(str::to_owned),
        );
        let (status, _, stderr) = run_for(command(&program), Duration::from_secs(60))?;
        Ok(Exit {
            code: status.code(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }
}

/// What a runtime's `--version` prints for the program `argv` runs, or "unknown": the first
/// word that starts with a digit and holds two dots. `env` is added to the allowlisted
/// environment (Grok's updater switch, say).
pub fn program_version(argv: &[String], env: &[(&str, &str)]) -> String {
    let mut program = argv.to_vec();
    program.push("--version".to_owned());
    let mut run = command(&program);
    run.envs(env.iter().copied());
    let Ok((status, out, _)) = run_for(run, Duration::from_secs(10)) else {
        return UNKNOWN.to_owned();
    };
    let out = String::from_utf8_lossy(&out);
    let found = out.split_whitespace().find(|word| {
        word.chars().next().is_some_and(|c| c.is_ascii_digit()) && word.matches('.').count() >= 2
    });
    match (status.success(), found) {
        (true, Some(version)) => version.to_owned(),
        _ => UNKNOWN.to_owned(),
    }
}

/// A runtime whose sessions join by pull: the session reads its mail when its own model calls
/// `bridge_receive`, since none of them offers a route to put a line into a live session that
/// another process owns (docs/feasibility.md). Pi has no MCP client, so it joins only as a proxy
/// endpoint (`duplex opencode`); it is here for its name and its program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    Grok,
    Gemini,
    Cursor,
    Devin,
    Pi,
}

impl Runtime {
    pub const ALL: [Self; 5] = [
        Self::Grok,
        Self::Gemini,
        Self::Cursor,
        Self::Devin,
        Self::Pi,
    ];

    /// The broker's provider name, the `Estate-Client` value and the `runtime` key.
    pub fn name(self) -> &'static str {
        match self {
            Self::Grok => "grok",
            Self::Gemini => "gemini",
            Self::Cursor => "cursor",
            Self::Devin => "devin",
            Self::Pi => "pi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Grok => "Grok",
            Self::Gemini => "Gemini",
            Self::Cursor => "Cursor",
            Self::Devin => "Devin",
            Self::Pi => "Pi",
        }
    }

    /// The command line's name. Cursor's CLI is `cursor-agent`: its installer also takes
    /// `agent`, which another tool (Grok) may own on the same machine, so `agent` is never
    /// taken as Cursor.
    pub fn program(self) -> &'static str {
        match self {
            Self::Grok => "grok",
            Self::Gemini => "gemini",
            Self::Cursor => "cursor-agent",
            Self::Devin => "devin",
            Self::Pi => "pi",
        }
    }

    pub fn endpoint_ref(self) -> &'static str {
        match self {
            Self::Grok => "grok-mcp-pull",
            Self::Gemini => "gemini-mcp-pull",
            Self::Cursor => "cursor-mcp-pull",
            Self::Devin => "devin-mcp-pull",
            Self::Pi => "pi-mcp-pull",
        }
    }

    /// The variable the runtime gives its MCP servers that names the session, where it gives
    /// one: Grok 1.0.112 gives `GROK_SESSION_ID` (measured). Gemini 0.74.0 and Cursor
    /// 2026.12.15 give none (measured); Devin is unmeasured.
    pub fn session_var(self) -> Option<&'static str> {
        matches!(self, Self::Grok).then_some("GROK_SESSION_ID")
    }

    /// Variables a one-shot run of the runtime (`duplex opencode`) keeps from the adapter's own
    /// environment, beyond `CHILD_ENV`: where the runtime keeps its sign-in and its documented
    /// key variables. Cursor 2026.12.15 reads its sign-in from the desktop keyring, which it
    /// reaches only with `DISPLAY` and `DBUS_SESSION_BUS_ADDRESS` (measured: without either it
    /// reports itself not logged in).
    pub fn passed_env(self) -> &'static [&'static str] {
        match self {
            Self::Grok => &["GROK_HOME", "XAI_API_KEY"],
            Self::Gemini => &[
                "GEMINI_CLI_HOME",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_CLOUD_PROJECT",
            ],
            Self::Cursor => &["DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "CURSOR_API_KEY"],
            Self::Devin => &["XDG_CONFIG_HOME", "XDG_DATA_HOME"],
            Self::Pi => &["PI_CODING_AGENT_DIR"],
        }
    }

    /// Variables the version probe sets: Grok updates itself on a run unless told not to.
    pub fn version_env(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Grok => &[("GROK_DISABLE_AUTOUPDATER", "1")],
            _ => &[],
        }
    }
}

/// Grok's home: `GROK_HOME`, else `~/.grok`.
pub fn grok_home(env: &HashMap<String, String>, home: &Path) -> PathBuf {
    env.get("GROK_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".grok"), PathBuf::from)
}

/// A session of a pull runtime. `from_env` is whether its id came from the runtime's own
/// variable (`Runtime::session_var`); otherwise the session gave it to `bridge_register`, or,
/// with none given, it is this server's process identity (`process_session_id`).
#[derive(Clone)]
pub struct PullSession {
    pub runtime: Runtime,
    pub session_id: String,
    pub title_text: String,
    pub cwd: String,
    pub from_env: bool,
    /// Where Grok keeps its sessions (`grok_home`); unused by the other runtimes.
    pub runtime_home: PathBuf,
}

impl PullSession {
    fn argv(&self) -> Vec<String> {
        vec![self.runtime.program().to_owned()]
    }
}

/// A session id for a runtime that names none to its MCP server: the runtime's process (this
/// server's parent) and when it started, so it is stable for that process's life and a
/// restarted runtime is a new session.
pub fn process_session_id(runtime: Runtime) -> String {
    let parent = parent_process().map_or(0, |(pid, _)| pid);
    let started = std::fs::read_to_string(format!("/proc/{parent}/stat"))
        .ok()
        .and_then(|stat| {
            // Field 22, counted after the command name's closing parenthesis.
            let rest = stat.rsplit_once(')')?.1.to_owned();
            rest.split_whitespace().nth(19).map(str::to_owned)
        })
        .unwrap_or_else(|| "0".to_owned());
    format!("{}-proc-{parent}-{started}", runtime.name())
}

/// Who an adapter serves.
#[derive(Clone)]
pub enum Participant {
    Claude(SessionIdentity),
    Codex(CodexTask),
    Gui(GuiConversation),
    Pull(PullSession),
}

/// An App conversation named by a guarded PreToolUse invocation. A GUI MCP process may
/// serve several of these; it has no route to prompt an idle conversation.
#[derive(Clone)]
pub struct GuiConversation {
    pub id: String,
    pub workspace: String,
}

/// The reader of a session whose runtime writes nothing the adapter reads.
struct NoSource;

impl Source for NoSource {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        (Turn::UNKNOWN, Vec::new())
    }

    fn peek_turn(&mut self) -> Turn {
        Turn::UNKNOWN
    }
}

impl Participant {
    pub fn provider(&self) -> &'static str {
        match self {
            Self::Claude(_) => "claude",
            Self::Codex(_) => "codex",
            Self::Gui(_) => "antigravity",
            Self::Pull(s) => s.runtime.name(),
        }
    }

    pub fn endpoint_ref(&self) -> &'static str {
        match self {
            Self::Claude(_) => "claude-inbox",
            Self::Codex(_) => "codex-queue",
            Self::Gui(_) => "antigravity-gui-mcp",
            Self::Pull(s) => s.runtime.endpoint_ref(),
        }
    }

    /// The inbox starts an idle session and drains at the next tool round of a running turn,
    /// so auto, queue (held by the broker until the turn ends) and steer write it. An MCP
    /// server has no route to interrupt its session, so never restart. `codex queue --resume`
    /// starts an idle thread and otherwise runs after the current turn; only the desktop
    /// app's own app-server can steer or interrupt its turns. A session that reads on demand
    /// takes what it reads in its own turn, so it declares auto alone.
    pub fn send_modes(&self) -> &'static [&'static str] {
        match self {
            Self::Claude(_) => &["auto", "queue", "steer"],
            Self::Codex(_) => &["auto", "queue"],
            Self::Gui(_) | Self::Pull(_) => &["auto"],
        }
    }

    /// What a successful wake proves of the line, as the reason the delivery is reported
    /// accepted with, or None where it proves nothing. The Claude inbox answers nothing (a
    /// refused token is closed unanswered, an accepted message gets no reply), so the delivery
    /// stays dispatching, under the broker's ladder, until read. `codex queue` exits 0 once the
    /// line is in the thread's queue, which is "queued"; a turn takes it later.
    pub fn wake_confirms(&self) -> Option<&'static str> {
        matches!(self, Self::Codex(_)).then_some("queued")
    }

    /// Whether the session is woken by one notice at a time and not a line per message: a Codex
    /// thread queues every line it is sent, and each one costs a turn.
    pub fn one_notice(&self) -> bool {
        matches!(self, Self::Codex(_))
    }

    /// Whether the session reads only when its own tool asks (`delivery: on_demand`): nothing
    /// wakes it, and the broker hands a delivery out only to a pull claim.
    pub fn on_demand(&self) -> bool {
        matches!(self, Self::Gui(_) | Self::Pull(_))
    }

    /// The client this session declares to the broker (`Estate-Client`), from the estate's name
    /// table; the session it serves is its `native_id`. The adapter knows both, so it never
    /// reads them from its process tree, which a Codex app-server shares among threads.
    pub fn declared_client(&self) -> &'static str {
        self.provider()
    }

    pub fn native_id(&self) -> &str {
        match self {
            Self::Claude(s) => &s.session_id,
            Self::Codex(t) => &t.thread_id,
            Self::Gui(g) => &g.id,
            Self::Pull(s) => &s.session_id,
        }
    }

    /// The name the session's runtime gives it now, in `title_form`, or None when it gives
    /// none: the Claude session record's `name`. The record is the one `registry` finds, whose
    /// `sessionId` is this session's, so a reused pid or a stray file never names it. A Codex
    /// task names itself once, in `bridge_register`: it has no source for a rename yet, and one
    /// plugs in here.
    pub fn current_title(&self, home: &Path) -> Option<String> {
        match self {
            Self::Claude(s) => title_form(s.registry(home).get("name").and_then(Value::as_str)?),
            Self::Codex(_) | Self::Gui(_) | Self::Pull(_) => None,
        }
    }

    /// The title the session registers with: its runtime's name for it (`current_title`), else
    /// `fallback_title`.
    pub fn title(&self, home: &Path) -> String {
        self.current_title(home)
            .unwrap_or_else(|| self.fallback_title(home))
    }

    /// The title that needs no runtime name, in `title_form`: the Claude session's folder and
    /// the start of its id, or the title the Codex task gave; the provider's name when neither
    /// leaves anything. A Claude session registers with it when the broker refuses its
    /// runtime's name.
    pub fn fallback_title(&self, home: &Path) -> String {
        let given = match self {
            Self::Claude(s) => {
                let cwd = s.cwd(home);
                let base = Path::new(&cwd)
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                format!(
                    "{base} {}",
                    s.session_id.chars().take(6).collect::<String>()
                )
            }
            Self::Codex(t) => t.title_text.clone(),
            Self::Gui(g) => format!("Antigravity GUI {}", &g.id[..8]),
            Self::Pull(s) => pull_title(s),
        };
        title_form(&given).unwrap_or_else(|| self.provider().to_owned())
    }

    pub fn workspace(&self, home: &Path) -> String {
        match self {
            Self::Claude(s) => s.cwd(home),
            Self::Codex(t) => t.cwd.clone(),
            Self::Gui(g) => g.workspace.clone(),
            Self::Pull(s) => s.cwd.clone(),
        }
    }

    /// The runtime version hosting this session: from the session record for Claude (MCP
    /// servers get no version variable), from `codex --version` for Codex.
    pub fn runtime(&self, home: &Path) -> HashMap<String, String> {
        match self {
            Self::Claude(s) => {
                let version = s
                    .registry(home)
                    .get("version")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .unwrap_or(UNKNOWN)
                    .to_owned();
                HashMap::from([("claude_code".to_owned(), version)])
            }
            Self::Codex(t) => HashMap::from([("codex".to_owned(), codex_version(&t.codex_argv))]),
            Self::Gui(_) => HashMap::from([("antigravity".to_owned(), UNKNOWN.to_owned())]),
            Self::Pull(s) => HashMap::from([(
                s.runtime.name().to_owned(),
                program_version(&s.argv(), s.runtime.version_env()),
            )]),
        }
    }

    pub fn wake(&self, text: &str) -> WakeOutcome {
        match self {
            Self::Claude(s) => {
                post_to_inbox(&s.inbox, &s.inbox_token, text).map(|()| Exit::clean())
            }
            Self::Codex(t) => t.wake(text),
            Self::Gui(_) => Err(io::Error::other(
                "GUI conversations have no unattended wake route",
            )),
            Self::Pull(s) => Err(io::Error::other(format!(
                "a {} session reads by pull: it has no wake route",
                s.runtime.label()
            ))),
        }
    }

    pub fn source(&self, home: &Path, started_at: f64) -> Box<dyn Source> {
        let local = TimeZone::system();
        match self {
            Self::Claude(s) => {
                let identity = s.clone();
                let home_dir = home.to_owned();
                let record = Arc::new(move || identity.registry(&home_dir));
                Box::new(ClaudeSource::new(
                    &s.session_id,
                    record,
                    home,
                    started_at,
                    local,
                ))
            }
            Self::Codex(t) => Box::new(CodexSource::new(&t.thread_id, home, started_at, local)),
            Self::Gui(_) => Box::new(NoSource),
            Self::Pull(s) if s.runtime == Runtime::Grok => {
                Box::new(GrokSource::new(&s.runtime_home, &s.session_id, started_at))
            }
            Self::Pull(_) => Box::new(NoSource),
        }
    }
}

/// A pull session's title: the one it gave, else its runtime, folder and the start of its id.
fn pull_title(s: &PullSession) -> String {
    if let Some(given) = title_form(&s.title_text) {
        return given;
    }
    let base = Path::new(&s.cwd)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let short: String = s
        .session_id
        .rsplit('-')
        .next()
        .unwrap_or("")
        .chars()
        .take(6)
        .collect();
    format!("{} {base} {short}", s.runtime.label())
}

/// The home folder the adapter reads sessions under.
pub fn default_home() -> PathBuf {
    profile_dir()
}

/// What a Claude session's inbox needs from the environment: the session id, the inbox path
/// and its token.
const SESSION_VARS: [&str; 3] = [
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
];

/// Which of `SESSION_VARS` are missing or empty, by name.
pub fn missing_inbox_vars(env: &HashMap<String, String>) -> Vec<&'static str> {
    SESSION_VARS
        .into_iter()
        .filter(|name| env.get(*name).is_none_or(String::is_empty))
        .collect()
}

/// What started this MCP server, each known only by its own mark: Claude Code sets
/// `CLAUDECODE=1` in its children; Codex gives them no variable of its own (measured on
/// 26.1111), so a Codex host is a parent process named `codex`. Neither is inferred from the
/// other's absence. A Codex parent wins: Codex started from a Claude session inherits its mark.
///
/// The pull runtimes are known by their parent process too, since each passes its own
/// environment on to its MCP servers and a runtime started from a Claude session hands them
/// `CLAUDECODE=1` (Grok 1.0.112, measured): Grok is a parent named `grok`; Gemini CLI and
/// Cursor run under node (the process is named `MainThread`), so Gemini is a parent whose
/// command line names its `gemini` script with `GEMINI_CLI=1` set, and Cursor one whose command
/// line runs from Cursor's `cursor-agent` install, whatever name launched it; Devin is a parent
/// named `devin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Claude,
    Codex,
    Pull(Runtime),
    Unknown,
}

impl Host {
    pub fn detect(env: &HashMap<String, String>, parent_name: Option<&str>) -> Self {
        Self::detect_parent(env, parent_name, &[])
    }

    /// As `detect`, with the parent's command line (`parent_argv`), which tells a node parent
    /// apart.
    pub fn detect_parent(
        env: &HashMap<String, String>,
        parent_name: Option<&str>,
        parent_argv: &[String],
    ) -> Self {
        let stem = parent_name
            .and_then(|n| Path::new(n).file_stem())
            .map(|s| s.to_string_lossy().to_ascii_lowercase());
        let named = |name: &str| stem.as_deref() == Some(name);
        if named("codex") {
            return Self::Codex;
        }
        if named("grok") || stem.as_deref().is_some_and(|s| s.starts_with("grok-")) {
            return Self::Pull(Runtime::Grok);
        }
        let file_names: Vec<String> = parent_argv
            .iter()
            .filter_map(|a| Path::new(a).file_name())
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .collect();
        if parent_argv.iter().any(|a| {
            a.replace('\\', "/")
                .split('/')
                .any(|part| part.eq_ignore_ascii_case("cursor-agent"))
        }) {
            return Self::Pull(Runtime::Cursor);
        }
        if env.get("GEMINI_CLI").is_some_and(|v| v == "1")
            && file_names.iter().any(|n| n == "gemini" || n == "gemini.js")
        {
            return Self::Pull(Runtime::Gemini);
        }
        if named("devin") {
            return Self::Pull(Runtime::Devin);
        }
        if env.get("CLAUDECODE").is_some_and(|v| v == "1") {
            return Self::Claude;
        }
        Self::Unknown
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Pull(runtime) => runtime.name(),
            Self::Unknown => "unknown",
        }
    }
}

/// The command line of process `pid`, argument by argument; empty where it cannot be read
/// (Windows, or a process gone).
pub fn process_argv(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|raw| {
            raw.split(|&b| b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// This process's parent: its id and executable file name.
#[cfg(windows)]
pub fn parent_process() -> Option<(u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut all = Vec::new();
    // SAFETY: the snapshot handle is checked and closed; the entry is sized as the API asks.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0);
        let mut more = Process32FirstW(snapshot, &raw mut entry) != 0;
        while more {
            let name = &entry.szExeFile;
            let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let exe = String::from_utf16_lossy(&name[..len]);
            all.push((entry.th32ProcessID, entry.th32ParentProcessID, exe));
            more = Process32NextW(snapshot, &raw mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    let me = std::process::id();
    let parent = all.iter().find(|(pid, ..)| *pid == me)?.1;
    all.into_iter()
        .find(|(pid, ..)| *pid == parent)
        .map(|(pid, _, exe)| (pid, exe))
}

/// This process's parent: its id and executable file name.
#[cfg(unix)]
pub fn parent_process() -> Option<(u32, String)> {
    let parent = std::os::unix::process::parent_id();
    let name = std::fs::read_to_string(format!("/proc/{parent}/comm"))
        .ok()
        .or_else(|| {
            let ps = Command::new("ps")
                .args(["-o", "comm=", "-p", &parent.to_string()])
                .output()
                .ok()?;
            Some(String::from_utf8_lossy(&ps.stdout).into_owned())
        })?;
    let base = Path::new(name.trim())
        .file_name()?
        .to_string_lossy()
        .into_owned();
    Some((parent, base))
}

/// The Claude Code version in the session record of the process `pid`, or "unknown".
pub fn claude_version_of(home: &Path, pid: u32) -> String {
    let path = home
        .join(".claude")
        .join("sessions")
        .join(format!("{pid}.json"));
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|r| r["version"].as_str().map(str::to_owned))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| UNKNOWN.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_session_needs_its_id_its_inbox_and_its_token() {
        let full = env(&[
            ("CLAUDE_CODE_SESSION_ID", "s-1"),
            ("CLAUDE_CODE_MESSAGING_SOCKET", "/tmp/x.sock"),
            ("CLAUDE_CODE_MESSAGING_TOKEN", "t"),
        ]);
        let found = SessionIdentity::from_env(&full).expect("a session");
        assert_eq!((found.session_id.as_str(), found.pid.as_str()), ("s-1", ""));
        for missing in [
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_MESSAGING_SOCKET",
            "CLAUDE_CODE_MESSAGING_TOKEN",
        ] {
            let mut partial = full.clone();
            partial.remove(missing);
            assert!(SessionIdentity::from_env(&partial).is_none(), "{missing}");
        }
        assert!(SessionIdentity::from_env(&env(&[])).is_none());
    }

    #[test]
    fn a_child_gets_only_the_names_on_the_list_in_any_case() {
        let parent = [
            ("PATH", "p"),
            ("Path", "q"),
            ("SystemRoot", "C:\\Windows"),
            ("OPENAI_API_KEY", "secret"),
            ("ANTHROPIC_API_KEY", "secret"),
            ("CLAUDE_CODE_MESSAGING_TOKEN", "secret"),
            ("GITHUB_TOKEN", "secret"),
            ("HOME", "/home/u"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let kept = child_env(parent.into_iter());
        let names: Vec<&str> = kept.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["PATH", "Path", "SystemRoot", "HOME"]);
        assert!(kept.iter().all(|(_, v)| v != "secret"));
        for name in CHILD_ENV {
            let lower = name.to_ascii_uppercase();
            assert!(
                !["TOKEN", "KEY", "SECRET", "PASSWORD"]
                    .iter()
                    .any(|w| lower.contains(w)),
                "{name}"
            );
        }
    }

    #[test]
    fn a_claude_record_is_found_by_its_pid_or_its_session_id() {
        let home = std::env::temp_dir().join(format!("duplex-identity-{}", std::process::id()));
        let sessions = home.join(".claude").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("11.json"),
            r#"{"sessionId": "other", "name": "Not mine"}"#,
        )
        .unwrap();
        std::fs::write(sessions.join("22.json"), r#"{"sessionId": "s-1", "name": " Builder ", "cwd": "/work/app", "version": "2.1.321"}"#).unwrap();
        let by_scan = Participant::Claude(SessionIdentity {
            session_id: "s-1".into(),
            pid: String::new(),
            inbox: String::new(),
            inbox_token: String::new(),
        });
        assert_eq!(by_scan.title(&home), "Builder");
        assert_eq!(by_scan.workspace(&home), "/work/app");
        assert_eq!(by_scan.runtime(&home)["claude_code"], "2.1.321");
        let by_pid = Participant::Claude(SessionIdentity {
            session_id: "s-1".into(),
            pid: "11".into(),
            inbox: String::new(),
            inbox_token: String::new(),
        });
        // The pid's record is another session's: no name, and the folder is the process's own.
        let here = std::env::current_dir().unwrap();
        let base = here.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(by_pid.title(&home), format!("{base} s-1"));
        assert_eq!(by_pid.runtime(&home)["claude_code"], UNKNOWN);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_runtime_name_is_trimmed_and_cut_to_the_broker_s_bound_and_a_codex_task_has_none() {
        struct Gone(PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let home = Gone(std::env::temp_dir().join(format!("duplex-title-{}", std::process::id())));
        let sessions = home.0.join(".claude").join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let long = format!("  {}  tail", "n".repeat(TITLE_MAX - 1));
        std::fs::write(
            sessions.join("7.json"),
            json!({"sessionId": "s-7", "name": long}).to_string(),
        )
        .unwrap();
        let claude = Participant::Claude(SessionIdentity {
            session_id: "s-7".into(),
            pid: "7".into(),
            inbox: String::new(),
            inbox_token: String::new(),
        });
        // Cut at the bound, then trimmed again: the space the cut leaves last is not kept.
        let cut = claude.current_title(&home.0).unwrap();
        assert_eq!(cut, "n".repeat(TITLE_MAX - 1));
        assert_eq!(claude.title(&home.0), cut);
        let codex = Participant::Codex(CodexTask::new("t-1", " Task\u{1f}", "/work"));
        assert_eq!(codex.current_title(&home.0), None);
        assert_eq!(codex.title(&home.0), "Task");
        let blank = Participant::Codex(CodexTask::new("t-1", " \t ", "/work"));
        assert_eq!(blank.title(&home.0), "codex");
    }

    #[test]
    fn a_title_takes_its_one_normal_form() {
        assert_eq!(title_form("Reviewer\u{1f}").as_deref(), Some("Reviewer"));
        assert_eq!(title_form("a\tb\nc").as_deref(), Some("a b c"));
        assert_eq!(
            title_form("\u{3000} Builder\u{a0}").as_deref(),
            Some("Builder")
        );
        assert_eq!(title_form("  \u{1c}\u{1d} "), None);
        assert_eq!(title_form(""), None);
        // Code points, as the broker counts them.
        let long = "\u{1f600}".repeat(TITLE_MAX + 1);
        assert_eq!(title_form(&long).unwrap().chars().count(), TITLE_MAX);
        let once = title_form(" x\u{7f}y ").unwrap();
        assert_eq!(title_form(&once).as_deref(), Some(once.as_str()));
    }

    /// A title is in the form exactly when `title_form` leaves it as it is, and the problem
    /// named is the first the broker names (duplex_broker/tests/test_retitle.py checks the
    /// messages are the broker's).
    #[test]
    fn a_title_has_no_problem_exactly_when_the_form_leaves_it_alone() {
        let mut corpus: Vec<String> = vec![
            String::new(),
            "x".repeat(TITLE_MAX),
            "x".repeat(TITLE_MAX + 1),
            "\u{1f600}".repeat(TITLE_MAX + 1),
            "GLM ".into(),
        ];
        for c in (0..0x3100).filter_map(char::from_u32) {
            corpus.extend([
                format!("a{c}b"),
                format!("{c}b"),
                format!("a{c}"),
                c.to_string(),
            ]);
        }
        for title in &corpus {
            assert_eq!(
                title_problem(title).is_none(),
                title_form(title).as_deref() == Some(title.as_str()),
                "{title:?}"
            );
        }
        assert_eq!(title_problem(""), Some("a session title cannot be empty"));
        assert_eq!(
            title_problem(&"\u{1f600}".repeat(TITLE_MAX + 1)),
            Some("a session title is at most 200 characters")
        );
        assert_eq!(
            title_problem(" a\tb"),
            Some("a session title cannot hold a control character")
        );
        assert_eq!(
            title_problem("a\u{3000}"),
            Some("a session title cannot begin or end with whitespace")
        );
    }

    /// The broker judges an edge by Python's `str.isspace`; outside Cc it is this set, and so is
    /// `char::is_whitespace` (duplex_broker/tests/test_retitle.py checks the Python side).
    #[test]
    fn whitespace_outside_the_control_characters_is_the_set_the_broker_uses() {
        let mut set: Vec<u32> = vec![0x20, 0xA0, 0x1680, 0x2028, 0x2029, 0x202F, 0x205F, 0x3000];
        set.extend(0x2000..0x200B);
        let found: Vec<u32> = (0..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .filter(|c| c.is_whitespace() && !c.is_control())
            .map(u32::from)
            .collect();
        set.sort_unstable();
        assert_eq!(found, set);
    }

    #[test]
    fn a_wake_through_a_missing_pipe_fails_as_an_io_error() {
        let inbox = if cfg!(windows) {
            r"\\.\pipe\duplex-test-no-such-pipe"
        } else {
            "/nonexistent/duplex.sock"
        };
        assert!(post_to_inbox(inbox, "t", "line").is_err());
    }

    /// The inbox as Claude Code serves it: the replay fixture's auth line, then its message.
    fn check_inbox_lines(raw: &str) {
        let parse = |text: &str| -> Vec<Value> {
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/replay/claude-2.1.321/claude-inbox/inbox.jsonl");
        assert_eq!(
            parse(raw),
            parse(&std::fs::read_to_string(fixture).unwrap()),
            "{raw:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_wake_through_a_named_pipe_writes_the_auth_line_then_the_message() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{PIPE_ACCESS_INBOUND, ReadFile};
        use windows_sys::Win32::System::Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT,
        };
        let name = format!(r"\\.\pipe\duplex-test-inbox-{}", std::process::id());
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: a pipe server owned by this test; the handle is closed before it returns.
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE);
        let address = handle as usize;
        let server = std::thread::spawn(move || {
            let handle = address as windows_sys::Win32::Foundation::HANDLE;
            let mut raw = Vec::new();
            // SAFETY: the handle is the pipe above; the buffer outlives each call.
            unsafe {
                ConnectNamedPipe(handle, std::ptr::null_mut());
                loop {
                    let mut buffer = [0u8; 1024];
                    let mut got = 0u32;
                    if ReadFile(
                        handle,
                        buffer.as_mut_ptr().cast(),
                        1024,
                        &mut got,
                        std::ptr::null_mut(),
                    ) == 0
                        || got == 0
                    {
                        break;
                    }
                    raw.extend_from_slice(&buffer[..got as usize]);
                }
            }
            String::from_utf8(raw).unwrap()
        });
        assert_eq!(
            crate::runtime::probe::inbox(&name, "inbox-token"),
            crate::runtime::Verdict::Pass,
            "the probe finds the pipe without connecting"
        );
        post_to_inbox(&name, "inbox-token", "You've got mail \u{b7} é").unwrap();
        let raw = server.join().unwrap();
        // SAFETY: the server thread is done with the handle.
        unsafe { CloseHandle(handle) };
        check_inbox_lines(&raw);
    }

    #[cfg(unix)]
    #[test]
    fn a_wake_through_a_unix_socket_writes_the_auth_line_then_the_message() {
        use std::io::Read as _;
        let dir = std::env::temp_dir().join(format!("duplex-inbox-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("inbox.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = String::new();
            stream.read_to_string(&mut raw).unwrap();
            raw
        });
        post_to_inbox(
            path.to_str().unwrap(),
            "inbox-token",
            "You've got mail \u{b7} é",
        )
        .unwrap();
        check_inbox_lines(&server.join().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_modes_a_participant_takes_and_whether_its_wake_confirms() {
        let claude = Participant::Claude(SessionIdentity {
            session_id: "s".into(),
            pid: String::new(),
            inbox: String::new(),
            inbox_token: String::new(),
        });
        let codex = Participant::Codex(CodexTask {
            thread_id: "t".into(),
            title_text: "T".into(),
            cwd: "/w".into(),
            codex_argv: vec!["codex".into()],
        });
        assert_eq!(claude.send_modes(), ["auto", "queue", "steer"]);
        assert_eq!(codex.send_modes(), ["auto", "queue"]);
        assert_eq!(
            (claude.wake_confirms(), codex.wake_confirms()),
            (None, Some("queued"))
        );
        assert!(!claude.one_notice() && codex.one_notice());
        assert_eq!(
            (claude.endpoint_ref(), codex.endpoint_ref()),
            ("claude-inbox", "codex-queue")
        );
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn each_pull_runtime_is_known_by_its_parent_ahead_of_a_claude_mark_it_inherited() {
        let claude = env(&[("CLAUDECODE", "1")]);
        assert_eq!(
            Host::detect_parent(&claude, Some("grok"), &argv(&["grok", "-p", "x"])),
            Host::Pull(Runtime::Grok)
        );
        assert_eq!(
            Host::detect_parent(&claude, Some("devin"), &argv(&["devin"])),
            Host::Pull(Runtime::Devin)
        );
        // Cursor's launcher runs its own node under the name it was called by; its install
        // folder is what names it, so Grok's `agent` link is never taken for Cursor.
        let cursor = argv(&[
            "/home/u/.local/bin/agent",
            "--use-system-ca",
            "/home/u/.local/share/cursor-agent/versions/2026.12.15-99da7c2/index.js",
        ]);
        assert_eq!(
            Host::detect_parent(&claude, Some("MainThread"), &cursor),
            Host::Pull(Runtime::Cursor)
        );
        assert_eq!(
            Host::detect_parent(&claude, Some("agent"), &argv(&["/home/u/.local/bin/agent"])),
            Host::Claude
        );
        // Gemini runs as node with its script on the command line and GEMINI_CLI=1 set.
        let gemini = argv(&[
            "/usr/bin/node",
            "--max-old-space-size=4096",
            "/home/u/.local/bin/gemini",
        ]);
        let marked = env(&[("CLAUDECODE", "1"), ("GEMINI_CLI", "1")]);
        assert_eq!(
            Host::detect_parent(&marked, Some("MainThread"), &gemini),
            Host::Pull(Runtime::Gemini)
        );
        assert_eq!(
            Host::detect_parent(&claude, Some("MainThread"), &gemini),
            Host::Claude,
            "a gemini script without Gemini's own mark is not taken for it"
        );
        assert_eq!(
            Host::detect_parent(&env(&[]), Some("pi"), &argv(&["pi"])),
            Host::Unknown
        );
        assert_eq!(Host::Pull(Runtime::Gemini).name(), "gemini");
    }

    #[test]
    fn a_pull_session_reads_on_demand_and_has_no_wake() {
        let session = Participant::Pull(PullSession {
            runtime: Runtime::Cursor,
            session_id: "cursor-proc-41-9001".to_owned(),
            title_text: String::new(),
            cwd: "/work/app".to_owned(),
            from_env: false,
            runtime_home: PathBuf::from("/nonexistent"),
        });
        assert_eq!(session.provider(), "cursor");
        assert_eq!(session.endpoint_ref(), "cursor-mcp-pull");
        assert_eq!(session.send_modes(), ["auto"]);
        assert!(session.on_demand());
        assert!(!session.one_notice());
        assert_eq!(session.title(Path::new("/nonexistent")), "Cursor app 9001");
        assert!(session.wake("line").is_err());
        let titled = Participant::Pull(PullSession {
            title_text: "Review bot".to_owned(),
            ..match session {
                Participant::Pull(s) => s,
                _ => unreachable!(),
            }
        });
        assert_eq!(titled.title(Path::new("/nonexistent")), "Review bot");
    }
}
