//! `duplex flow runner`: runs the checks of approved flows on this host (docs/flows.md).
//!
//! The broker never runs a command. A runner holds a token the owner issued for one host, asks
//! the broker for that host's queued checks, and runs each only after verifying it itself: the
//! definition's text must hash to the digest the owner approved, and the step it names must be
//! a check for this host. The command is read from that verified text, never from anything else
//! in the claim. It runs as an argv (no shell), in its `cwd`, with an environment of only the
//! variables its definition names, and is stopped at its timeout. Its exit code and the end of
//! its output, redacted, go back to the broker. A check that does not verify is refused, which
//! fails its run.

use crate::log;
use crate::redact::redact;
use duplex_proto::client::quote;
use duplex_proto::{BrokerClient, BrokerError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const USAGE: &str = "\
Usage: duplex flow runner --broker URL [--token-file PATH] [--interval SECONDS] [--once]

Runs the checks of approved flows for the host the runner token was issued for. The token is
read from DUPLEX_FLOW_RUNNER_TOKEN, or from the file --token-file names; the owner issues it in
the panel's Flows view. --once claims and runs what is queued now and exits.";
pub const TOKEN_ENV: &str = "DUPLEX_FLOW_RUNNER_TOKEN";
/// The most of a check's output the runner keeps, from its end.
pub const OUTPUT_KEEP: usize = 64 * 1024;
const MAX_TIMEOUT: u64 = 3600;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(10);

/// A verified check: what runs, where and for how long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckSpec {
    pub step_id: String,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<String>,
    pub timeout: Duration,
}

/// How a check ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// None when it was stopped or did not start.
    pub exit_code: Option<i32>,
    pub output: String,
    pub timed_out: bool,
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The check a claim names, once the claim proves it is what the owner approved; otherwise why
/// not. Only the definition's text and the step id are read from the claim.
pub fn verify(claim: &Value, host: &str) -> Result<CheckSpec, String> {
    let definition = &claim["definition"];
    let name = definition["name"].as_str().unwrap_or("?");
    let state = definition["state"].as_str().unwrap_or("unknown");
    if !matches!(state, "approved" | "retired") {
        return Err(format!("the flow {name} is {state}, not approved"));
    }
    let canonical = definition["canonical"]
        .as_str()
        .ok_or("the claim carries no definition text")?;
    let approved = definition["approved_digest"]
        .as_str()
        .ok_or_else(|| format!("the flow {name} carries no approval"))?;
    let actual = sha256_hex(canonical);
    if actual != approved {
        return Err(format!(
            "the flow {name} changed after its approval: its text hashes to sha256:{actual}, the owner approved sha256:{approved}"
        ));
    }
    if definition["digest"].as_str() != Some(approved) {
        return Err(format!(
            "the flow {name}'s digest is not the one the owner approved"
        ));
    }
    let parsed: Value =
        serde_json::from_str(canonical).map_err(|e| format!("the definition is not JSON: {e}"))?;
    let step_id = claim["step_id"].as_str().ok_or("the claim names no step")?;
    let step = parsed["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["id"] == step_id))
        .ok_or_else(|| format!("the flow {name} has no step {step_id}"))?;
    if step["kind"] != "check" {
        return Err(format!("step {step_id} of {name} is not a check"));
    }
    let step_host = step["host"].as_str().unwrap_or("");
    if step_host != host || claim["host"].as_str() != Some(host) {
        return Err(format!(
            "step {step_id} of {name} runs on {step_host}; this runner serves {host}"
        ));
    }
    let strings = |value: &Value| -> Option<Vec<String>> {
        value
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let argv = strings(&step["argv"])
        .filter(|argv| argv.first().is_some_and(|a| !a.trim().is_empty()))
        .ok_or_else(|| format!("step {step_id} of {name} has no argv"))?;
    let env = strings(&step["env"]).unwrap_or_default();
    let timeout = step["timeout"]
        .as_u64()
        .filter(|t| (1..=MAX_TIMEOUT).contains(t))
        .ok_or_else(|| {
            format!("step {step_id} of {name} has no timeout from 1 to {MAX_TIMEOUT}")
        })?;
    Ok(CheckSpec {
        step_id: step_id.to_owned(),
        argv,
        cwd: step["cwd"].as_str().map(str::to_owned),
        env,
        timeout: Duration::from_secs(timeout),
    })
}

/// The end of a stream's bytes, at most `OUTPUT_KEEP` of them.
fn keep_tail(buffer: &Mutex<Vec<u8>>, chunk: &[u8]) {
    let mut kept = buffer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    kept.extend_from_slice(chunk);
    if kept.len() > OUTPUT_KEEP {
        let cut = kept.len() - OUTPUT_KEEP;
        kept.drain(..cut);
    }
}

fn reader(
    mut stream: impl Read + Send + 'static,
    buffer: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Sender<()>,
) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            keep_tail(&buffer, &chunk[..n]);
        }
        let _ = done.send(());
    });
}

/// How long the runner waits, once a check has exited, for its output to close: a process the
/// check left behind may hold it open, and the runner reports without waiting on it.
const OUTPUT_GRACE: Duration = Duration::from_secs(5);

/// Runs a verified check. Its environment holds only the variables its definition names, read
/// from `env` (the runner's own); stdout and stderr are kept together, as they arrive.
pub fn run_check(spec: &CheckSpec, env: &HashMap<String, String>) -> Outcome {
    run_check_within(spec, env, OUTPUT_GRACE)
}

fn run_check_within(spec: &CheckSpec, env: &HashMap<String, String>, grace: Duration) -> Outcome {
    let mut command = Command::new(&spec.argv[0]);
    command
        .args(&spec.argv[1..])
        .env_clear()
        .envs(
            spec.env
                .iter()
                .filter_map(|name| env.get(name).map(|value| (name, value))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0); // so a timeout stops what the check started too
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return Outcome {
                exit_code: None,
                output: redact(&format!("cannot start {}: {err}", spec.argv[0])),
                timed_out: false,
            };
        }
    };
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let (done, finished) = mpsc::channel();
    let mut readers = 0;
    if let Some(out) = child.stdout.take() {
        reader(out, buffer.clone(), done.clone());
        readers += 1;
    }
    if let Some(err) = child.stderr.take() {
        reader(err, buffer.clone(), done);
        readers += 1;
    }
    let deadline = Instant::now() + spec.timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                timed_out = true;
                stop(&mut child);
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let closed_by = Instant::now() + grace;
    for _ in 0..readers {
        let left = closed_by.saturating_duration_since(Instant::now());
        if finished.recv_timeout(left).is_err() {
            break; // a reader still held open is left to end on its own
        }
    }
    let bytes = buffer
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Outcome {
        exit_code: if timed_out {
            None
        } else {
            status.and_then(|s| s.code())
        },
        output: redact(&String::from_utf8_lossy(&bytes)),
        timed_out,
    }
}

fn stop(child: &mut std::process::Child) {
    #[cfg(target_os = "linux")]
    if let Ok(pid) = i32::try_from(child.id()) {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::{Pid, getpgrp};
        // The check runs in its own group (process_group(0)), so its pid is its group's id. Never
        // signal group 0, 1 or this runner's own group, whatever id the child reports.
        if pid > 1 && Pid::from_raw(pid) != getpgrp() {
            let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// The broker's runner routes.
pub trait FlowBroker {
    /// The host this runner's token was issued for.
    fn whoami(&self) -> Result<String, BrokerError>;
    /// The next queued check for this host, if any.
    fn claim(&self) -> Result<Option<Value>, BrokerError>;
    fn result(&self, check_id: &str, outcome: &Outcome) -> Result<(), BrokerError>;
    fn refuse(&self, check_id: &str, reason: &str) -> Result<(), BrokerError>;
}

pub struct HttpFlowBroker {
    client: BrokerClient,
    token: String,
}

impl HttpFlowBroker {
    pub fn new(broker_url: &str, token: &str) -> Self {
        Self {
            client: BrokerClient::new(broker_url, Duration::from_secs(30))
                .declaring("host:flow-runner", None),
            token: token.to_owned(),
        }
    }
}

impl FlowBroker for HttpFlowBroker {
    fn whoami(&self) -> Result<String, BrokerError> {
        let answer = self.client.get("/api/flow-runner/whoami", &self.token)?;
        answer["host"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| BrokerError::Invalid("no host in the answer".into()))
    }

    fn claim(&self) -> Result<Option<Value>, BrokerError> {
        let answer = self
            .client
            .post("/api/flow-runner/claim", None, &self.token)?;
        Ok((!answer.is_null()).then_some(answer))
    }

    fn result(&self, check_id: &str, outcome: &Outcome) -> Result<(), BrokerError> {
        self.client.post(
            &format!("/api/flow-runner/checks/{}/result", quote(check_id, "")),
            Some(&json!({
                "exit_code": outcome.exit_code,
                "output": outcome.output,
                "timed_out": outcome.timed_out,
            })),
            &self.token,
        )?;
        Ok(())
    }

    fn refuse(&self, check_id: &str, reason: &str) -> Result<(), BrokerError> {
        self.client.post(
            &format!("/api/flow-runner/checks/{}/refuse", quote(check_id, "")),
            Some(&json!({"reason": reason})),
            &self.token,
        )?;
        Ok(())
    }
}

/// What one claim came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Tick {
    Idle,
    Ran { check_id: String, outcome: Outcome },
    Refused { check_id: String, reason: String },
}

/// Claims one check and runs it, or refuses it when it does not verify.
pub fn tick(
    broker: &dyn FlowBroker,
    host: &str,
    env: &HashMap<String, String>,
) -> Result<Tick, BrokerError> {
    let Some(claim) = broker.claim()? else {
        return Ok(Tick::Idle);
    };
    let check_id = claim["check_id"].as_str().unwrap_or_default().to_owned();
    match verify(&claim, host) {
        Err(reason) => {
            log::warn(format!("refused check {check_id}: {reason}"));
            broker.refuse(&check_id, &reason)?;
            Ok(Tick::Refused { check_id, reason })
        }
        Ok(spec) => {
            log::info(format!(
                "running check {} ({check_id}): {}",
                spec.step_id,
                spec.argv.join(" ")
            ));
            let outcome = run_check(&spec, env);
            broker.result(&check_id, &outcome)?;
            Ok(Tick::Ran { check_id, outcome })
        }
    }
}

#[derive(Debug)]
struct Options {
    broker: String,
    token_file: Option<String>,
    interval: Duration,
    once: bool,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        broker: String::new(),
        token_file: None,
        interval: DEFAULT_INTERVAL,
        once: false,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let mut value = || rest.next().cloned().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--broker" => options.broker = value()?,
            "--token-file" => options.token_file = Some(value()?),
            "--interval" => {
                let secs: u64 = value()?
                    .parse()
                    .map_err(|_| "--interval is whole seconds")?;
                options.interval = Duration::from_secs(secs.clamp(1, 3600));
            }
            "--once" => options.once = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if options.broker.is_empty() {
        return Err("--broker is required".into());
    }
    Ok(options)
}

fn token(options: &Options) -> Result<String, String> {
    let token = match &options.token_file {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read the token file {path}: {e}"))?,
        None => std::env::var(TOKEN_ENV).map_err(|_| {
            format!("set {TOKEN_ENV} or pass --token-file: the runner token is never an argument")
        })?,
    };
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err("the runner token is empty".into());
    }
    Ok(token)
}

/// `duplex flow runner ...`: runs until stopped, or with `--once` until nothing is queued.
pub fn run(args: &[String]) -> Result<(), String> {
    let options = parse(args).map_err(|why| format!("{why}\n\n{USAGE}"))?;
    let broker = HttpFlowBroker::new(&options.broker, &token(&options)?);
    let host = broker.whoami().map_err(|e| e.to_string())?;
    log::info(format!(
        "flow runner {} for host {host} at {}",
        env!("CARGO_PKG_VERSION"),
        options.broker
    ));
    let env: HashMap<String, String> = std::env::vars().filter(|(k, _)| k != TOKEN_ENV).collect();
    loop {
        loop {
            match tick(&broker, &host, &env) {
                Ok(Tick::Idle) => break,
                Ok(_) => {}
                Err(err) if options.once => return Err(err.to_string()),
                Err(err) => {
                    log::warn(err);
                    break;
                }
            }
        }
        if options.once {
            return Ok(());
        }
        std::thread::sleep(options.interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn definition(argv: &[&str], host: &str) -> String {
        json!({
            "name": "ship", "description": "", "schedule": null, "inputs": {},
            "steps": [
                {"id": "fix", "kind": "task", "needs": [], "to": {"name": "w"}, "text": "x", "done_when": "y",
                 "checks": ["tests"], "max_attempts": 3},
                {"id": "tests", "kind": "check", "needs": ["fix"], "of_task": "fix", "host": host,
                 "argv": argv, "cwd": null, "env": ["KEEP"], "timeout": 5},
            ],
        })
        .to_string()
    }

    fn claim(canonical: &str, approved: &str, state: &str, step: &str) -> Value {
        json!({
            "check_id": "c1", "run_id": "r1", "step_id": step, "attempt": 1, "host": "builder",
            "definition": {"id": "d1", "name": "ship", "state": state, "digest": approved,
                           "approved_digest": approved, "canonical": canonical},
        })
    }

    #[test]
    fn a_check_runs_only_from_the_text_the_owner_approved_for_this_host() {
        let text = definition(&["true"], "builder");
        let good = claim(&text, &sha256_hex(&text), "approved", "tests");
        let spec = verify(&good, "builder").unwrap();
        assert_eq!(spec.argv, ["true"]);
        assert_eq!(spec.env, ["KEEP"]);
        assert_eq!(spec.timeout, Duration::from_secs(5));

        let changed = definition(&["rm", "-rf", "/"], "builder");
        let tampered = claim(&changed, &sha256_hex(&text), "approved", "tests");
        assert!(
            verify(&tampered, "builder")
                .unwrap_err()
                .contains("changed after its approval")
        );
        let proposed = claim(&text, &sha256_hex(&text), "proposed", "tests");
        assert!(
            verify(&proposed, "builder")
                .unwrap_err()
                .contains("not approved")
        );
        let mut unapproved = good.clone();
        unapproved["definition"]["approved_digest"] = Value::Null;
        assert!(
            verify(&unapproved, "builder")
                .unwrap_err()
                .contains("no approval")
        );
        let mut relabelled = good.clone();
        relabelled["definition"]["digest"] = json!("0".repeat(64));
        assert!(verify(&relabelled, "builder").is_err());
        assert!(
            verify(&good, "elsewhere")
                .unwrap_err()
                .contains("serves elsewhere")
        );
        let other_host = definition(&["true"], "elsewhere");
        let moved = claim(&other_host, &sha256_hex(&other_host), "approved", "tests");
        assert!(verify(&moved, "builder").is_err());
        let task = claim(&text, &sha256_hex(&text), "approved", "fix");
        assert!(
            verify(&task, "builder")
                .unwrap_err()
                .contains("not a check")
        );
    }

    struct Fake {
        claims: RefCell<Vec<Value>>,
        results: RefCell<Vec<(String, Outcome)>>,
        refusals: RefCell<Vec<(String, String)>>,
    }

    impl FlowBroker for Fake {
        fn whoami(&self) -> Result<String, BrokerError> {
            Ok("builder".into())
        }
        fn claim(&self) -> Result<Option<Value>, BrokerError> {
            Ok(self.claims.borrow_mut().pop())
        }
        fn result(&self, check_id: &str, outcome: &Outcome) -> Result<(), BrokerError> {
            self.results
                .borrow_mut()
                .push((check_id.into(), outcome.clone()));
            Ok(())
        }
        fn refuse(&self, check_id: &str, reason: &str) -> Result<(), BrokerError> {
            self.refusals
                .borrow_mut()
                .push((check_id.into(), reason.into()));
            Ok(())
        }
    }

    #[test]
    fn a_changed_definition_is_refused_to_the_broker_and_nothing_runs() {
        let text = definition(&["touch", "/nonexistent/ran"], "builder");
        let changed = definition(&["touch", "/nonexistent/changed"], "builder");
        let fake = Fake {
            claims: RefCell::new(vec![claim(
                &changed,
                &sha256_hex(&text),
                "approved",
                "tests",
            )]),
            results: RefCell::new(vec![]),
            refusals: RefCell::new(vec![]),
        };
        let ticked = tick(&fake, "builder", &HashMap::new()).unwrap();
        assert!(matches!(ticked, Tick::Refused { .. }));
        assert!(fake.results.borrow().is_empty());
        assert_eq!(fake.refusals.borrow()[0].0, "c1");
        assert_eq!(tick(&fake, "builder", &HashMap::new()).unwrap(), Tick::Idle);
    }

    #[cfg(unix)]
    #[test]
    fn a_check_gets_only_its_named_variables_and_its_exit_code_and_output_go_back() {
        let text = definition(
            &[
                "/bin/sh",
                "-c",
                "echo keep=$KEEP; echo drop=$DROP; echo ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa >&2; exit 3",
            ],
            "builder",
        );
        let fake = Fake {
            claims: RefCell::new(vec![claim(&text, &sha256_hex(&text), "approved", "tests")]),
            results: RefCell::new(vec![]),
            refusals: RefCell::new(vec![]),
        };
        let env = HashMap::from([
            ("KEEP".to_owned(), "yes".to_owned()),
            ("DROP".to_owned(), "secret".to_owned()),
        ]);
        tick(&fake, "builder", &env).unwrap();
        let (id, outcome) = fake.results.borrow()[0].clone();
        assert_eq!(id, "c1");
        assert_eq!(outcome.exit_code, Some(3));
        assert!(!outcome.timed_out);
        assert!(outcome.output.contains("keep=yes"), "{}", outcome.output);
        assert!(outcome.output.contains("drop=\n"), "{}", outcome.output);
        assert!(!outcome.output.contains("ghp_a"), "{}", outcome.output);
    }

    #[cfg(target_os = "linux")]
    #[cfg(unix)]
    #[test]
    fn a_check_past_its_timeout_is_stopped_with_what_it_started() {
        let spec = CheckSpec {
            step_id: "slow".into(),
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo started; sleep 30 & wait".into(),
            ],
            cwd: Some("/".into()),
            env: vec![],
            timeout: Duration::from_secs(1),
        };
        let began = Instant::now();
        let outcome = run_check(&spec, &HashMap::new());
        assert!(began.elapsed() < Duration::from_secs(10));
        assert!(outcome.timed_out && outcome.exit_code.is_none());
        assert!(outcome.output.contains("started"));
        let missing = CheckSpec {
            argv: vec!["/nonexistent/program".into()],
            ..spec
        };
        let outcome = run_check(&missing, &HashMap::new());
        assert!(outcome.exit_code.is_none() && outcome.output.starts_with("cannot start"));
    }

    #[cfg(unix)]
    #[test]
    fn a_process_the_check_leaves_holding_its_output_does_not_hold_the_report() {
        let spec = CheckSpec {
            step_id: "leaves".into(),
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "sleep 4 & echo finished".into(),
            ],
            cwd: None,
            env: vec![],
            timeout: Duration::from_secs(30),
        };
        let began = Instant::now();
        let outcome = run_check_within(&spec, &HashMap::new(), Duration::from_millis(500));
        assert!(
            began.elapsed() < Duration::from_secs(3),
            "{:?}",
            began.elapsed()
        );
        assert_eq!(outcome.exit_code, Some(0));
        assert!(outcome.output.contains("finished"), "{}", outcome.output);
    }

    #[test]
    fn the_output_kept_is_its_end() {
        let buffer = Mutex::new(Vec::new());
        keep_tail(&buffer, &vec![b'a'; OUTPUT_KEEP]);
        keep_tail(&buffer, b"end");
        let kept = buffer.into_inner().unwrap();
        assert_eq!(kept.len(), OUTPUT_KEEP);
        assert!(kept.ends_with(b"aend"));
    }

    #[test]
    fn the_runner_takes_its_token_from_the_environment_or_a_file_never_an_argument() {
        assert!(parse(&["--token".into(), "x".into()]).is_err());
        assert!(parse(&[]).unwrap_err().contains("--broker"));
        let options = parse(&[
            "--broker".into(),
            "http://b".into(),
            "--interval".into(),
            "0".into(),
            "--once".into(),
        ])
        .unwrap();
        assert!(options.once && options.interval == Duration::from_secs(1));
    }
}
