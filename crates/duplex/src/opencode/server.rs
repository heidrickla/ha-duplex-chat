//! One process owns a single input and output. The broker reply never uses process diagnostics.

use super::config::headless_args;
use super::config::{Backend, Endpoint};
use super::replies::{MAX_ANSWER_BYTES, open_code_answer, runtime_answer};
use crate::identity::Runtime;
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const EVENT_STREAM_LIMIT: u64 = 4 * 1024 * 1024;

pub fn call(
    endpoint: &Endpoint,
    input: &str,
    deadline: Duration,
    supervisor: &Path,
) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "could not start the proxy runner")?;
    runtime.block_on(run(endpoint, input, deadline, supervisor))
}

async fn run(
    endpoint: &Endpoint,
    input: &str,
    deadline: Duration,
    supervisor: &Path,
) -> Result<String, String> {
    let executable = match &endpoint.backend {
        Backend::OpenCode { executable, .. }
        | Backend::Command { executable, .. }
        | Backend::Runtime { executable, .. } => executable,
    };
    let mut command = if cfg!(target_os = "linux") {
        let mut command = Command::new(supervisor);
        command
            .arg(super::SUPERVISOR_ARG)
            .arg(std::process::id().to_string())
            .arg(executable);
        command
    } else {
        Command::new(executable)
    };
    command
        .env_clear()
        .envs(crate::identity::child_env(std::env::vars()));
    match &endpoint.backend {
        Backend::OpenCode { model, .. } => {
            command
                .args(["run", "--format", "json", "--model"])
                .arg(model)
                .args(["--title", "Duplex proxy"])
                .env("OPENCODE_DB", ":memory:")
                .env("OPENCODE_DISABLE_AUTOUPDATE", "1");
        }
        Backend::Command { args, .. } => {
            command.args(args);
        }
        Backend::Runtime { runtime, args, .. } => {
            command.args(headless_args(*runtime)).args(args);
            command.envs(runtime.version_env().iter().copied());
            for name in runtime.passed_env() {
                if let Some(value) = std::env::var_os(name) {
                    command.env(name, value);
                }
            }
        }
    }

    let cwd = std::fs::canonicalize(&endpoint.cwd)
        .map_err(|e| format!("could not open the proxy working directory: {}", e.kind()))?;
    command
        .current_dir(&cwd)
        .env("PWD", &cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut command = CommandWrap::from(command);
    command.wrap(KillOnDrop);
    #[cfg(unix)]
    command.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    command
        .wrap(process_wrap::tokio::JobObject)
        .wrap(process_wrap::tokio::CreationFlags(
            windows::Win32::System::Threading::CREATE_NO_WINDOW,
        ));

    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start the proxy command: {}", e.kind()))?;
    let mut stdin = child.stdin().take().expect("piped stdin");
    let stdout = child.stdout().take().expect("piped stdout");
    let limit = match endpoint.backend {
        Backend::OpenCode { .. }
        | Backend::Runtime {
            runtime: Runtime::Grok | Runtime::Gemini,
            ..
        } => EVENT_STREAM_LIMIT,
        Backend::Command { .. } | Backend::Runtime { .. } => MAX_ANSWER_BYTES as u64,
    };
    let mut output = Vec::new();
    let exchange = async {
        let write = async move { stdin.write_all(input.as_bytes()).await };
        let read = async {
            stdout.take(limit + 1).read_to_end(&mut output).await?;
            if output.len() as u64 > limit {
                return Err(io::Error::from(io::ErrorKind::FileTooLarge));
            }
            Ok(())
        };
        tokio::try_join!(write, read, child.wait()).map(|(_, _, status)| status)
    };
    let finished = tokio::time::timeout(deadline, exchange).await;
    #[cfg(target_os = "linux")]
    if !matches!(finished, Ok(Ok(_))) {
        // The supervisor handles SIGTERM and reaps tool processes that started another session.
        let _ = child.signal(nix::libc::SIGTERM);
        if !matches!(
            tokio::time::timeout(Duration::from_secs(3), child.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    match finished {
        Err(_) => return Err("the proxy call timed out".into()),
        Ok(Err(e)) => {
            return Err(if e.kind() == io::ErrorKind::FileTooLarge {
                "proxy output exceeded its size limit".into()
            } else {
                format!("proxy process I/O failed: {}", e.kind())
            });
        }
        Ok(Ok(status)) if !status.success() => {
            return Err(format!("the proxy command failed ({status})"));
        }
        Ok(Ok(_)) => {}
    }
    match endpoint.backend {
        Backend::OpenCode { .. } => open_code_answer(&output),
        Backend::Command { .. } => super::replies::answer_text(
            std::str::from_utf8(&output).map_err(|_| "the proxy answer was not UTF-8")?,
        ),
        Backend::Runtime { runtime, .. } => runtime_answer(runtime, &output),
    }
}
