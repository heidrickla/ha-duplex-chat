//! `duplex connect <broker> <code>` and `duplex disconnect`: what the command on the panel's
//! Computers page runs on the computer it is pasted on. It keeps this program under
//! `~/.duplex-chat/computer`, trades the one-time code for this computer's own access, writes that
//! to `adapter.json`, and registers `duplex mcp` in the settings of each agent program here. It
//! shows the changes and asks first; `CONNECT_YES=1` answers yes. `record.json` beside the program
//! holds what it changed, which a second run reads to repair or update and a disconnect to undo.

use crate::config::{AdapterConfig, default_config_path, profile_dir};
use crate::identity::grok_home;
use crate::settings::{self, JsonFile, Lock, TomlFile};
use crate::setup::{CURSOR_NOTE, McpFiles, mcp_entry};
use duplex_proto::{BrokerClient, BrokerError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const MADE: &str = "mcpServers";
/// What tells a program how to reach a server: these go when the entry becomes `duplex mcp`.
const REACH: [&str; 11] = [
    "type",
    "transport",
    "url",
    "httpUrl",
    "serverUrl",
    "headers",
    "headersHelper",
    "http_headers",
    "http_headers_helper",
    "env_http_headers",
    "bearer_token_env_var",
];

/// What this command changed on this computer. It holds the computer's access: never print it.
#[derive(Default, Serialize, Deserialize)]
struct Record {
    url: String,
    #[serde(default)]
    token: String,
    /// Earlier accesses still to end, each with the broker that gave it.
    #[serde(default)]
    former: Vec<(String, String)>,
    /// The settings files changed, by path.
    #[serde(default)]
    files: BTreeMap<PathBuf, Changed>,
    #[serde(default)]
    adapter: Option<Adapter>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Changed {
    program: String,
    made_file: bool,
    made_parent: bool,
    /// The entry's earlier text.
    entry: Option<String>,
    /// What was put between a new TOML table and the text above it.
    #[serde(default)]
    gap: String,
    /// The whole earlier text of a file that held no settings.
    #[serde(default)]
    blank: Option<String>,
}

/// The adapter file's earlier values, each as it was written.
#[derive(Serialize, Deserialize)]
struct Adapter {
    path: PathBuf,
    made_file: bool,
    broker_url: Option<String>,
    enrollment_token: Option<String>,
}

/// One agent program and the settings file that holds its MCP servers.
struct Program {
    id: &'static str,
    path: PathBuf,
}

impl Program {
    fn name(&self) -> &'static str {
        match self.id {
            "claude" => "Claude Code",
            "codex" => "Codex",
            "grok" => "Grok",
            "gemini" => "Gemini CLI",
            "cursor" => "Cursor",
            _ => "Devin",
        }
    }

    fn json(&self) -> Option<JsonFile<'_>> {
        (!matches!(self.id, "codex" | "grok")).then_some(JsonFile {
            path: &self.path,
            comments: self.id == "gemini",
        })
    }

    fn toml(&self) -> TomlFile<'_> {
        TomlFile { path: &self.path }
    }

    const JSON: [&'static str; 2] = [MADE, "duplex"];
    const TOML: [&'static str; 2] = ["mcp_servers", "duplex"];

    fn lock(&self) -> Result<Option<Lock>, String> {
        (self.id == "claude")
            .then(|| Lock::hold(&self.path))
            .transpose()
    }

    fn has_entry(&self, text: Option<&str>) -> Result<bool, String> {
        match self.json() {
            Some(file) => Ok(file.raw(text, &Self::JSON)?.is_some()),
            None => Ok(self.toml().raw(text, &Self::TOML)?.is_some()),
        }
    }

    /// Whether the entry starts `exe`.
    fn is_ours(&self, text: Option<&str>, exe: &Path) -> Result<bool, String> {
        let exe = exe.display().to_string();
        Ok(match self.json() {
            Some(file) => file
                .value(text, &Self::JSON)?
                .is_some_and(|entry| entry["command"] == exe.as_str()),
            None => self
                .toml()
                .words(text.unwrap_or_default(), &Self::TOML, "command")
                .is_some_and(|words| words == [exe]),
        })
    }

    /// The text with `exe mcp` as the duplex server, and what an undo needs to know. Settings of
    /// the entry that are not about reaching the server, such as a timeout, stay. An entry that
    /// starts `exe` already is this command's own, whatever became of its record.
    fn set(&self, text: Option<&str>, exe: &Path) -> Result<(String, Changed), String> {
        let ours = self.is_ours(text, exe)?;
        let mut changed = Changed {
            program: self.id.to_owned(),
            made_file: text.is_none(),
            made_parent: false,
            entry: None,
            gap: settings::gap(text.unwrap_or_default()).to_owned(),
            blank: text.filter(|t| self.is_blank(t)).map(str::to_owned),
        };
        let Some(file) = self.json() else {
            let command = exe.display().to_string();
            let after = self
                .toml()
                .set(text, &Self::TOML, &command, &["mcp"], &REACH)?;
            if !ours {
                changed.entry = self.toml().raw(text, &Self::TOML)?;
            }
            return Ok((after, changed));
        };
        if !ours {
            changed.made_parent = file.raw(text, &[MADE])?.is_none();
            changed.entry = file.raw(text, &Self::JSON)?;
        }
        let mut entry = serde_json::Map::new();
        if self.id == "claude" {
            entry.insert("type".to_owned(), json!("stdio"));
        }
        if let Value::Object(own) = mcp_entry(self.id, exe) {
            entry.extend(own);
        }
        if let Some(Value::Object(old)) = file.value(text, &Self::JSON)? {
            for (name, value) in old {
                if !REACH.contains(&name.as_str()) {
                    entry.entry(name).or_insert(value);
                }
            }
        }
        let after = file.set(text, &Self::JSON, &Value::Object(entry))?;
        Ok((after, changed))
    }

    fn undo(&self, text: &str, was: &Changed) -> Result<String, String> {
        let after = match (self.json(), &was.entry) {
            (Some(file), Some(raw)) => file.restore(text, &Self::JSON, raw),
            (Some(file), None) => file.remove(text, &Self::JSON, was.made_parent),
            (None, raw) => self
                .toml()
                .undo(text, &Self::TOML, raw.as_deref(), &was.gap),
        }?;
        Ok(match &was.blank {
            Some(blank) if self.is_blank(&after) => blank.clone(),
            _ => after,
        })
    }

    /// Whether the file holds no settings.
    fn is_blank(&self, text: &str) -> bool {
        text.trim_start_matches('\u{feff}').trim().is_empty()
            || self.json().is_some_and(|file| file.is_empty(text))
    }
}

/// The computer this runs on: its folders and its environment, which a test replaces.
pub struct Computer {
    pub env: HashMap<String, String>,
    pub home: PathBuf,
    /// `adapter.json`.
    pub adapter: PathBuf,
    /// The running program, which is what gets installed.
    pub exe: PathBuf,
}

impl Computer {
    pub fn this() -> Self {
        Self {
            env: std::env::vars().collect(),
            home: profile_dir(),
            adapter: default_config_path(),
            exe: std::env::current_exe().unwrap_or_else(|_| "duplex".into()),
        }
    }

    fn folder(&self) -> PathBuf {
        self.home.join(".duplex-chat").join("computer")
    }

    fn record(&self) -> PathBuf {
        self.folder().join("record.json")
    }

    /// Where the program is kept, and what the agents start.
    pub fn program(&self) -> PathBuf {
        self.folder().join(if cfg!(windows) {
            "duplex.exe"
        } else {
            "duplex"
        })
    }

    fn set(&self, key: &str) -> Option<PathBuf> {
        self.env
            .get(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    fn on_path(&self, name: &str) -> bool {
        let path = self
            .env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"));
        let names: Vec<String> = if cfg!(windows) {
            ["exe", "cmd"]
                .iter()
                .map(|e| format!("{name}.{e}"))
                .collect()
        } else {
            vec![name.to_owned()]
        };
        path.is_some_and(|(_, path)| {
            std::env::split_paths(path).any(|dir| names.iter().any(|n| dir.join(n).is_file()))
        })
    }

    /// The agent programs installed here. Claude Code and Codex also come as desktop apps, which
    /// leave their settings folder and no command.
    fn programs(&self) -> Vec<Program> {
        let files = McpFiles::from_env(&self.env, &self.home);
        let claude = self.set("CLAUDE_CONFIG_DIR");
        let codex = self
            .set("CODEX_HOME")
            .unwrap_or_else(|| self.home.join(".codex"));
        let program = |id, path| Program { id, path };
        [
            (
                self.on_path("claude")
                    || claude
                        .clone()
                        .unwrap_or_else(|| self.home.join(".claude"))
                        .is_dir(),
                program(
                    "claude",
                    claude
                        .unwrap_or_else(|| self.home.clone())
                        .join(".claude.json"),
                ),
            ),
            (
                self.on_path("codex") || codex.is_dir(),
                program("codex", codex.join("config.toml")),
            ),
            (
                self.on_path("grok"),
                program("grok", grok_home(&self.env, &self.home).join("config.toml")),
            ),
            (self.on_path("gemini"), program("gemini", files.gemini)),
            (
                self.on_path("cursor-agent"),
                program("cursor", files.cursor),
            ),
            (self.on_path("devin"), program("devin", files.devin)),
        ]
        .into_iter()
        .filter_map(|(here, program)| here.then_some(program))
        .collect()
    }

    fn load_record(&self) -> Result<Record, String> {
        let path = self.record();
        match settings::read(&path)? {
            Some(text) => serde_json::from_str(&text).map_err(|_| {
                format!(
                    "{} is damaged; delete it and run this again",
                    path.display()
                )
            }),
            None => Ok(Record::default()),
        }
    }

    fn save_record(&self, record: &Record) -> Result<(), String> {
        let text = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
        settings::write(&self.record(), &(text + "\n"), true)
    }

    fn same_program(&self) -> bool {
        fs::read(self.program()).is_ok_and(|kept| fs::read(&self.exe).is_ok_and(|own| own == kept))
    }

    /// Puts this program where the agents start it. Windows cannot replace a program that runs,
    /// but it can rename one, so sessions that are open keep the old one until they end.
    fn install(&self) -> Result<(), String> {
        if self.same_program() {
            return Ok(());
        }
        let (kept, fresh) = (self.program(), self.folder().join("duplex.new"));
        let put = || -> io::Result<()> {
            settings::create_dir(&self.folder())?;
            fs::copy(&self.exe, &fresh)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&fresh, fs::Permissions::from_mode(0o755))?;
            }
            self.set_aside()?;
            fs::rename(&fresh, &kept)
        };
        put().map_err(|e| {
            let _ = fs::remove_file(&fresh);
            format!("{} cannot be written ({e})", kept.display())
        })
    }

    /// Windows: moves the kept program out of the way and deletes those no session runs any more.
    fn set_aside(&self) -> io::Result<()> {
        if cfg!(windows) {
            for old in fs::read_dir(self.folder())?.flatten() {
                if old.file_name().to_string_lossy().starts_with("duplex.old-") {
                    let _ = fs::remove_file(old.path());
                }
            }
            if self.program().exists() {
                let now = jiff::Timestamp::now().as_millisecond();
                fs::rename(
                    self.program(),
                    self.folder().join(format!("duplex.old-{now}.exe")),
                )?;
            }
        }
        Ok(())
    }

    /// Takes the program, the record and the folder away; false when a session still runs it.
    fn uninstall(&self) -> bool {
        let _ = fs::remove_file(self.record());
        if cfg!(windows) {
            let _ = self.set_aside();
            let _ = self.set_aside(); // deletes the one the first call renamed
        }
        let _ = fs::remove_file(self.program());
        let _ = fs::remove_dir(self.folder());
        let _ = fs::remove_dir(self.home.join(".duplex-chat")); // when nothing else is in it
        !self.folder().exists()
    }

    fn name(&self) -> String {
        self.env
            .get("COMPUTERNAME")
            .cloned()
            .or_else(|| fs::read_to_string("/proc/sys/kernel/hostname").ok())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "computer".to_owned())
    }

    fn say_yes(&self, out: &mut dyn Write) -> bool {
        if self.env.get("CONNECT_YES").is_some_and(|v| v == "1") {
            return true;
        }
        let _ = write!(out, "Go ahead? [Y/n] ");
        let _ = out.flush();
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
            let _ = writeln!(
                out,
                "\nThere is no terminal to answer on. Set CONNECT_YES=1 to answer yes."
            );
            return false;
        }
        matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes")
    }
}

fn client(url: &str) -> BrokerClient {
    BrokerClient::new(url, Duration::from_secs(20))
}

/// Whether the broker at `url` takes this access.
fn works(url: &str, token: &str) -> Result<bool, String> {
    if token.is_empty() {
        return Ok(false);
    }
    match client(url).get("/connect/computer", token) {
        Ok(_) => Ok(true),
        Err(BrokerError::Status { .. }) => Ok(false),
        Err(e) => Err(format!("Duplex does not answer at {url}: {e}")),
    }
}

fn claim(url: &str, code: &str, name: &str) -> Result<String, String> {
    let answer = client(url)
        .post(
            "/connect/claim",
            Some(&json!({"code": code, "name": name})),
            "",
        )
        .map_err(|e| match e.detail() {
            "" => e.to_string(),
            detail => detail.to_owned(),
        })?;
    match answer["token"].as_str() {
        Some(token) if !token.is_empty() => Ok(token.to_owned()),
        _ => Err("Duplex answered without an access for this computer".to_owned()),
    }
}

/// Ends an access. One already ended on the panel is refused as unknown, which is as good.
fn release(url: &str, token: &str) -> bool {
    match client(url).post("/connect/release", None, token) {
        Ok(_) => true,
        Err(e) => matches!(e.status(), Some(401 | 403)),
    }
}

/// `adapter.json` with this broker and access in it, and whatever else is there as it was.
fn adapter_set(path: &Path, text: Option<&str>, url: &str, token: &str) -> Result<String, String> {
    let file = JsonFile {
        path,
        comments: false,
    };
    let with = file.set(text, &["broker_url"], &json!(url))?;
    file.set(Some(&with), &["enrollment_token"], &json!(token))
}

/// What the adapter file holds before it is changed. An access that connecting gave this computer
/// before, whose record is gone, is not put back: it comes second, to be ended.
fn adapter_was(
    path: &Path,
    text: Option<&str>,
) -> Result<(Adapter, Option<(String, String)>), String> {
    let file = JsonFile {
        path,
        comments: false,
    };
    let mut was = Adapter {
        path: path.to_path_buf(),
        made_file: text.is_none(),
        broker_url: file.raw(text, &["broker_url"])?,
        enrollment_token: file.raw(text, &["enrollment_token"])?,
    };
    let word = |key| -> Option<String> {
        let value = file.value(text, &[key]).ok()??;
        value.as_str().map(str::to_owned)
    };
    let access = word("broker_url")
        .zip(word("enrollment_token"))
        .filter(|(_, token)| token.starts_with("dcc_"));
    if access.is_some() {
        (was.broker_url, was.enrollment_token) = (None, None);
        was.made_file = true; // so it goes once nothing else is in it
    }
    Ok((was, access))
}

fn adapter_undo(was: &Adapter, text: &str) -> Result<String, String> {
    let file = JsonFile {
        path: &was.path,
        comments: false,
    };
    let mut text = text.to_owned();
    for (key, raw) in [
        ("broker_url", &was.broker_url),
        ("enrollment_token", &was.enrollment_token),
    ] {
        text = match raw {
            Some(raw) => file.restore(&text, &[key], raw)?,
            None => file.remove(&text, &[key], false)?,
        };
    }
    Ok(text)
}

fn holds(path: &Path, token: &str) -> bool {
    !token.is_empty()
        && AdapterConfig::load(path)
            .is_ok_and(|config| config.is_some_and(|c| c.enrollment_token == token))
}

fn line(out: &mut dyn Write, what: &str, does: &str) {
    let _ = writeln!(out, "  {:13}{does}", format!("{what}:"));
}

type Undo<'a> = Box<dyn Fn(&str) -> Result<String, String> + 'a>;

/// One file written, for undoing it when a later step fails.
struct Step<'a> {
    path: PathBuf,
    before: Option<String>,
    after: String,
    private: bool,
    /// Takes the change alone out of a text that something else has changed since.
    undo: Undo<'a>,
    program: Option<&'a Program>,
}

impl Step<'_> {
    fn undo(&self) -> Result<(), String> {
        let _lock = self.program.map(Program::lock).transpose()?;
        match (settings::read(&self.path)?, &self.before) {
            (None, _) => Ok(()),
            (Some(now), None) if now == self.after => settings::remove(&self.path),
            (Some(now), Some(before)) if now == self.after => {
                settings::write(&self.path, before, self.private)
            }
            (Some(now), _) => settings::write(&self.path, &(self.undo)(&now)?, self.private),
        }
    }
}

/// Ends the earlier accesses; one whose broker does not answer is kept for the next run.
fn settle(computer: &Computer, record: &mut Record) {
    if !record.former.is_empty() {
        record.former.retain(|(url, token)| !release(url, token));
        let _ = computer.save_record(record);
    }
}

/// Connects this computer; false when the person said no.
pub fn connect(
    computer: &Computer,
    url: &str,
    code: &str,
    out: &mut dyn Write,
) -> Result<bool, String> {
    let url = url.trim_end_matches('/');
    if !url.starts_with("http://") {
        return Err("The broker's address starts with http://".to_owned());
    }
    let exe = computer.program();
    let earlier = settings::read(&computer.record())?;
    let mut record = computer.load_record()?;
    let mut found = computer.programs();
    // The settings of another profile (CLAUDE_CONFIG_DIR, CODEX_HOME) connected before.
    for (path, was) in &record.files {
        if let Some(program) = recorded(path, was)
            && !found.iter().any(|p| p.path == *path)
            && program.has_entry(settings::read(path)?.as_deref())?
        {
            found.push(program);
        }
    }
    if found.is_empty() {
        return Err("No agent program was found for this user: Claude Code, Codex, Grok, Gemini CLI, Cursor or Devin. Install one, open it once, then run the command again".to_owned());
    }
    // An access is for the broker that gave it and is sent to no other.
    let current = if record.url == url {
        record.token.clone()
    } else {
        String::new()
    };
    let kept = works(url, &current)?;
    // Refuses a file it cannot edit before it asks.
    let mut todo = Vec::new();
    for program in &found {
        let text = settings::read(&program.path)?;
        if text
            .as_deref()
            .is_some_and(|text| names_adapter(program, text))
        {
            return Err(format!(
                "The duplex entry in {} names an adapter file of its own. Take DUPLEX_ADAPTER_CONFIG out of it, then run the command again",
                program.path.display()
            ));
        }
        if program.set(text.as_deref(), &exe)?.0 != text.clone().unwrap_or_default() {
            todo.push((program, text));
        }
    }
    let adapter = settings::read(&computer.adapter)?;
    let changes_adapter = adapter_set(&computer.adapter, adapter.as_deref(), url, &current)?
        != adapter.clone().unwrap_or_default();
    if kept && todo.is_empty() && !changes_adapter && computer.same_program() {
        let _ = writeln!(
            out,
            "This computer is already connected, so nothing was changed."
        );
        report(computer, &found, out)?;
        settle(computer, &mut record);
        return Ok(true);
    }
    let _ = writeln!(
        out,
        "This connects your agents on this computer to Duplex at {url}.\n\nIt will:"
    );
    for (program, text) in &todo {
        let verb = if program.has_entry(text.as_deref())? {
            "update the server entry in"
        } else {
            "add the server to"
        };
        let copy = if text.is_some() {
            ", keeping a copy beside it"
        } else {
            ""
        };
        line(
            out,
            program.name(),
            &format!("{verb} {}{copy}", program.path.display()),
        );
    }
    if !computer.same_program() {
        line(
            out,
            "Program",
            &format!("put the duplex program in {}", computer.folder().display()),
        );
    }
    if changes_adapter {
        line(
            out,
            "Access",
            &format!(
                "keep this computer's own access in {}, readable only by you",
                computer.adapter.display()
            ),
        );
    }
    line(
        out,
        "Record",
        &format!("keep what was changed in {}", computer.record().display()),
    );
    let _ = writeln!(out, "\nNothing else in those files changes.");
    if !computer.say_yes(out) {
        let _ = writeln!(out, "Nothing was changed.");
        return Ok(false);
    }

    if record.url.is_empty() {
        url.clone_into(&mut record.url);
    }
    let (mut steps, mut claimed) = (Vec::new(), String::new());
    let mut change = || -> Result<(), String> {
        // First: a record that cannot be kept must not use the code up.
        computer.save_record(&record)?;
        computer.install()?;
        if !kept {
            claimed = claim(url, code, &computer.name())?;
            let earlier = (
                std::mem::take(&mut record.url),
                std::mem::take(&mut record.token),
            );
            if !earlier.1.is_empty() {
                record.former.push(earlier);
            }
            url.clone_into(&mut record.url);
            record.token.clone_from(&claimed);
        }
        let adapter = settings::read(&computer.adapter)?;
        if record.adapter.is_none() {
            let was = adapter_was(&computer.adapter, adapter.as_deref())?;
            record.former.extend(was.1);
            record.adapter = Some(was.0);
        }
        // Before any change, so a run that is cut off can be repaired or undone.
        computer.save_record(&record)?;
        let after = adapter_set(&computer.adapter, adapter.as_deref(), url, &record.token)?;
        if adapter.as_deref() != Some(after.as_str()) {
            let was = adapter_was(&computer.adapter, adapter.as_deref())?.0;
            settings::write(&computer.adapter, &after, true)?;
            steps.push(Step {
                path: computer.adapter.clone(),
                before: adapter,
                after,
                private: true,
                undo: Box::new(move |now| adapter_undo(&was, now)),
                program: None,
            });
        }
        for program in &found {
            let _lock = program.lock()?;
            let text = settings::read(&program.path)?; // a running agent may have changed it since
            let (after, was) = program.set(text.as_deref(), &exe)?;
            if !record.files.contains_key(&program.path) {
                record.files.insert(program.path.clone(), was.clone());
                computer.save_record(&record)?;
            }
            if text.as_deref() == Some(after.as_str()) {
                continue;
            }
            if let Some(text) = &text {
                settings::back_up(&program.path, text)?;
            }
            settings::write(&program.path, &after, false)?;
            steps.push(Step {
                path: program.path.clone(),
                before: text,
                after,
                private: false,
                undo: Box::new(move |now| program.undo(now, &was)),
                program: Some(program),
            });
        }
        report(computer, &found, out)
    };
    if let Err(why) = change() {
        if !claimed.is_empty() {
            release(url, &claimed);
        }
        let failed: Vec<String> = steps.iter().rev().filter_map(|s| s.undo().err()).collect();
        if !failed.is_empty() {
            // The record and the program stay, so the disconnect command can finish this.
            let _ = writeln!(
                out,
                "It did not work, and not every change could be undone: {}. Run the disconnect command from the Computers page.",
                failed.join("; ")
            );
            return Err(why);
        }
        match earlier {
            Some(text) => settings::write(&computer.record(), &text, true)?,
            None => {
                computer.uninstall();
            }
        }
        if !steps.is_empty() {
            let _ = writeln!(out, "It did not work, so the changes were undone.");
        }
        return Err(why);
    }
    drop(steps);
    settle(computer, &mut record);
    let _ = writeln!(
        out,
        "Done. Start a new session in each agent: Claude Code and Grok join by themselves, the others when you ask them to register with duplex."
    );
    Ok(true)
}

fn recorded(path: &Path, was: &Changed) -> Option<Program> {
    let id = ["claude", "codex", "grok", "gemini", "cursor", "devin"]
        .into_iter()
        .find(|id| *id == was.program)?;
    Some(Program {
        id,
        path: path.to_path_buf(),
    })
}

/// Whether the entry sets `DUPLEX_ADAPTER_CONFIG`: its server would not use this access.
fn names_adapter(program: &Program, text: &str) -> bool {
    match program.json() {
        Some(file) => file
            .raw(
                Some(text),
                &[MADE, "duplex", "env", "DUPLEX_ADAPTER_CONFIG"],
            )
            .is_ok_and(|raw| raw.is_some()),
        None => program
            .toml()
            .words(
                text,
                &["mcp_servers", "duplex", "env"],
                "DUPLEX_ADAPTER_CONFIG",
            )
            .is_some(),
    }
}

/// Reads everything back as the agents will and tries it: the entry, the program it starts and
/// the access that program loads.
fn report(computer: &Computer, found: &[Program], out: &mut dyn Write) -> Result<(), String> {
    let exe = computer.program();
    let said = Command::new(&exe)
        .arg("--version")
        .output()
        .map_err(|e| format!("{} does not run ({e})", exe.display()))?;
    if !said.status.success() {
        return Err(format!("{} does not run", exe.display()));
    }
    let config = AdapterConfig::load(&computer.adapter)?
        .ok_or_else(|| format!("{} is not there", computer.adapter.display()))?;
    if !works(&config.broker_url, &config.enrollment_token)? {
        return Err(format!(
            "Duplex did not accept what {} now holds",
            computer.adapter.display()
        ));
    }
    for program in found {
        if !program.is_ours(settings::read(&program.path)?.as_deref(), &exe)? {
            return Err(format!(
                "{} does not hold the duplex server",
                program.path.display()
            ));
        }
        let note = if program.id == "cursor" {
            CURSOR_NOTE
        } else {
            ""
        };
        let _ = writeln!(out, "  {}: connected{note}", program.name());
    }
    Ok(())
}

/// Takes out what `connect` added; false when the person said no.
pub fn disconnect(computer: &Computer, out: &mut dyn Write) -> Result<bool, String> {
    let record = computer.load_record()?;
    if record.url.is_empty() {
        let _ = writeln!(
            out,
            "This computer was not connected to Duplex with its command, so there is nothing to remove."
        );
        return Ok(true);
    }
    let exe = computer.program();
    let _ = writeln!(
        out,
        "This disconnects this computer from Duplex.\n\nIt will:"
    );
    let mut todo = Vec::new();
    for (path, was) in &record.files {
        let Some(program) = recorded(path, was) else {
            continue;
        };
        // A file that cannot be undone must not keep the access alive.
        let undone = settings::read(path).and_then(|text| {
            let ours = program.is_ours(text.as_deref(), &exe)?;
            if ours {
                program.undo(&text.unwrap_or_default(), was)?;
            }
            Ok(ours)
        });
        let does = match &undone {
            Err(why) => format!("leave its settings alone: {why}"),
            Ok(false) => format!(
                "leave {} alone: its entry is no longer the one this command made",
                path.display()
            ),
            Ok(true) if was.entry.is_some() => {
                format!("put back the earlier server entry in {}", path.display())
            }
            Ok(true) => format!("take the server out of {}", path.display()),
        };
        line(out, program.name(), &does);
        if undone == Ok(true) {
            todo.push((program, was));
        }
    }
    let accesses: Vec<(&str, &str)> = record
        .former
        .iter()
        .map(|(url, token)| (url.as_str(), token.as_str()))
        .chain([(record.url.as_str(), record.token.as_str())])
        .filter(|(_, token)| !token.is_empty())
        .collect();
    let adapter = record
        .adapter
        .as_ref()
        .filter(|a| accesses.iter().any(|(_, token)| holds(&a.path, token)));
    let from = adapter.map_or(String::new(), |a| {
        let earlier = if a.enrollment_token.is_some() {
            ", putting back what it held before"
        } else {
            ""
        };
        format!(" and take it out of {}{earlier}", a.path.display())
    });
    line(out, "Access", &format!("end this computer's access{from}"));
    line(
        out,
        "Program",
        &format!("delete {}", computer.folder().display()),
    );
    let _ = writeln!(
        out,
        "\nNothing else changes, and no conversation is deleted."
    );
    if !computer.say_yes(out) {
        let _ = writeln!(out, "Nothing was changed.");
        return Ok(false);
    }
    for (program, was) in todo {
        let _lock = program.lock()?;
        let text = settings::read(&program.path)?.unwrap_or_default();
        let after = program.undo(&text, was)?;
        if was.made_file && program.is_blank(&after) {
            settings::remove(&program.path)?;
        } else {
            settings::write(&program.path, &after, false)?;
        }
    }
    if let Some(was) = adapter {
        let after = adapter_undo(was, &settings::read(&was.path)?.unwrap_or_default())?;
        let file = JsonFile {
            path: &was.path,
            comments: false,
        };
        if was.made_file && file.is_empty(&after) {
            settings::remove(&was.path)?;
            // What the sessions of this access kept beside it: their own tokens, which have ended.
            let dir = computer.home.join(".duplex-chat");
            if was.path.parent() == Some(&dir) {
                let _ = fs::remove_dir_all(dir.join("bindings"));
                let _ = fs::remove_file(dir.join("probes.json"));
            }
        } else {
            settings::write(&was.path, &after, true)?;
        }
    }
    // Every one, also after a broker that did not answer.
    let ended = accesses
        .iter()
        .fold(true, |ended, (url, token)| release(url, token) && ended);
    if !computer.uninstall() {
        let _ = writeln!(
            out,
            "An open session still runs the program, so {} is left. Delete it when that session has ended.",
            computer.folder().display()
        );
    }
    if !ended {
        let _ = writeln!(
            out,
            "Duplex did not answer, so also press Disconnect for this computer on its Computers page."
        );
    }
    let _ = writeln!(
        out,
        "Done. Restart any agent that is open. The copies named *.before-duplex-* are yours to keep or delete."
    );
    Ok(true)
}
