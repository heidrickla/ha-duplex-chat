//! The documented Antigravity CLI stream. No private conversation or authentication files are read.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

pub const CREDITS_OFF: &str =
    r#"{"useG1Credits":false,"toolPermission":"request-review","enableTerminalSandbox":true}"#;
const MAX_EVENT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub title: String,
    pub cwd: PathBuf,
    pub model: String,
    pub binary: PathBuf,
    /// A deliberately separate native profile for owned canaries; never another agent's profile.
    #[serde(default)]
    pub native_home: Option<PathBuf>,
    #[serde(default)]
    pub quota_url: Option<String>,
    /// Owner-approved trust of this account's own agent_memory MCP server only.
    #[serde(default)]
    pub trust_memory: bool,
}

impl Spec {
    pub fn validate(&self) -> Result<(), String> {
        if crate::identity::title_problem(&self.title).is_some() {
            return Err("Antigravity title is invalid".into());
        }
        if !self.cwd.is_absolute() || !self.cwd.is_dir() {
            return Err("Antigravity cwd must be an existing absolute workspace".into());
        }
        if !self.binary.is_absolute() || !self.binary.is_file() {
            return Err("Antigravity binary must be an existing absolute native CLI path".into());
        }
        if !(self.model.starts_with("gemini-") || self.model.starts_with("gpt-oss-"))
            || self.model.chars().any(char::is_whitespace)
        {
            return Err("Antigravity uses only an explicit Gemini or GPT-OSS model".into());
        }
        if self.native_home.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err("Antigravity native_home must be absolute".into());
        }
        Ok(())
    }

    pub fn command(&self) -> Command {
        let mut settings: Value = serde_json::from_str(CREDITS_OFF).expect("fixed native settings");
        if self.trust_memory {
            settings["permissions"] = json!({"allow":["mcp(agent_memory/*)"]});
        }
        let settings = settings.to_string();
        let mut command = Command::new(&self.binary);
        command.env_clear();
        command.envs(crate::identity::child_env(std::env::vars()));
        // Native OS keyring access; these are connection/location metadata, never API keys.
        for name in [
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "USER",
            "LOGNAME",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        if let Some(home) = &self.native_home {
            command.env("HOME", home);
        }
        command.current_dir(&self.cwd).args([
            "--settings",
            &settings,
            "--model",
            &self.model,
            "--sandbox",
        ]);
        command.stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command
    }
}

/// Check the native stream entry points without starting a model turn.
pub fn version(spec: &Spec) -> Result<String, String> {
    let mut command = spec.command();
    command.arg("--version").stdin(Stdio::null());
    let (status, output, _) = crate::identity::run_for(command, Duration::from_secs(20))
        .map_err(|e| format!("native version probe failed: {}", e.kind()))?;
    let version = String::from_utf8(output).map_err(|_| "native version is not UTF-8")?;
    let parts: Vec<_> = version.trim().split('.').collect();
    if !status.success()
        || parts.len() != 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
        || parts[0] != "1"
    {
        return Err("Antigravity CLI must report a stable 1.x version".into());
    }

    let mut command = spec.command();
    command.arg("--help").stdin(Stdio::null());
    let (status, help_out, help_err) =
        crate::identity::run_for(command, Duration::from_secs(20))
            .map_err(|e| format!("native capability probe failed: {}", e.kind()))?;
    if !status.success() {
        return Err("Antigravity CLI help probe failed".into());
    }
    let help = String::from_utf8([help_out, help_err].concat())
        .map_err(|_| "native CLI help is not UTF-8")?;
    for (flag, required_value) in [
        ("--settings", None),
        ("--model", None),
        ("--sandbox", None),
        ("--input-format", Some("stream-json")),
        ("--output-format", Some("stream-json")),
        ("--conversation", None),
        ("--print", None),
        ("--print-timeout", None),
    ] {
        if !help.lines().any(|line| {
            let line = line.trim_start();
            line.split_ascii_whitespace().next() == Some(flag)
                && required_value.is_none_or(|value| line.contains(value))
        }) {
            return Err(format!(
                "Antigravity CLI does not advertise required {flag} capability"
            ));
        }
    }
    Ok(version.trim().to_owned())
}

pub fn native_id(id: &str) -> bool {
    let parts: Vec<_> = id.split('-').collect();
    parts.len() == 5
        && parts
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(s, n)| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseKind {
    Missing,
    Null,
    NonString,
    String,
}

#[derive(Debug)]
pub enum Event {
    Init {
        id: String,
        model: String,
        permissions: String,
    },
    Result {
        id: String,
        status_is_success: bool,
        response: String,
        response_kind: ResponseKind,
        turns: u64,
    },
    Input {
        id: String,
    },
    Progress,
}

impl Event {
    pub fn parse(value: Value) -> Result<Self, String> {
        let text = |v: &Value, key: &str| {
            v[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("native {key} is missing"))
        };
        match value["event"].as_str() {
            Some("init") => {
                let id = text(&value, "conversation_id")?;
                if !native_id(&id) {
                    return Err("native conversation ID is invalid".into());
                }
                Ok(Self::Init {
                    id,
                    model: text(&value["init"], "model")?,
                    permissions: text(&value["init"], "permission_mode")?,
                })
            }
            Some("result") => {
                let result = &value["result"];
                let (response_kind, response) = match result.get("response") {
                    None => (ResponseKind::Missing, String::new()),
                    Some(Value::Null) => (ResponseKind::Null, String::new()),
                    Some(Value::String(response)) => (ResponseKind::String, response.clone()),
                    Some(_) => (ResponseKind::NonString, String::new()),
                };
                Ok(Self::Result {
                    id: text(result, "conversation_id")?,
                    status_is_success: text(result, "status")? == "SUCCESS",
                    response,
                    response_kind,
                    turns: result["num_turns"]
                        .as_u64()
                        .ok_or("native num_turns is missing")?,
                })
            }
            Some("step_update")
                if value["step_update"]["step_type"] == "user_input"
                    && value["step_update"]["state"] == "DONE" =>
            {
                Ok(Self::Input {
                    id: text(&value["step_update"], "conversation_id")?,
                })
            }
            Some("step_update") => Ok(Self::Progress),
            _ => Err("unsupported native stream event".into()),
        }
    }
}

pub struct Native {
    child: Child,
    input: Option<ChildStdin>,
    events: Receiver<Result<Event, String>>,
    reader: Option<JoinHandle<()>>,
    pub id: String,
}

impl Native {
    /// An init is emitted before any model prompt, so registration never invents a native ID.
    pub fn start(spec: &Spec, resume: Option<&str>) -> Result<Self, String> {
        spec.validate()?;
        if resume.is_some_and(|id| !native_id(id)) {
            return Err("saved native ID is invalid; preserved for reconciliation".into());
        }
        let mut command = spec.command();
        command.args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
        if let Some(id) = resume {
            command.args(["--conversation", id]);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("native launch failed: {}", e.kind()))?;
        let input = child.stdin.take();
        let output = child.stdout.take().ok_or("native stdout unavailable")?;
        let (send, events) = sync_channel(64);
        let reader = std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let mut line = String::new();
                let read = output.by_ref().take(MAX_EVENT + 1).read_line(&mut line);
                let event = match read {
                    Ok(0) => break,
                    Ok(_) if line.len() as u64 > MAX_EVENT => {
                        Err("native stream event exceeds limit".into())
                    }
                    Ok(_) => serde_json::from_str(&line)
                        .map_err(|_| "native stream is not JSON".to_owned())
                        .and_then(Event::parse),
                    Err(e) => Err(format!("native stream failed: {}", e.kind())),
                };
                let failed = event.is_err();
                if send.send(event).is_err() || failed {
                    break;
                }
            }
        });
        let mut native = Self {
            child,
            input,
            events,
            reader: Some(reader),
            id: String::new(),
        };
        match native.next(Duration::from_secs(20))? {
            Some(Event::Init {
                id,
                model,
                permissions,
            }) if model == spec.model
                && permissions == "request-review"
                && resume.is_none_or(|expected| expected == id) =>
            {
                native.id = id
            }
            _ => {
                return Err(
                    "native init did not confirm the configured model, permissions and session"
                        .into(),
                );
            }
        }
        Ok(native)
    }

    pub fn send(&mut self, text: &str) -> Result<(), String> {
        let input = self.input.as_mut().ok_or("native input is closed")?;
        let message = json!({"event":"user","message":{"content":text}});
        writeln!(input, "{message}")
            .and_then(|()| input.flush())
            .map_err(|e| format!("native send failed: {}", e.kind()))
    }

    pub fn next(&self, timeout: Duration) -> Result<Option<Event>, String> {
        match self.events.recv_timeout(timeout) {
            Ok(event) => event.map(Some),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => {
                Err("native stream closed; no turn is replayed automatically".into())
            }
        }
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        self.input.take();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while self.child.try_wait().ok().flatten().is_none() && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The native process owns a new process group. Drain its descendants even if the
        // CLI parent has already exited, so inherited stdout cannot retain the reader.
        #[cfg(unix)]
        {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{}", self.child.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        // Dropping the receiver releases a reader blocked on the bounded channel.
        let (_, empty) = sync_channel(0);
        self.events = empty;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
