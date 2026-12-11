#![cfg(target_os = "linux")]

mod common;

use common::{FakeBroker, SESSION, Scratch, TOKEN, claude_request};
use duplex_waker::config::Paths;
use duplex_waker::launch::{
    CLAUDE_ROUTE, CODEX_ROUTE, Launcher, Plan, Settle, SystemLauncher, Tools, wake_line,
};
use duplex_waker::log::Log;
use duplex_waker::machine::MachineTools;
use duplex_waker::registry::{LinuxProcesses, Liveness, ProcState, ProcessTable, session_liveness};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn mock_tool(dir: &Path, name: &str) {
    let tool = dir.join(name);
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\nset -eu\n\
            test -z \"${{ANTHROPIC_API_KEY+x}}${{OPENAI_API_KEY+x}}${{DUPLEX_WAKER_HOME+x}}\"\n\
            printf '%s\\n' \"$@\" > \"$HOME/{name}.args\"\n"
        ),
    )
    .unwrap();
    fs::set_permissions(tool, fs::Permissions::from_mode(0o700)).unwrap();
}

fn mock_native_claude(dir: &Path) {
    let src = dir.join("mock_claude.rs");
    fs::write(
        &src,
        r#"fn main() {
            assert!(std::env::var_os("ANTHROPIC_API_KEY").is_none());
            assert!(std::env::var_os("OPENAI_API_KEY").is_none());
            let out = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("claude.args");
            let args = std::env::args().skip(1).collect::<Vec<_>>();
            std::fs::write(out, args.join("\n") + "\n").unwrap();
        }"#,
    )
    .unwrap();
    assert!(
        Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(src)
            .arg("-o")
            .arg(dir.join("claude"))
            .status()
            .unwrap()
            .success()
    );
}

fn waker(home: &Path, broker_dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_duplex-waker"));
    cmd.env_clear()
        .env("HOME", home)
        .env("DUPLEX_WAKER_HOME", broker_dir)
        .env("ANTHROPIC_API_KEY", "fixture-only")
        .env("OPENAI_API_KEY", "fixture-only");
    cmd
}

#[test]
fn linux_binary_starts_both_routes_and_excludes_a_second_instance() {
    const THREAD: &str = "11111111-2222-4333-8444-555555555555";
    const MESSAGE: &str = "6058b30915944089b93e6d61672f5134";
    let home = Scratch::new("linux-entrypoint");
    let bins = home.dir(".local/bin");
    home.dir(".claude/sessions");
    mock_native_claude(&bins);
    mock_tool(&bins, "codex");
    let broker = FakeBroker::start();
    let broker_dir = home.dir("duplex");
    fs::write(
        broker_dir.join("waker.json"),
        serde_json::json!({"broker_url": broker.url, "token": TOKEN}).to_string(),
    )
    .unwrap();
    let claude = claude_request("claude-start", home.path());
    let mut codex = claude_request("codex-start", home.path());
    codex["provider"] = "codex".into();
    codex["native_id"] = THREAD.into();
    broker.list(&[claude, codex]);

    let _child = Running(waker(home.path(), &broker_dir).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    let reports = loop {
        let rows = broker.started();
        if rows.len() == 2 || Instant::now() >= deadline {
            break rows;
        }
        thread::sleep(Duration::from_millis(25));
    };
    let actual: Vec<_> = reports
        .iter()
        .map(|(id, report)| {
            (
                id.as_str(),
                report["ok"].as_bool(),
                report["route"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        actual,
        [
            ("claude-start", Some(true), Some(CLAUDE_ROUTE)),
            ("codex-start", Some(true), Some(CODEX_ROUTE)),
        ]
    );
    assert_eq!(
        fs::read_to_string(home.path().join("claude.args")).unwrap(),
        format!("-p\n--resume\n{SESSION}\n{}\n", wake_line(SESSION, MESSAGE)),
    );
    assert_eq!(
        fs::read_to_string(home.path().join("codex.args")).unwrap(),
        format!(
            "queue\n--thread\n{THREAD}\n--message\n{}\n--resume\n",
            wake_line(THREAD, MESSAGE)
        ),
    );

    let mut second = Running(waker(home.path(), &broker_dir).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = second.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "second instance did not exit");
        thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
    let log = fs::read_to_string(broker_dir.join("waker.log")).unwrap();
    assert!(log.contains("another waker is running; exiting"));
    let started = format!("waker {} started", env!("CARGO_PKG_VERSION"));
    assert_eq!(log.matches(&started).count(), 1);
}

#[test]
fn only_the_codex_resume_warning_without_an_active_writer_reports_failure() {
    const WARNING: &str = include_str!(
        "../../duplex/tests/fixtures/replay/codex-0.172.0/codex-queue-stderr/resume-warning.txt"
    );
    const ACTIVE: &str = include_str!(
        "../../duplex/tests/fixtures/replay/codex-0.172.0/codex-queue-stderr/active-writer.txt"
    );
    let scratch = Scratch::new("codex-resume-warning");
    let mut plan = Plan {
        route: CODEX_ROUTE,
        program: "/bin/bash".into(),
        args: ["-c", "printf '%s' \"$1\" >&2", "fixture", WARNING]
            .map(str::to_owned)
            .into(),
        cwd: Some(scratch.path().to_owned()),
        settle: Settle::ExitZero(Duration::from_secs(5)),
        exclusive: None,
    };
    let mut launcher = SystemLauncher::new(
        Arc::new(LinuxProcesses),
        Log::new(&scratch.path().join("waker.log")),
    );
    let error = launcher.start("warning", SESSION, &plan).unwrap_err();
    assert_eq!(
        error,
        "Codex queued the wake but could not resume the thread"
    );
    plan.args[3] = ACTIVE.to_owned();
    assert!(launcher.start("active-writer", SESSION, &plan).is_ok());
}

#[test]
fn a_timed_out_linux_codex_wrapper_does_not_leave_its_child_running() {
    let scratch = Scratch::new("codex-timeout");
    let plan = Plan {
        route: CODEX_ROUTE,
        program: "/bin/bash".into(),
        args: ["-c", "/bin/sleep 4 & printf '%s' \"$!\" > child.pid; wait"]
            .map(str::to_owned)
            .into(),
        cwd: Some(scratch.path().to_owned()),
        settle: Settle::ExitZero(Duration::from_millis(500)),
        exclusive: None,
    };
    let mut launcher = SystemLauncher::new(
        Arc::new(LinuxProcesses),
        Log::new(&scratch.path().join("waker.log")),
    );
    let error = launcher.start("timeout", SESSION, &plan).unwrap_err();
    assert!(error.contains("did not finish"));
    let child = fs::read_to_string(scratch.path().join("child.pid"))
        .unwrap()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while LinuxProcesses.state(child) != ProcState::Gone && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(LinuxProcesses.state(child), ProcState::Gone);
}

#[test]
fn linux_refuses_a_claude_script_wrapper() {
    let home = Scratch::new("claude-script");
    mock_tool(&home.dir(".local/bin"), "claude");
    let tools = MachineTools {
        paths: Paths {
            profile: home.path().to_owned(),
        },
    };
    assert!(tools.claude().is_none());
}

#[test]
fn real_linux_registry_detects_matching_start_ticks_and_an_opening_process() {
    const LIVE_SESSION: &str = "d35df5bc-de30-4e26-80d1-6d8cc260ff89";
    let sessions = Scratch::new("linux-liveness");
    let pid = std::process::id();
    let ProcState::Running(started) = LinuxProcesses.state(pid) else {
        panic!("current process should be live");
    };
    let record = sessions.path().join(format!("{pid}.json"));
    let write = |created: u64| {
        fs::write(
            &record,
            serde_json::json!({"pid": pid, "sessionId": LIVE_SESSION, "procStart": created.to_string()})
                .to_string(),
        )
        .unwrap();
    };
    write(started);
    assert_eq!(
        session_liveness(sessions.path(), LIVE_SESSION, &LinuxProcesses),
        Liveness::Live { pid }
    );
    write(started + 1);
    assert_eq!(
        session_liveness(sessions.path(), LIVE_SESSION, &LinuxProcesses),
        Liveness::Closed
    );

    let binary = sessions.path().join("claude");
    symlink("/bin/bash", &binary).unwrap();
    let child = Running(
        Command::new(binary)
            .arg0(format!("claude --resume={LIVE_SESSION}"))
            .args(["-c", "read -r unused"])
            .env_clear()
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    assert_eq!(
        session_liveness(sessions.path(), LIVE_SESSION, &LinuxProcesses),
        Liveness::Live { pid: child.0.id() },
    );
}
