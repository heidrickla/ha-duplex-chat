//! `duplex setup`: takes a machine from nothing to a registered adapter. It writes
//! `~/.duplex-chat/adapter.json` and registers `duplex mcp` as an MCP server with each runtime
//! that is installed: through its own `mcp add` for Claude Code, Codex and Grok, and in its
//! documented MCP config file for Gemini CLI, Cursor and Devin (docs/runtimes.md). Pi has no
//! MCP client, so it is only reported.

use crate::identity::{default_codex_argv, default_home};
use duplex_proto::BrokerClient;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const USAGE: &str = "\
duplex setup --broker <url> [--enrollment-token <token>] [--poll-seconds <n>] [--no-claude] [--no-codex]
             [--no-grok] [--no-gemini] [--no-cursor] [--no-pi] [--no-devin] [--no-check]
             [--config <adapter.json>]

The enrollment token is the broker's `enrollment_token` option. Prefer the DUPLEX_ENROLLMENT_TOKEN
environment variable to the flag: a flag shows in the process list.";

#[derive(Debug, PartialEq)]
pub struct Options {
    pub broker: String,
    pub enrollment_token: String,
    pub poll_seconds: Option<f64>,
    pub claude: bool,
    pub codex: bool,
    pub grok: bool,
    pub gemini: bool,
    pub cursor: bool,
    pub pi: bool,
    pub devin: bool,
    pub check: bool,
    pub config: PathBuf,
    pub files: McpFiles,
}

/// The MCP config files setup writes for the runtimes that have no `mcp add` it uses: each
/// runtime's user-scope file, where its own documentation puts it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpFiles {
    /// `~/.gemini/settings.json`, under `GEMINI_CLI_HOME` when it is set.
    pub gemini: PathBuf,
    /// `~/.cursor/mcp.json`.
    pub cursor: PathBuf,
    /// `$XDG_CONFIG_HOME/devin/mcp_config.json`, else `~/.config/devin/mcp_config.json`.
    pub devin: PathBuf,
}

impl McpFiles {
    pub fn from_env(env: &HashMap<String, String>, home: &Path) -> Self {
        let set = |key: &str| env.get(key).filter(|v| !v.is_empty()).map(PathBuf::from);
        Self {
            gemini: set("GEMINI_CLI_HOME")
                .unwrap_or_else(|| home.to_path_buf())
                .join(".gemini")
                .join("settings.json"),
            cursor: home.join(".cursor").join("mcp.json"),
            devin: set("XDG_CONFIG_HOME")
                .unwrap_or_else(|| home.join(".config"))
                .join("devin")
                .join("mcp_config.json"),
        }
    }
}

/// Reads the arguments; `env_token` is `DUPLEX_ENROLLMENT_TOKEN`.
pub fn parse(
    args: &[String],
    env_token: Option<String>,
    default_config: PathBuf,
) -> Result<Options, String> {
    let mut options = Options {
        broker: String::new(),
        enrollment_token: env_token.unwrap_or_default(),
        poll_seconds: None,
        claude: true,
        codex: true,
        grok: true,
        gemini: true,
        cursor: true,
        pi: true,
        devin: true,
        check: true,
        config: default_config,
        files: McpFiles::from_env(&std::env::vars().collect(), &default_home()),
    };
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        let mut value = || {
            rest.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--broker" => options.broker = value()?,
            "--enrollment-token" => options.enrollment_token = value()?,
            "--poll-seconds" => {
                options.poll_seconds = Some(
                    value()?
                        .parse()
                        .map_err(|_| "--poll-seconds is a number".to_owned())?,
                )
            }
            "--config" => options.config = PathBuf::from(value()?),
            "--no-claude" => options.claude = false,
            "--no-codex" => options.codex = false,
            "--no-grok" => options.grok = false,
            "--no-gemini" => options.gemini = false,
            "--no-cursor" => options.cursor = false,
            "--no-pi" => options.pi = false,
            "--no-devin" => options.devin = false,
            "--no-check" => options.check = false,
            other => return Err(format!("unknown option {other}")),
        }
    }
    // The adapter has no TLS stack, as the waker has none: the broker is plain HTTP.
    if !options.broker.starts_with("http://") {
        return Err(
            "--broker is the broker's http:// address, e.g. http://homeassistant.local:8790"
                .to_owned(),
        );
    }
    if options.enrollment_token.trim().is_empty() {
        return Err("the enrollment token is missing: pass --enrollment-token or set DUPLEX_ENROLLMENT_TOKEN".to_owned());
    }
    Ok(options)
}

/// How setup runs the Claude Code and Codex command lines.
pub trait Runner {
    /// The program to run for `name` when it is installed.
    fn find(&self, name: &str) -> Option<String>;
    /// Runs it; whether it succeeded, and what it said.
    fn run(&self, program: &str, args: &[String]) -> io::Result<(bool, String)>;
}

pub struct System;

impl Runner for System {
    fn find(&self, name: &str) -> Option<String> {
        let mut candidates = vec![name.to_owned()];
        if cfg!(windows) {
            // npm installs a `.cmd` shim, which Command does not find by the bare name.
            candidates.push(format!("{name}.cmd"));
        }
        if name == "codex" {
            candidates.splice(0..0, default_codex_argv());
        }
        candidates.into_iter().find(|c| {
            Command::new(c)
                .arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    fn run(&self, program: &str, args: &[String]) -> io::Result<(bool, String)> {
        let done = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .output()?;
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr)
        );
        Ok((done.status.success(), said.trim().to_owned()))
    }
}

fn write_config(options: &Options) -> Result<(), String> {
    let mut doc = json!({"broker_url": options.broker.trim_end_matches('/'), "enrollment_token": options.enrollment_token});
    if let Some(poll) = options.poll_seconds {
        doc["poll_seconds"] = json!(poll);
    }
    let path: &Path = &options.config;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {}", dir.display(), e.kind()))?;
    }
    std::fs::write(
        path,
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("cannot write {}: {}", path.display(), e.kind()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Whether the address answers as a duplex broker; the note says if it is still starting.
fn check_broker(broker: &str) -> Result<&'static str, String> {
    let health = BrokerClient::new(broker, Duration::from_secs(10))
        .get("/health", "")
        .map_err(|e| format!("the broker at {broker} did not answer /health: {e}"))?;
    if health["ok"] != true {
        return Err(format!(
            "the broker at {broker} answered /health with {health}, not a duplex broker's"
        ));
    }
    Ok(if health["ready"] == true {
        "ready"
    } else {
        "answers, still starting"
    })
}

/// Registers `duplex mcp` with one client: removes an earlier registration, then adds it.
fn register(
    runner: &dyn Runner,
    out: &mut dyn Write,
    name: &str,
    remove: &[&str],
    add: &[&str],
    exe: &Path,
) -> Result<(), String> {
    let Some(program) = runner.find(name) else {
        let _ = writeln!(out, "{name}: not found on PATH; skipped");
        return Ok(());
    };
    let remove: Vec<String> = remove.iter().map(|s| (*s).to_owned()).collect();
    let _ = runner.run(&program, &remove); // absent the first time
    let mut add: Vec<String> = add.iter().map(|s| (*s).to_owned()).collect();
    add.extend(["--".to_owned(), exe.display().to_string(), "mcp".to_owned()]);
    match runner.run(&program, &add) {
        Ok((true, _)) => {
            let _ = writeln!(out, "{name}: registered the duplex MCP server");
            Ok(())
        }
        Ok((false, said)) => Err(format!("{name} could not add the MCP server: {said}")),
        Err(e) => Err(format!("{name} could not be run: {e}")),
    }
}

/// The `duplex` entry in a runtime's MCP config file: `{"command", "args"}`, with Devin's
/// `transport` as its own `mcp add` writes it.
pub fn mcp_entry(runtime: &str, exe: &Path) -> Value {
    let mut entry = json!({"command": exe.display().to_string(), "args": ["mcp"]});
    if runtime == "devin" {
        entry["transport"] = json!("stdio");
    }
    entry
}

/// Puts `entry` as `mcpServers.duplex` in the JSON file at `path`, replacing only an earlier
/// `duplex` entry: every other key and server stays as it was, in its order. A file that is
/// not a JSON object (one with comments, say) is left alone and named, for a hand edit. The
/// file is replaced whole through a temporary file beside it, keeping its permissions.
pub fn merge_mcp_entry(path: &Path, entry: &Value) -> Result<(), String> {
    let mut doc: Map<String, Value> = match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Map::new(),
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(doc)) => doc,
            _ => {
                return Err(format!(
                    "{} is not a plain JSON object; add mcpServers.duplex = {entry} by hand",
                    path.display()
                ));
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(format!("cannot read {}: {}", path.display(), e.kind())),
    };
    let servers = doc
        .entry("mcpServers")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(servers) = servers else {
        return Err(format!(
            "{}: mcpServers is not an object; add the duplex entry by hand",
            path.display()
        ));
    };
    servers.insert("duplex".to_owned(), entry.clone());
    let text = serde_json::to_string_pretty(&Value::Object(doc)).map_err(|e| e.to_string())? + "\n";
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {}", dir.display(), e.kind()))?;
    }
    let fresh = path.with_extension("duplex-setup.tmp");
    let written = std::fs::write(&fresh, text).and_then(|()| {
        if let Ok(meta) = std::fs::metadata(path) {
            std::fs::set_permissions(&fresh, meta.permissions())?;
        }
        std::fs::rename(&fresh, path)
    });
    written.map_err(|e| {
        let _ = std::fs::remove_file(&fresh);
        format!("cannot write {}: {}", path.display(), e.kind())
    })
}

/// Registers `duplex mcp` in the MCP config file of runtime `name`, run as `program`, when it
/// is installed.
fn register_file(
    runner: &dyn Runner,
    out: &mut dyn Write,
    name: &str,
    program: &str,
    path: &Path,
    exe: &Path,
    note: &str,
) -> Result<(), String> {
    if runner.find(program).is_none() {
        let _ = writeln!(out, "{name}: not found on PATH; skipped");
        return Ok(());
    }
    merge_mcp_entry(path, &mcp_entry(name, exe))?;
    let _ = writeln!(
        out,
        "{name}: registered the duplex MCP server in {}{note}",
        path.display()
    );
    Ok(())
}

/// Runs setup. `exe` is the `duplex` binary the clients will start.
pub fn run(
    options: &Options,
    runner: &dyn Runner,
    exe: &Path,
    out: &mut dyn Write,
) -> Result<(), String> {
    if options.check {
        let state = check_broker(&options.broker)?;
        let _ = writeln!(out, "broker {}: {state}", options.broker);
    }
    write_config(options)?;
    let _ = writeln!(
        out,
        "wrote {} (the enrollment token is not shown)",
        options.config.display()
    );
    if options.claude {
        register(
            runner,
            out,
            "claude",
            &["mcp", "remove", "--scope", "user", "duplex"],
            &["mcp", "add", "--scope", "user", "duplex"],
            exe,
        )?;
    }
    if options.codex {
        register(
            runner,
            out,
            "codex",
            &["mcp", "remove", "duplex"],
            &["mcp", "add", "duplex"],
            exe,
        )?;
    }
    if options.grok {
        register(
            runner,
            out,
            "grok",
            &["mcp", "remove", "--scope", "user", "duplex"],
            &["mcp", "add", "--scope", "user", "duplex"],
            exe,
        )?;
    }
    if options.gemini {
        register_file(
            runner,
            out,
            "gemini",
            "gemini",
            &options.files.gemini,
            exe,
            "",
        )?;
    }
    if options.cursor {
        register_file(
            runner,
            out,
            "cursor",
            "cursor-agent",
            &options.files.cursor,
            exe,
            "; Cursor loads it once approved: run `cursor-agent mcp enable duplex` in the project, or start with --approve-mcps",
        )?;
    }
    if options.devin {
        register_file(runner, out, "devin", "devin", &options.files.devin, exe, "")?;
    }
    if options.pi && runner.find("pi").is_some() {
        let _ = writeln!(
            out,
            "pi: has no MCP client, so there is nothing to register; a Pi session joins only as a proxy endpoint (duplex opencode)"
        );
    }
    let _ = writeln!(
        out,
        "Start a session: Claude Code and Grok sessions join by themselves, a Codex task calls bridge_register with its thread id, and a Gemini, Cursor or Devin session calls bridge_register and reads its messages with bridge_receive."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        installed: Vec<&'static str>,
        calls: RefCell<Vec<(String, Vec<String>)>>,
        fail_add: bool,
    }

    impl Runner for Fake {
        fn find(&self, name: &str) -> Option<String> {
            self.installed.contains(&name).then(|| name.to_owned())
        }
        fn run(&self, program: &str, args: &[String]) -> io::Result<(bool, String)> {
            self.calls
                .borrow_mut()
                .push((program.to_owned(), args.to_vec()));
            let is_add = args.contains(&"add".to_owned());
            Ok((
                !(is_add && self.fail_add),
                if is_add && self.fail_add {
                    "boom".into()
                } else {
                    String::new()
                },
            ))
        }
    }

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    fn options(dir: &Path) -> Options {
        let mut options = parse(
            &args("--broker http://b:8790/ --enrollment-token tok-123 --no-check"),
            None,
            dir.join("adapter.json"),
        )
        .unwrap();
        options.files = McpFiles::from_env(&HashMap::new(), &dir.join("home"));
        options
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("duplex-setup-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_arguments_need_a_broker_and_a_token() {
        let config = PathBuf::from("a.json");
        let parsed = parse(
            &args("--broker http://b:8790 --poll-seconds 5 --no-codex"),
            Some("from-env".into()),
            config.clone(),
        )
        .unwrap();
        assert_eq!(
            parsed,
            Options {
                broker: "http://b:8790".into(),
                enrollment_token: "from-env".into(),
                poll_seconds: Some(5.0),
                claude: true,
                codex: false,
                grok: true,
                gemini: true,
                cursor: true,
                pi: true,
                devin: true,
                check: true,
                config,
                files: McpFiles::from_env(&std::env::vars().collect(), &default_home()),
            }
        );
        let none = parse(
            &args("--broker http://b --no-grok --no-gemini --no-cursor --no-pi --no-devin"),
            Some("t".into()),
            PathBuf::new(),
        )
        .unwrap();
        assert!(!(none.grok || none.gemini || none.cursor || none.pi || none.devin));
        assert!(
            parse(&args("--broker nope"), Some("t".into()), PathBuf::new())
                .unwrap_err()
                .contains("broker's http:// address")
        );
        assert!(
            parse(
                &args("--broker https://b"),
                Some("t".into()),
                PathBuf::new()
            )
            .unwrap_err()
            .contains("http:// address"),
            "no TLS stack"
        );
        assert!(
            parse(&args("--broker http://b"), None, PathBuf::new())
                .unwrap_err()
                .contains("enrollment token is missing")
        );
        assert!(
            parse(
                &args("--broker http://b --bogus"),
                Some("t".into()),
                PathBuf::new()
            )
            .unwrap_err()
            .contains("unknown option --bogus")
        );
        assert!(
            parse(&args("--broker"), Some("t".into()), PathBuf::new())
                .unwrap_err()
                .contains("needs a value")
        );
        let flag_wins = parse(
            &args("--broker http://b --enrollment-token flag"),
            Some("env".into()),
            PathBuf::new(),
        )
        .unwrap();
        assert_eq!(flag_wins.enrollment_token, "flag");
    }

    #[test]
    fn setup_writes_the_config_and_registers_each_installed_client_once() {
        let dir = scratch("both");
        let fake = Fake {
            installed: vec!["claude", "codex"],
            calls: RefCell::new(Vec::new()),
            fail_add: false,
        };
        let mut out = Vec::new();
        run(&options(&dir), &fake, Path::new("/opt/duplex"), &mut out).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("adapter.json")).unwrap())
                .unwrap();
        assert_eq!(
            written,
            json!({"broker_url": "http://b:8790", "enrollment_token": "tok-123"})
        );
        let said = String::from_utf8(out).unwrap();
        assert!(
            !said.contains("tok-123"),
            "the token is never shown: {said}"
        );
        assert!(
            said.contains("claude: registered") && said.contains("codex: registered"),
            "{said}"
        );
        let calls = fake.calls.borrow();
        let line = |i: usize| format!("{} {}", calls[i].0, calls[i].1.join(" "));
        assert_eq!(calls.len(), 4);
        assert_eq!(line(0), "claude mcp remove --scope user duplex");
        assert_eq!(
            line(1),
            "claude mcp add --scope user duplex -- /opt/duplex mcp"
        );
        assert_eq!(line(2), "codex mcp remove duplex");
        assert_eq!(line(3), "codex mcp add duplex -- /opt/duplex mcp");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_client_that_is_not_installed_is_skipped_and_a_refusal_is_reported() {
        let dir = scratch("one");
        let only_codex = Fake {
            installed: vec!["codex"],
            calls: RefCell::new(Vec::new()),
            fail_add: false,
        };
        let mut out = Vec::new();
        run(
            &options(&dir),
            &only_codex,
            Path::new("/x/duplex"),
            &mut out,
        )
        .unwrap();
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("claude: not found on PATH; skipped")
        );
        assert_eq!(only_codex.calls.borrow().len(), 2);
        let broken = Fake {
            installed: vec!["claude"],
            calls: RefCell::new(Vec::new()),
            fail_add: true,
        };
        let err = run(
            &options(&dir),
            &broken,
            Path::new("/x/duplex"),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(err, "claude could not add the MCP server: boom");
        let skipped = parse(
            &args(
                "--broker http://b --enrollment-token t --no-check --no-claude --no-codex --no-grok --no-gemini --no-cursor --no-pi --no-devin",
            ),
            None,
            dir.join("c.json"),
        )
        .unwrap();
        let none = Fake {
            installed: vec![
                "claude",
                "codex",
                "grok",
                "gemini",
                "cursor-agent",
                "devin",
                "pi",
            ],
            calls: RefCell::new(Vec::new()),
            fail_add: false,
        };
        run(&skipped, &none, Path::new("/x"), &mut Vec::new()).unwrap();
        assert!(none.calls.borrow().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreachable_broker_stops_setup_before_it_writes_anything() {
        let dir = scratch("down");
        let mut opts = options(&dir);
        opts.check = true;
        opts.broker = "http://127.0.0.1:9".into();
        let fake = Fake {
            installed: vec![],
            calls: RefCell::new(Vec::new()),
            fail_add: false,
        };
        let err = run(&opts, &fake, Path::new("/x"), &mut Vec::new()).unwrap_err();
        assert!(err.contains("did not answer /health"), "{err}");
        assert!(!dir.join("adapter.json").exists());
    }

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/setup")
                .join(name),
        )
        .unwrap()
    }

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn each_new_runtime_gets_the_server_its_own_way_and_every_user_entry_survives() {
        let dir = scratch("runtimes");
        let opts = options(&dir);
        let files = opts.files.clone();
        for (path, name) in [
            (&files.gemini, "gemini-settings.json"),
            (&files.cursor, "cursor-mcp.json"),
            (&files.devin, "devin-mcp_config.json"),
        ] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, fixture(name)).unwrap();
        }
        let before: Vec<Value> = [&files.gemini, &files.cursor, &files.devin]
            .into_iter()
            .map(|p| read(p))
            .collect();
        let fake = Fake {
            installed: vec!["grok", "gemini", "cursor-agent", "devin", "pi"],
            calls: RefCell::new(Vec::new()),
            fail_add: false,
        };
        let mut out = Vec::new();
        run(&opts, &fake, Path::new("/opt/duplex"), &mut out).unwrap();
        let said = String::from_utf8(out).unwrap();
        for name in ["grok", "gemini", "cursor", "devin"] {
            assert!(said.contains(&format!("{name}: registered")), "{said}");
        }
        assert!(said.contains("cursor-agent mcp enable duplex"), "{said}");
        assert!(said.contains("pi: has no MCP client"), "{said}");
        assert!(
            said.contains("claude: not found on PATH; skipped"),
            "{said}"
        );
        // Grok through its own command line, in the user scope only.
        let lines: Vec<String> = fake
            .calls
            .borrow()
            .iter()
            .map(|(p, a)| format!("{p} {}", a.join(" ")))
            .collect();
        assert_eq!(
            lines,
            [
                "grok mcp remove --scope user duplex",
                "grok mcp add --scope user duplex -- /opt/duplex mcp",
            ]
        );
        // The files: only mcpServers.duplex changed, every other key and server is as it was,
        // in its order.
        for (path, was) in [&files.gemini, &files.cursor, &files.devin]
            .into_iter()
            .zip(before)
        {
            let now = read(path);
            let mut expected = was.clone();
            let runtime = if path == &files.devin {
                "devin"
            } else {
                "gemini"
            };
            expected["mcpServers"]["duplex"] = mcp_entry(runtime, Path::new("/opt/duplex"));
            assert_eq!(now, expected, "{}", path.display());
            let keys = |v: &Value| -> Vec<String> {
                v["mcpServers"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect()
            };
            let mut old_keys = keys(&was);
            if !old_keys.iter().any(|k| k == "duplex") {
                old_keys.push("duplex".to_owned());
            }
            assert_eq!(keys(&now), old_keys, "order kept: {}", path.display());
        }
        assert_eq!(
            read(&files.devin)["mcpServers"]["duplex"],
            json!({"command": "/opt/duplex", "args": ["mcp"], "transport": "stdio"})
        );
        assert_eq!(
            read(&files.gemini)["mcpServers"]["duplex"],
            json!({"command": "/opt/duplex", "args": ["mcp"]}),
            "an earlier duplex entry is replaced"
        );
        // Run twice: the same files.
        let again: Vec<String> = [&files.gemini, &files.cursor, &files.devin]
            .into_iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        run(&opts, &fake, Path::new("/opt/duplex"), &mut Vec::new()).unwrap();
        let twice: Vec<String> = [&files.gemini, &files.cursor, &files.devin]
            .into_iter()
            .map(|p| std::fs::read_to_string(p).unwrap())
            .collect();
        assert_eq!(again, twice);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_file_that_is_missing_is_made_and_one_that_is_not_plain_json_is_left_alone() {
        let dir = scratch("files");
        let fresh = dir.join("new/.cursor/mcp.json");
        merge_mcp_entry(&fresh, &mcp_entry("cursor", Path::new("/d"))).unwrap();
        assert_eq!(
            read(&fresh),
            json!({"mcpServers": {"duplex": {"command": "/d", "args": ["mcp"]}}})
        );
        let commented = dir.join("settings.json");
        let text = "// my settings\n{\"mcpServers\": {}}\n";
        std::fs::write(&commented, text).unwrap();
        let err = merge_mcp_entry(&commented, &mcp_entry("gemini", Path::new("/d"))).unwrap_err();
        assert!(err.contains("by hand"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&commented).unwrap(),
            text,
            "untouched"
        );
        let odd = dir.join("odd.json");
        std::fs::write(&odd, r#"{"mcpServers": []}"#).unwrap();
        assert!(merge_mcp_entry(&odd, &json!({})).is_err());
        assert_eq!(
            std::fs::read_to_string(&odd).unwrap(),
            r#"{"mcpServers": []}"#
        );
        let env = HashMap::from([
            ("GEMINI_CLI_HOME".to_owned(), "/g".to_owned()),
            ("XDG_CONFIG_HOME".to_owned(), "/x".to_owned()),
        ]);
        let files = McpFiles::from_env(&env, Path::new("/h"));
        assert_eq!(files.gemini, Path::new("/g/.gemini/settings.json"));
        assert_eq!(files.cursor, Path::new("/h/.cursor/mcp.json"));
        assert_eq!(files.devin, Path::new("/x/devin/mcp_config.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
