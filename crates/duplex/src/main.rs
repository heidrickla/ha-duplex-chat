use duplex_adapter::adapter::Adapter;
use duplex_adapter::compat;
use duplex_adapter::config::{AdapterConfig, default_config_path};
use duplex_adapter::identity::{self, Host, Participant, PullSession, Runtime, SessionIdentity};
use duplex_adapter::log;
use duplex_adapter::mcp::{self, tools::Server};
use duplex_adapter::runtime::{self, Verdict, probe};
use duplex_proto::BrokerClient;
use serde_json::json;
use std::collections::HashMap;
use std::io::Write;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
duplex: joins native coding-agent sessions to a duplex broker

Usage:
  duplex connect URL CODE  connect this computer; the panel's Computers page gives the command that runs it
  duplex disconnect     take out what connecting this computer added
  duplex setup ...      write adapter.json and register the MCP server with Claude Code and Codex
  duplex owner ...      owner commands: enroll this machine, then sessions, groups, tasks and more
  duplex mcp            run the MCP server on stdin and stdout (what `duplex setup` registers)
  duplex gui-mcp --workspace DIR --state DIR   serve guarded Antigravity App conversations
  duplex gui-hook --workspace DIR --state DIR  add a single-use identity receipt before GUI tools
  duplex opencode       serve the proxy endpoints in ~/.duplex-chat/opencode.json
  duplex antigravity    hold one genuine native subscription session from ~/.duplex-chat/antigravity.json
  duplex antigravity quota  export native week/5h metadata as JSON without a model prompt
  duplex flow runner --broker URL [--once]   run the checks of approved flows for this host
  duplex compat check   compare the Claude Code and Codex releases with the ones this build was reviewed against
  duplex files ...      mirror forge and GitHub issues and pull requests as Markdown files (docs/files.md)
  duplex --version

`duplex setup` and `duplex owner` with no arguments print their own usage.";

fn run_connect(address: Option<(&str, &str)>) -> ExitCode {
    use duplex_adapter::connect::{Computer, connect, disconnect};
    let (computer, out) = (Computer::this(), &mut std::io::stdout());
    let done = match address {
        Some((url, code)) => connect(&computer, url, code, out),
        None => disconnect(&computer, out),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(why) => {
            println!("{why}.");
            ExitCode::FAILURE
        }
    }
}

fn run_setup(args: &[String]) -> ExitCode {
    let token = std::env::var("DUPLEX_ENROLLMENT_TOKEN").ok();
    let options = match duplex_adapter::setup::parse(args, token, default_config_path()) {
        Ok(options) => options,
        Err(why) => {
            eprintln!("{why}\n\n{}", duplex_adapter::setup::USAGE);
            return ExitCode::from(2);
        }
    };
    let exe = std::env::current_exe().unwrap_or_else(|_| "duplex".into());
    match duplex_adapter::setup::run(
        &options,
        &duplex_adapter::setup::System,
        &exe,
        &mut std::io::stdout().lock(),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

fn run_owner(args: &[String]) -> ExitCode {
    use duplex_adapter::owner::{Failure, USAGE, device_path, run};
    match run(args, &mut std::io::stdout().lock(), &device_path()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Usage) => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
        Err(Failure::Said(why)) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// The host this server runs in, for `bridge_status` and `bridge_register`, with the start of
/// the session id the runtime named (`id`), where it named one.
fn host_json(host: Host, id: Option<&str>) -> serde_json::Value {
    match id {
        Some(id) => {
            json!({"host": host.name(), "id_prefix": id.chars().take(8).collect::<String>()})
        }
        None => json!({"host": host.name()}),
    }
}

/// A Grok session as Grok named it to this server: `GROK_SESSION_ID` (Grok 1.0.112, measured),
/// when the host is Grok and the id passes `grok.mcp.session_env`.
fn grok_session(host: Host, env: &HashMap<String, String>) -> Option<PullSession> {
    if host != Host::Pull(Runtime::Grok) {
        return None;
    }
    let id = env.get("GROK_SESSION_ID")?.trim();
    if probe::grok_session_env(Some(id)) != Verdict::Pass {
        return None;
    }
    let cwd = std::env::current_dir().map_or_else(|_| ".".to_owned(), |d| d.display().to_string());
    Some(PullSession {
        runtime: Runtime::Grok,
        session_id: id.to_owned(),
        title_text: String::new(),
        cwd,
        from_env: true,
        runtime_home: identity::grok_home(env, &identity::default_home()),
    })
}

fn run_mcp() -> ExitCode {
    let env: HashMap<String, String> = std::env::vars().collect();
    let parent = identity::parent_process();
    let parent_argv = parent
        .as_ref()
        .map_or_else(Vec::new, |(pid, _)| identity::process_argv(*pid));
    let host = Host::detect_parent(
        &env,
        parent.as_ref().map(|(_, name)| name.as_str()),
        &parent_argv,
    );
    let session = SessionIdentity::from_env(&env).filter(|_| host == Host::Claude);
    let grok = grok_session(host, &env);
    let id = session
        .as_ref()
        .map(|s| s.session_id.as_str())
        .or(grok.as_ref().map(|g| g.session_id.as_str()));
    let server = Arc::new(Server::new(host_json(host, id)));
    let path = default_config_path();
    if session.is_none()
        && grok.is_none()
        && let Ok(Some(config)) = AdapterConfig::load(&path)
    {
        std::thread::spawn(move || {
            let client = BrokerClient::new(&config.broker_url, Duration::from_secs(15));
            let version = || match host {
                Host::Pull(runtime) => identity::program_version(
                    &[runtime.program().to_owned()],
                    runtime.version_env(),
                ),
                _ => parent.as_ref().map_or_else(
                    || identity::UNKNOWN.to_owned(),
                    |(pid, _)| identity::claude_version_of(&identity::default_home(), *pid),
                ),
            };
            runtime::tell_unbound(&client, &config.enrollment_token, host, &env, &version);
        });
    }
    if let Some(grok) = grok {
        match AdapterConfig::load(&path) {
            Ok(Some(config)) => {
                let adapter = Arc::new(Adapter::new(config, Participant::Pull(grok)));
                // Registered now, so the session can be messaged before it first reads.
                if let Err(err) = adapter.answer_call() {
                    log::warn(format!("the Grok session did not register: {err}"));
                }
                adapter.spawn_watch();
                server.set(adapter);
            }
            Ok(None) => log::info(format!(
                "{} is missing: duplex-chat is not active in this session",
                path.display()
            )),
            Err(why) => log::warn(why),
        }
    }
    if let Some(identity) = session {
        match AdapterConfig::load(&path) {
            Ok(Some(config)) => {
                let adapter = Arc::new(Adapter::new(config, Participant::Claude(identity)));
                adapter.spawn();
                server.set(adapter);
            }
            Ok(None) => log::info(format!(
                "{} is missing: duplex-chat is not active in this session",
                path.display()
            )),
            Err(why) => log::warn(why),
        }
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    match mcp::serve(&server, stdin.lock(), &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            log::warn(format!("stdio closed: {err}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn run_gui_mcp(workspace: &str, state: &str) -> ExitCode {
    let workspace = std::path::Path::new(workspace);
    let state = std::path::Path::new(state);
    if !workspace.is_absolute() || !workspace.is_dir() || !state.is_absolute() {
        eprintln!(
            "GUI MCP needs an existing absolute workspace and an absolute receipt state path"
        );
        return ExitCode::from(2);
    }
    let server = Server::new(json!({
        "host": "antigravity-gui", "workspace": workspace.display().to_string(),
        "state": state.display().to_string(),
    }));
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    match mcp::serve(&server, stdin.lock(), &mut stdout) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(target_os = "linux")]
fn run_gui_hook(workspace: &str, state: &str) -> ExitCode {
    use duplex_adapter::gui::{self, hook::Guard};
    use std::io::Read;
    let workspace = std::path::PathBuf::from(workspace);
    let state = std::path::PathBuf::from(state);
    if !workspace.is_absolute() || !workspace.is_dir() || !state.is_absolute() {
        eprintln!(
            "GUI hook needs an existing absolute workspace and an absolute receipt state path"
        );
        return ExitCode::from(2);
    }
    let mut raw = Vec::new();
    if std::io::stdin()
        .take(1 << 20)
        .read_to_end(&mut raw)
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    let guard = Guard {
        server: gui::SERVER.into(),
        workspace,
        state,
        ttl_secs: gui::RECEIPT_TTL_SECS,
    };
    let answer = duplex_adapter::gui::hook::decide(&raw, &guard, gui::now_secs());
    println!("{}", answer.output);
    ExitCode::SUCCESS
}

/// Reads a URL with `curl`: the release check is a maintainer's command, and the adapter
/// itself carries no TLS stack.
fn fetch(url: &str) -> Result<String, String> {
    let done = std::process::Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "20",
        ])
        .args([
            "--user-agent",
            "duplex compat check",
            "--header",
            "accept: application/json, text/plain",
        ])
        .arg(url)
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !done.status.success() {
        return Err(String::from_utf8_lossy(&done.stderr).trim().to_owned());
    }
    String::from_utf8(done.stdout).map_err(|e| e.to_string())
}

fn run_compat() -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    let status = compat::check(&fetch, &compat::manifest(), &mut |line| {
        let _ = writeln!(stdout, "{line}");
    });
    ExitCode::from(u8::try_from(status).unwrap_or(2))
}

fn main() -> ExitCode {
    if let Some(status) = duplex_adapter::opencode::maybe_supervise_child() {
        return status;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version" | "-V"] => {
            println!("duplex {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        ["mcp"] => run_mcp(),
        #[cfg(target_os = "linux")]
        ["gui-mcp", "--workspace", workspace, "--state", state] => run_gui_mcp(workspace, state),
        #[cfg(target_os = "linux")]
        ["gui-hook", "--workspace", workspace, "--state", state] => run_gui_hook(workspace, state),
        ["antigravity"] => match duplex_adapter::antigravity::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("{why}");
                ExitCode::FAILURE
            }
        },
        ["antigravity", "quota"] => match duplex_adapter::antigravity::quota() {
            Ok(value) => {
                println!("{value}");
                ExitCode::SUCCESS
            }
            Err(why) => {
                eprintln!("{why}");
                ExitCode::FAILURE
            }
        },
        ["opencode"] => match duplex_adapter::opencode::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("{why}");
                ExitCode::FAILURE
            }
        },
        ["compat", "check"] => run_compat(),
        ["flow", "runner", ..] => match duplex_adapter::flow::run(&args[2..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("{why}");
                ExitCode::FAILURE
            }
        },
        ["files", ..] => ExitCode::from(duplex_files::main(&args[1..])),
        ["connect", url, code] => run_connect(Some((url, code))),
        ["disconnect"] => run_connect(None),
        ["setup", ..] => run_setup(&args[1..]),
        ["owner", ..] => run_owner(&args[1..]),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
