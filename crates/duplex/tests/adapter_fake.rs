//! The adapter against a recording broker double that runs in every test run: what each claim
//! carries, what a delivery it cannot do ends as, and how a Codex task is woken.

mod common;

use duplex_adapter::adapter::Adapter;
use duplex_adapter::config::AdapterConfig;
#[cfg(target_os = "linux")]
use duplex_adapter::identity::GuiConversation;
use duplex_adapter::identity::{
    CodexTask, Host, Participant, PullSession, Runtime, SessionIdentity,
};
use duplex_adapter::runtime::{Clause, Evidence, Exit, Verdict, tell_unbound};
use duplex_adapter::watch::{Event, Source, Turn, TurnState};
use duplex_proto::wake::{NOTICE_LINE, wake_line};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const UNBOUND: &str = "/api/adapter/unbound";
const TITLE: &str = "/api/adapter/title";
const REGISTER: &str = "/api/adapter/register";

/// What the double saw and what it will answer to the next claims.
#[derive(Default)]
struct Seen {
    requests: Vec<(String, Value)>,
    /// Each request's `estate-*` header lines, lowercased, by path.
    declared: Vec<(String, Vec<String>)>,
    claims: VecDeque<Value>,
    /// The answer to a runtime report; None answers 404, as a broker before the route.
    runtime: Option<Value>,
    /// The answer to `GET /api/adapter/binding`.
    binding: Value,
    /// Whether `POST /api/adapter/unbound` answers 404, as a broker before the route.
    refuse_unbound: bool,
    /// Whether a runtime report answers 500, as a broker that is down.
    fail_runtime: bool,
    /// A clause whose runtime report answers 422, as a broker that will never take it.
    refused_clause: Option<String>,
    /// The status a title change answers instead of taking the title, if any.
    title_status: Option<u16>,
    /// The title a title change answers with, in place of the one sent.
    title_echo: Option<String>,
    /// A title registration refuses with 422; while set, a registration it takes keeps the
    /// title sent.
    refused_register_title: Option<String>,
}

struct Broker {
    url: String,
    seen: Arc<Mutex<Seen>>,
}

impl Broker {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Seen::default()));
        let shared = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut length = 0usize;
                let mut declared = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let line = line.trim_end().to_ascii_lowercase();
                    if let Some(v) = line.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                    if line.starts_with("estate-") {
                        declared.push(line);
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let mut state = shared.lock().unwrap();
                state.requests.push((path.clone(), body.clone()));
                state.declared.push((path.clone(), declared));
                let (status, reply) = match path.as_str() {
                    REGISTER if state.refused_register_title.is_some() => {
                        if body["title"] == state.refused_register_title.as_deref().unwrap() {
                            (
                                422,
                                json!({"detail": "a session title cannot be an active session's id"}),
                            )
                        } else {
                            let binding = json!({"id": "b1", "title": body["title"]});
                            (
                                201,
                                json!({"token": "t-1", "binding": binding, "owner_name": "Sam"}),
                            )
                        }
                    }
                    REGISTER => (
                        201,
                        json!({"token": "t-1", "binding": {"id": "b1", "title": "Builder"}, "owner_name": "Sam"}),
                    ),
                    "/api/adapter/claim" => {
                        (200, state.claims.pop_front().unwrap_or_else(|| json!({})))
                    }
                    "/api/adapter/limits" => (201, json!({"id": "b1:r1:200", "state": "armed"})),
                    "/api/adapter/binding" => (200, state.binding.clone()),
                    UNBOUND if state.refuse_unbound => (404, json!({"detail": "Not Found"})),
                    "/api/adapter/runtime" if state.fail_runtime => {
                        (500, json!({"detail": "the broker is down"}))
                    }
                    "/api/adapter/runtime"
                        if state
                            .refused_clause
                            .as_deref()
                            .is_some_and(|clause| body["clause"] == clause) =>
                    {
                        (422, json!({"detail": "a verdict it will not take"}))
                    }
                    "/api/adapter/runtime" => state.runtime.clone().map_or_else(
                        || (404, json!({"detail": "Not Found"})),
                        |answer| (200, answer),
                    ),
                    TITLE => state.title_status.map_or_else(
                        || {
                            let title = state
                                .title_echo
                                .clone()
                                .map_or_else(|| body["title"].clone(), Value::from);
                            let binding = json!({"id": "b1", "title": title});
                            (200, json!({"binding": binding, "shared_with": []}))
                        },
                        |status| (status, json!({"detail": "not this title"})),
                    ),
                    _ => (200, json!({})),
                };
                let reply = reply.to_string();
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        Self { url, seen }
    }

    fn bodies(&self, path: &str) -> Vec<Value> {
        let state = self.seen.lock().unwrap();
        state
            .requests
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, b)| b.clone())
            .collect()
    }

    fn declared(&self, path: &str) -> Vec<Vec<String>> {
        let state = self.seen.lock().unwrap();
        state
            .declared
            .iter()
            .filter(|(p, _)| p == path)
            .map(|(_, d)| d.clone())
            .collect()
    }

    fn will_claim(&self, answer: Value) {
        self.seen.lock().unwrap().claims.push_back(answer);
    }

    fn will_answer_binding(&self, answer: Value) {
        self.seen.lock().unwrap().binding = answer;
    }

    fn will_answer_runtime(&self, answer: Value) {
        self.seen.lock().unwrap().runtime = Some(answer);
    }

    fn runtime_is_down(&self, down: bool) {
        self.seen.lock().unwrap().fail_runtime = down;
    }

    fn refuses_for_good(&self, clause: &str) {
        self.seen.lock().unwrap().refused_clause = Some(clause.to_owned());
    }

    /// A title change answers `status`, or takes the title with None.
    fn will_answer_title(&self, status: Option<u16>) {
        self.seen.lock().unwrap().title_status = status;
    }

    /// A title change is taken but answered with `title`, a broker copy in another form.
    fn will_refuse_registering(&self, title: &str) {
        self.seen.lock().unwrap().refused_register_title = Some(title.to_owned());
    }

    fn will_echo_title(&self, title: &str) {
        self.seen.lock().unwrap().title_echo = Some(title.to_owned());
    }
}

/// A session reader that answers the turns it is given, the last one for good.
#[derive(Clone)]
struct Turns(Arc<Mutex<VecDeque<Turn>>>);

impl Turns {
    fn of(turns: &[Turn]) -> Self {
        Self(Arc::new(Mutex::new(turns.iter().copied().collect())))
    }

    fn next(&self) -> Turn {
        let mut turns = self.0.lock().unwrap();
        if turns.len() > 1 {
            turns.pop_front().unwrap()
        } else {
            turns.front().copied().unwrap_or(Turn::UNKNOWN)
        }
    }
}

impl Source for Turns {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        (self.next(), Vec::new())
    }

    fn peek_turn(&mut self) -> Turn {
        self.next()
    }
}

/// A session reader that sample by sample says what the transcript showed.
struct Watched(VecDeque<Vec<Event>>);

impl Source for Watched {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        (
            Turn::of(TurnState::Idle),
            self.0.pop_front().unwrap_or_default(),
        )
    }

    fn peek_turn(&mut self) -> Turn {
        Turn::of(TurnState::Idle)
    }
}

/// A session reader that holds the start-check verdicts for the registration and the run-check
/// verdicts for the first watch, each given out once.
struct Verdicts {
    start: Vec<(Clause, Verdict)>,
    run: Vec<(Clause, Verdict)>,
}

impl Source for Verdicts {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        (Turn::of(TurnState::Idle), Vec::new())
    }

    fn peek_turn(&mut self) -> Turn {
        Turn::of(TurnState::Idle)
    }

    fn start_contract(&mut self) -> Vec<(Clause, Verdict)> {
        std::mem::take(&mut self.start)
    }

    fn contract(&mut self) -> Vec<(Clause, Verdict)> {
        std::mem::take(&mut self.run)
    }
}

fn breach(what: &'static str) -> Verdict {
    Verdict::Breach(Evidence::new(what, None, ""))
}

fn claude() -> Participant {
    let env = HashMap::from([
        ("CLAUDE_CODE_SESSION_ID".to_owned(), "s-1".to_owned()),
        (
            "CLAUDE_CODE_MESSAGING_SOCKET".to_owned(),
            "/tmp/none.sock".to_owned(),
        ),
        ("CLAUDE_CODE_MESSAGING_TOKEN".to_owned(), "inbox".to_owned()),
    ]);
    Participant::Claude(SessionIdentity::from_env(&env).expect("a session"))
}

/// The adapter on `broker`, its wake recorded instead of sent.
fn adapter(broker: &Broker, turns: &Turns) -> (Adapter, Arc<Mutex<Vec<String>>>) {
    adapter_reading(broker, Box::new(turns.clone()))
}

fn adapter_reading(broker: &Broker, source: Box<dyn Source>) -> (Adapter, Arc<Mutex<Vec<String>>>) {
    let config = AdapterConfig {
        broker_url: broker.url.clone(),
        enrollment_token: "enroll".to_owned(),
        poll_seconds: 0.1,
        token_dir: None,
    };
    let woken = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&woken);
    let adapter = Adapter::with_parts(
        config,
        claude(),
        std::env::temp_dir(),
        source,
        Box::new(move |text| {
            record.lock().unwrap().push(text.to_owned());
            Ok(Exit::clean())
        }),
    );
    adapter.register().expect("registered");
    (adapter, woken)
}

fn turn_of(claim: &Value) -> (String, Option<String>, u64) {
    let turn = &claim["turn"];
    (
        turn["state"].as_str().unwrap().to_owned(),
        turn["waiting_for"].as_str().map(str::to_owned),
        turn["seq"].as_u64().unwrap(),
    )
}

fn delivery(mode: &str) -> Value {
    json!({
        "delivery": {"id": "d1"},
        "message": {"id": "m1", "mode": mode, "text": "never in the wake"},
        "conversation": {"kind": "direct"},
    })
}

const CLAIM: &str = "/api/adapter/claim";
const STATE: &str = "/api/adapter/deliveries/d1/state";

#[cfg(target_os = "linux")]
#[test]
fn gui_registration_claims_only_during_receive_and_never_wakes() {
    let broker = Broker::start();
    let config = AdapterConfig {
        broker_url: broker.url.clone(),
        enrollment_token: "enroll".into(),
        poll_seconds: 0.1,
        token_dir: None,
    };
    let adapter = Adapter::with_parts(
        config,
        Participant::Gui(GuiConversation {
            id: "0063b1c0-7632-447f-aacf-6cdd6fa58a39".into(),
            workspace: "/workspace".into(),
        }),
        std::env::temp_dir(),
        Box::new(Turns::of(&[Turn::UNKNOWN])),
        Box::new(|_| panic!("a GUI conversation has no unattended wake")),
    );
    adapter.register().unwrap();
    assert!(broker.bodies(CLAIM).is_empty());
    let registered = broker.bodies(REGISTER);
    assert_eq!(registered[0]["provider"], "antigravity");
    assert_eq!(registered[0]["capabilities"]["delivery"], "on_demand");
    assert!(registered[0]["capabilities"].get("rewake").is_none());
    broker.will_claim(delivery("auto"));
    let received = adapter.receive_on_demand(None, None).unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(broker.bodies(CLAIM)[0]["pull"], true);
    assert_eq!(broker.bodies(STATE).last().unwrap()["state"], "consumed");
}

#[test]
fn a_pull_session_registers_as_its_runtime_and_is_never_claimed_for_or_woken_by_the_poll() {
    for runtime in [
        Runtime::Grok,
        Runtime::Gemini,
        Runtime::Cursor,
        Runtime::Devin,
    ] {
        let broker = Broker::start();
        let config = AdapterConfig {
            broker_url: broker.url.clone(),
            enrollment_token: "enroll".into(),
            poll_seconds: 0.1,
            token_dir: None,
        };
        let adapter = Adapter::with_parts(
            config,
            Participant::Pull(PullSession {
                runtime,
                session_id: "3d282896-7751-42a7-905c-d391c95af9d3".into(),
                title_text: String::new(),
                cwd: "/work/site".into(),
                from_env: runtime == Runtime::Grok,
                runtime_home: std::env::temp_dir(),
            }),
            std::env::temp_dir(),
            Box::new(Turns::of(&[Turn::UNKNOWN])),
            Box::new(|_| panic!("a pull session has no wake")),
        );
        adapter.register().unwrap();
        let registered = broker.bodies(REGISTER);
        assert_eq!(registered[0]["provider"], runtime.name());
        assert_eq!(
            registered[0]["native_id"],
            "3d282896-7751-42a7-905c-d391c95af9d3"
        );
        assert_eq!(registered[0]["capabilities"]["delivery"], "on_demand");
        assert_eq!(registered[0]["capabilities"]["send_modes"], json!(["auto"]));
        assert!(registered[0]["capabilities"].get("rewake").is_none());
        broker.will_claim(delivery("auto"));
        assert!(!adapter.poll_once().unwrap(), "{}", runtime.name());
        assert!(broker.bodies(CLAIM).is_empty(), "{}", runtime.name());
        let received = adapter.receive_on_demand(None, None).unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(broker.bodies(CLAIM)[0]["pull"], true);
        assert_eq!(broker.bodies(STATE).last().unwrap()["state"], "consumed");
    }
}

#[test]
fn every_claim_carries_the_turn_read_just_before_it_numbered_in_order_and_from_one_after_a_registration()
 {
    let broker = Broker::start();
    let turns = Turns::of(&[
        Turn::of(TurnState::Busy),
        Turn::of(TurnState::Idle),
        Turn::waiting("permission_prompt"),
    ]);
    let (adapter, _) = adapter(&broker, &turns);
    let registration = broker.bodies(REGISTER);
    assert_eq!(registration[0]["capabilities"]["rewake"], "verified");
    assert!(registration[0]["capabilities"].get("delivery").is_none());
    for _ in 0..3 {
        assert!(!adapter.poll_once().unwrap());
    }
    let sent: Vec<_> = broker.bodies(CLAIM).iter().map(turn_of).collect();
    assert_eq!(
        sent,
        [
            ("busy".to_owned(), None, 1),
            ("idle".to_owned(), None, 2),
            (
                "waiting".to_owned(),
                Some("permission_prompt".to_owned()),
                3
            ),
        ]
    );

    // The broker starts its count again when the session registers, and so does the adapter.
    adapter.register().unwrap();
    assert!(!adapter.poll_once().unwrap());
    let again = broker.bodies(CLAIM);
    assert_eq!(turn_of(&again[3]).2, 1);
}

#[test]
fn a_mode_the_session_never_declared_fails_the_delivery_naming_what_it_supports() {
    let broker = Broker::start();
    let (adapter, woken) = adapter(&broker, &Turns::of(&[Turn::of(TurnState::Busy)]));
    broker.will_claim(delivery("restart"));
    assert!(adapter.poll_once().unwrap());
    let failed = broker.bodies(STATE);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["state"], "failed");
    assert_eq!(
        failed[0]["reason"],
        "restart is not supported by \"Builder\" (supports: auto, queue, steer)"
    );
    assert!(woken.lock().unwrap().is_empty(), "nothing was woken");
}

#[test]
fn a_steer_into_a_session_with_no_running_turn_fails_the_delivery() {
    let broker = Broker::start();
    let (adapter, woken) = adapter(&broker, &Turns::of(&[Turn::of(TurnState::Idle)]));
    broker.will_claim(delivery("steer"));
    assert!(adapter.poll_once().unwrap());
    let failed = broker.bodies(STATE);
    assert_eq!(failed[0]["state"], "failed");
    assert_eq!(
        failed[0]["reason"],
        "\"Builder\" has no running turn (supports: auto, queue, steer)"
    );
    assert!(woken.lock().unwrap().is_empty());
}

#[test]
fn a_mode_it_takes_wakes_the_session_with_the_fixed_line_and_never_the_text() {
    let broker = Broker::start();
    let (adapter, woken) = adapter(&broker, &Turns::of(&[Turn::of(TurnState::Busy)]));
    broker.will_claim(delivery("steer"));
    assert!(adapter.poll_once().unwrap());
    assert!(
        broker.bodies(STATE).is_empty(),
        "a Claude wake is unconfirmed until the read"
    );
    let lines = woken.lock().unwrap();
    assert_eq!(*lines, [wake_line("s-1", "m1", "direct")]);
    assert!(!lines[0].contains("never in the wake"));
}

#[test]
fn a_limit_failure_is_reported_once_per_run_and_skipped_when_the_session_answers() {
    let failure = || {
        Event::Limit(duplex_adapter::watch::Limit {
            run_id: "r1".to_owned(),
            source: "claude-transcript",
            matched: "You've hit your session limit".to_owned(),
            failed_at: 100.0,
            reset_at: 200.0,
        })
    };
    let broker = Broker::start();
    let source = Watched(VecDeque::from([
        vec![failure()],
        vec![failure()],
        vec![Event::Answered],
    ]));
    let (adapter, _) = adapter_reading(&broker, Box::new(source));

    adapter.watch_once();
    adapter.watch_once(); // the same run seen again
    let reports = broker.bodies("/api/adapter/limits");
    assert_eq!(reports.len(), 1, "one report for one run");
    assert_eq!(
        reports[0],
        json!({"run_id": "r1", "source": "claude-transcript", "matched": "You've hit your session limit",
               "failed_at": 100.0, "reset_at": 200.0})
    );
    assert!(
        broker
            .bodies("/api/adapter/limits/b1:r1:200/skip")
            .is_empty()
    );

    adapter.watch_once(); // a new turn of the session answered it
    assert_eq!(
        broker.bodies("/api/adapter/limits/b1:r1:200/skip"),
        [json!({"reason": "answered"})]
    );
    assert_eq!(broker.bodies("/api/adapter/limits").len(), 1);
}

/// A `codex` that records its arguments in `woke.txt` beside it and exits 0.
fn fake_codex(dir: &Path) -> PathBuf {
    let (name, body) = if cfg!(windows) {
        (
            "fake-codex.cmd",
            "@echo off\r\necho %* > \"%~dp0woke.txt\"\r\nexit /b 0\r\n",
        )
    } else {
        (
            "fake-codex",
            "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/woke.txt\"\n",
        )
    };
    let path = dir.join(name);
    common::write_executable(&path, body);
    path
}

#[test]
fn a_codex_task_is_woken_with_codex_queue_resume_for_its_thread() {
    let dir = std::env::temp_dir().join(format!("duplex-codex-wake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let task = CodexTask {
        thread_id: "t-9".to_owned(),
        title_text: "Task".to_owned(),
        cwd: dir.display().to_string(),
        codex_argv: vec![fake_codex(&dir).display().to_string()],
    };
    let line = wake_line("t-9", "m1", "direct");
    Participant::Codex(task).wake(&line).unwrap();
    let recorded = std::fs::read_to_string(dir.join("woke.txt")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    for part in [
        "queue",
        "--thread",
        "t-9",
        "--message",
        "--resume",
        "bridge_receive",
    ] {
        assert!(recorded.contains(part), "{part} missing from {recorded}");
    }
}

/// A Codex adapter on `broker` whose every wake ends as `exit` and `stderr`, counting wakes.
/// The binary named does not exist, so registration probes nothing and finds no version.
fn codex_adapter(broker: &Broker, exit: i32, stderr: &'static str) -> (Adapter, Arc<Mutex<usize>>) {
    let config = AdapterConfig {
        broker_url: broker.url.clone(),
        enrollment_token: "enroll".to_owned(),
        poll_seconds: 0.1,
        token_dir: None,
    };
    let task = CodexTask {
        thread_id: "t-9".to_owned(),
        title_text: "Task".to_owned(),
        cwd: "/work".to_owned(),
        codex_argv: vec!["duplex-test-no-such-codex".to_owned()],
    };
    let wakes = Arc::new(Mutex::new(0));
    let count = Arc::clone(&wakes);
    let mut adapter = Adapter::with_parts(
        config,
        Participant::Codex(task),
        std::env::temp_dir(),
        Box::new(Turns::of(&[Turn::of(TurnState::Idle)])),
        Box::new(move |_| {
            *count.lock().unwrap() += 1;
            Ok(Exit {
                code: Some(exit),
                stderr: stderr.to_owned(),
            })
        }),
    );
    adapter.wake_retry = std::time::Duration::ZERO;
    adapter.register().expect("registered");
    (adapter, wakes)
}

const REFUSED: &str = "error: unexpected argument '--resume' found\n\nUsage: codex queue [OPTIONS] --thread <THREAD> --message <TEXT>\n";

#[test]
fn a_breached_wake_requeues_instead_of_failing() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"requeued": true}));
    let (adapter, wakes) = codex_adapter(&broker, 2, REFUSED);
    broker.will_claim(delivery("auto"));
    assert!(
        !adapter.poll_once().unwrap(),
        "a requeued delivery is not claimed again at once"
    );
    assert!(broker.bodies(STATE).is_empty(), "never ended failed");
    let reports = broker.bodies("/api/adapter/runtime");
    assert_eq!(reports.len(), 2, "the wake exercised both queue clauses");
    let of = |clause: &str| reports.iter().find(|r| r["clause"] == clause).unwrap();
    let flags = of("codex.queue.flags");
    assert_eq!(flags["verdict"], "breach");
    assert_eq!(flags["delivery_id"], "d1");
    assert_eq!(flags["evidence"]["exit"], 2);
    assert!(
        flags["evidence"]["text"]
            .as_str()
            .unwrap()
            .starts_with("error: unexpected argument '--resume' found")
    );
    let stderr = of("codex.queue.stderr");
    assert_eq!(
        stderr["verdict"], "pass",
        "the refusal is the stderr reading"
    );
    assert!(stderr.get("delivery_id").is_none());
    assert_eq!(*wakes.lock().unwrap(), 1, "a breach is not tried again");
    assert!(adapter.status()["runtime_contract"]["codex"]["warning"].is_string());
}

#[test]
fn a_broker_without_the_runtime_route_gets_the_delivery_failed_as_before() {
    let broker = Broker::start();
    let (adapter, _) = codex_adapter(&broker, 2, REFUSED);
    broker.will_claim(delivery("auto"));
    assert!(adapter.poll_once().unwrap());
    let failed = broker.bodies(STATE);
    assert_eq!(failed[0]["state"], "failed");
    assert!(
        failed[0]["reason"]
            .as_str()
            .unwrap()
            .starts_with("wake failed: codex queue refused an argument the wake passes (exit 2)"),
        "{}",
        failed[0]["reason"]
    );
    // The 404 is remembered: the next breach is not sent to a broker without the route.
    broker.will_claim(delivery("auto"));
    adapter.poll_once().unwrap();
    assert_eq!(broker.bodies("/api/adapter/runtime").len(), 1);
}

#[test]
fn a_fault_is_reported_tried_again_and_ends_the_delivery_failed() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"requeued": true}));
    let (adapter, wakes) = codex_adapter(&broker, 1, "Error: thread t-9 not found");
    broker.will_claim(delivery("auto"));
    assert!(adapter.poll_once().unwrap());
    assert_eq!(*wakes.lock().unwrap(), 2);
    let reports = broker.bodies("/api/adapter/runtime");
    assert_eq!(reports.len(), 2, "each sighting is reported");
    assert!(
        reports
            .iter()
            .all(|r| r["verdict"] == "fault" && r.get("delivery_id").is_none())
    );
    assert_eq!(broker.bodies(STATE)[0]["state"], "failed");
}

fn client(broker: &Broker) -> duplex_proto::BrokerClient {
    duplex_proto::BrokerClient::new(&broker.url, std::time::Duration::from_secs(5))
}

fn vars(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn a_claude_host_without_its_inbox_reports_an_unbound_breach() {
    let env = vars(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "s-1")]);
    let host = Host::detect(&env, Some("claude.exe"));
    assert_eq!(host, Host::Claude);
    let broker = Broker::start();
    assert!(tell_unbound(
        &client(&broker),
        "enroll",
        host,
        &env,
        &|| "2.1.330".to_owned()
    ));
    assert_eq!(
        broker.bodies(UNBOUND),
        [json!({
            "provider": "claude",
            "runtime_version": "2.1.330",
            "adapter_version": env!("CARGO_PKG_VERSION"),
            "clause": "claude.inbox.accepts",
            "verdict": "breach",
            "evidence": {
                "observed": "Claude Code gave the server no usable inbox",
                "exit": null,
                "text": "missing: CLAUDE_CODE_MESSAGING_SOCKET, CLAUDE_CODE_MESSAGING_TOKEN",
            },
        })]
    );

    // A broker before the route answers 404: the report is dropped and nothing fails.
    let older = Broker::start();
    older.seen.lock().unwrap().refuse_unbound = true;
    assert!(!tell_unbound(
        &client(&older),
        "enroll",
        host,
        &env,
        &|| "2.1.330".to_owned()
    ));
    assert_eq!(older.bodies(UNBOUND).len(), 1);

    // A Claude host with its whole inbox binds instead, and reports nothing here.
    let whole = vars(&[
        ("CLAUDECODE", "1"),
        ("CLAUDE_CODE_SESSION_ID", "s-1"),
        ("CLAUDE_CODE_MESSAGING_SOCKET", "/tmp/x.sock"),
        ("CLAUDE_CODE_MESSAGING_TOKEN", "t"),
    ]);
    let bound = Broker::start();
    assert!(!tell_unbound(
        &client(&bound),
        "enroll",
        host,
        &whole,
        &|| "2.1.330".to_owned()
    ));
    assert!(bound.bodies(UNBOUND).is_empty());
}

#[test]
fn each_session_declares_its_client_and_its_own_id_on_every_call() {
    let broker = Broker::start();
    let (claude, _) = adapter(&broker, &Turns::of(&[Turn::of(TurnState::Idle)]));
    assert!(claude.listen("s-1", "b1").is_err());
    claude.poll_once().unwrap();
    let claude_says = ["estate-client: claude", "estate-orch: s-1"];
    assert_eq!(broker.declared(REGISTER), [claude_says]);
    assert_eq!(broker.declared(CLAIM), [claude_says]);

    let other = Broker::start();
    let _codex = codex_adapter(&other, 0, "");
    assert_eq!(
        other.declared(REGISTER),
        [["estate-client: codex", "estate-orch: t-9"]]
    );
}

#[test]
fn a_codex_parent_wins_over_an_inherited_claude_mark() {
    // A Codex process started from a Claude session inherits CLAUDECODE and the session's
    // variables; its MCP server serves Codex (the estate's Codex-first rule).
    let env = vars(&[("CLAUDECODE", "1"), ("CLAUDE_CODE_SESSION_ID", "s-1")]);
    assert_eq!(Host::detect(&env, Some("codex")), Host::Codex);
    assert_eq!(Host::detect(&env, Some("claude")), Host::Claude);
}

#[test]
fn an_unidentified_host_reports_nothing() {
    // Claude's inbox variables without Claude Code's own mark, under a parent that is not
    // Codex: neither host is inferred from the other's absence.
    let env = vars(&[("CLAUDE_CODE_SESSION_ID", "s-1")]);
    let host = Host::detect(&env, Some("node.exe"));
    assert_eq!(host, Host::Unknown);
    assert_eq!(Host::detect(&HashMap::new(), None), Host::Unknown);
    assert_eq!(
        Host::detect(&HashMap::new(), Some("codex.exe")),
        Host::Codex
    );
    let broker = Broker::start();
    let never = || -> String { panic!("an unidentified host looks nothing up") };
    assert!(!tell_unbound(
        &client(&broker),
        "enroll",
        host,
        &env,
        &never
    ));
    assert!(!tell_unbound(
        &client(&broker),
        "enroll",
        Host::Codex,
        &env,
        &never
    ));
    assert!(broker.seen.lock().unwrap().requests.is_empty());
}

#[test]
fn the_registration_carries_start_check_results_only() {
    let broker = Broker::start();
    let source = Verdicts {
        start: vec![
            (Clause::ClaudeTranscriptTurnEnd, breach("no turn mark")),
            (
                Clause::ClaudeTranscriptLimit,
                breach("never judged at start"),
            ),
        ],
        run: Vec::new(),
    };
    let (_adapter, _) = adapter_reading(&broker, Box::new(source));
    let registered = broker.bodies("/api/adapter/register");
    let contract = &registered[0]["adapter"]["contract"];
    assert_eq!(contract["claude.transcript.turn_end"]["verdict"], "breach");
    assert_eq!(
        contract["claude.transcript.limit"]["verdict"], "unchecked",
        "a clause with no start check carries no start result: {contract}"
    );
    assert!(
        broker.bodies("/api/adapter/runtime").is_empty(),
        "a start result is not a run-time report"
    );
}

#[test]
fn a_run_time_report_carries_only_a_clause_with_a_run_check() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    let source = Verdicts {
        start: Vec::new(),
        run: vec![
            (
                Clause::ClaudeTranscriptLimit,
                breach("checked only at start"),
            ),
            (Clause::ClaudeRecordStatus, breach("a status")),
        ],
    };
    let (adapter, _) = adapter_reading(&broker, Box::new(source));
    adapter.watch_once();
    let reports = broker.bodies("/api/adapter/runtime");
    let clauses: Vec<&str> = reports
        .iter()
        .map(|r| r["clause"].as_str().unwrap())
        .collect();
    assert_eq!(clauses, ["claude.record.status"], "{reports:?}");
}

#[test]
fn the_status_shows_the_broker_s_breaches_and_tolerates_an_older_broker() {
    let broker = Broker::start();
    let (adapter, _) = codex_adapter(&broker, 0, "");
    broker.will_answer_binding(json!({"adapter_behind": false}));
    let mut older = adapter.status();
    adapter.standing(&mut older);
    let codex = &older["runtime_contract"]["codex"];
    assert_eq!(
        codex["open_breaches"],
        "unknown: the broker does not report them"
    );
    assert!(codex.get("warning").is_none(), "{codex}");
    assert_eq!(older["adapter_behind"], false);
    assert_eq!(
        older["runtime_hold"], "unknown: the broker does not report it",
        "a broker with no runtime_hold has not said it holds nothing"
    );

    broker.will_answer_binding(json!({"adapter_behind": false, "runtime_hold": null, "runtime_breaches": [
        {"id": "r1", "runtime": "codex", "runtime_version": "0.173.0", "clause": "codex.queue.stderr",
         "check": "run", "state": "open", "transitions": 1, "reporters": ["b9"], "fixed_in": null, "count": 3}
    ]}));
    let mut status = adapter.status();
    adapter.standing(&mut status);
    let codex = &status["runtime_contract"]["codex"];
    assert_eq!(codex["open_breaches"][0]["id"], "r1");
    assert_eq!(codex["open_breaches"][0]["check"], "run");
    assert_eq!(codex["standing"], "contract breached");
    assert!(
        codex["warning"]
            .as_str()
            .unwrap()
            .contains("codex.queue.stderr"),
        "{codex}"
    );
    assert!(status["runtime_hold"].is_null(), "{status}");
}

/// The status with what the double last answered to the binding read.
fn standing_of(adapter: &Adapter) -> Value {
    let mut status = adapter.status();
    adapter.standing(&mut status);
    status
}

#[test]
fn a_fixed_breach_stands_only_for_an_adapter_older_than_the_fix() {
    let broker = Broker::start();
    let (adapter, _) = codex_adapter(&broker, 0, "");
    let fixed = |fixed_in: &str, state: &str| {
        json!({"id": "r1", "runtime": "codex", "runtime_version": "0.173.0",
               "clause": "codex.queue.flags", "check": "start", "state": state,
               "transitions": 2, "reporters": ["b9"], "fixed_in": fixed_in, "closed_by": null})
    };
    // Fixed in an adapter this one is at or past: listed, warning nothing.
    broker.will_answer_binding(
        json!({"runtime_hold": null, "runtime_breaches": [fixed("0.1.0", "fixed")]}),
    );
    let status = standing_of(&adapter);
    let codex = &status["runtime_contract"]["codex"];
    assert_eq!(codex["open_breaches"], json!([]), "{codex}");
    assert_eq!(codex["fixed_breaches"][0]["id"], "r1");
    assert!(codex.get("warning").is_none(), "{codex}");
    assert_ne!(codex["standing"], "contract breached", "{codex}");

    // Fixed in a newer adapter: this one is below the floor and still breached.
    broker.will_answer_binding(
        json!({"runtime_hold": null, "runtime_breaches": [fixed("99.0.0", "fixed")]}),
    );
    let status = standing_of(&adapter);
    let codex = &status["runtime_contract"]["codex"];
    assert_eq!(codex["open_breaches"][0]["id"], "r1", "{codex}");
    assert_eq!(codex["standing"], "contract breached");
    assert!(
        codex["warning"]
            .as_str()
            .unwrap()
            .contains("codex.queue.flags, fixed in adapter 99.0.0"),
        "{codex}"
    );

    // A broker before the states shows the fix on an open breach the same way.
    broker.will_answer_binding(json!({"runtime_breaches": [fixed("0.1.0", "open")]}));
    let status = standing_of(&adapter);
    assert_eq!(
        status["runtime_contract"]["codex"]["open_breaches"],
        json!([])
    );

    // A closed breach is never one.
    broker.will_answer_binding(
        json!({"runtime_hold": null, "runtime_breaches": [fixed("99.0.0", "closed")]}),
    );
    let status = standing_of(&adapter);
    let codex = &status["runtime_contract"]["codex"];
    assert_eq!(codex["open_breaches"], json!([]), "{codex}");
    assert_eq!(codex["fixed_breaches"], json!([]), "{codex}");
}

#[test]
fn the_status_names_what_holds_the_session() {
    let broker = Broker::start();
    let (adapter, _) = codex_adapter(&broker, 0, "");
    broker.will_answer_binding(json!({"runtime_breaches": [], "runtime_hold": {
        "kind": "floor", "floor_id": "f1", "clause": "codex.queue.flags", "min_adapter": "99.0.0"}}));
    let status = standing_of(&adapter);
    let hold = &status["runtime_hold"];
    assert_eq!(hold["floor_id"], "f1");
    assert_eq!(hold["min_adapter"], "99.0.0");
    assert!(
        hold["reason"]
            .as_str()
            .unwrap()
            .contains("older than 99.0.0"),
        "{hold}"
    );

    broker.will_answer_binding(json!({"runtime_breaches": [], "runtime_hold": {
        "kind": "breach", "breach_id": "r1", "clause": "codex.queue.flags"}}));
    let status = standing_of(&adapter);
    let hold = &status["runtime_hold"];
    assert_eq!(hold["breach_id"], "r1");
    assert!(
        hold["reason"]
            .as_str()
            .unwrap()
            .contains("messages wait queued"),
        "{hold}"
    );
}

fn reports_of(broker: &Broker, clause: &str) -> Vec<Value> {
    broker
        .bodies("/api/adapter/runtime")
        .into_iter()
        .filter(|r| r["clause"] == clause)
        .collect()
}

#[test]
fn a_successful_codex_wake_passes_both_queue_clauses_and_a_repeat_says_nothing() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    let (adapter, _) = codex_adapter(&broker, 0, "");
    for id in 1..=2 {
        broker.will_claim(delivery_n(id));
    }
    assert!(adapter.poll_once().unwrap());
    assert!(adapter.poll_once().unwrap());
    for clause in ["codex.queue.flags", "codex.queue.stderr"] {
        let sent = reports_of(&broker, clause);
        assert_eq!(sent.len(), 1, "{clause}: a repeated pass is not sent again");
        assert_eq!(sent[0]["verdict"], "pass", "{clause}");
    }
}

#[test]
fn a_wake_the_codex_queue_fails_another_way_is_a_stderr_fault_and_no_flags_report() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    let (adapter, _) = codex_adapter(&broker, 1, "Error: thread t-9 not found");
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    assert!(reports_of(&broker, "codex.queue.flags").is_empty());
    assert!(
        reports_of(&broker, "codex.queue.stderr")
            .iter()
            .all(|r| r["verdict"] == "fault")
    );
}

#[test]
fn a_verdict_the_broker_did_not_accept_stays_queued_and_goes_with_the_next_sample() {
    let broker = Broker::start();
    broker.runtime_is_down(true);
    let source = Verdicts {
        start: Vec::new(),
        run: vec![(Clause::ClaudeRecordStatus, breach("a status"))],
    };
    let (adapter, _) = adapter_reading(&broker, Box::new(source));
    adapter.watch_once();
    assert_eq!(broker.bodies("/api/adapter/runtime").len(), 1, "tried");
    assert_eq!(adapter.status()["runtime_unsent"], 1);
    // The reader gives each verdict once: the second sample has nothing new, and still sends it.
    broker.runtime_is_down(false);
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    adapter.watch_once();
    let sent = broker.bodies("/api/adapter/runtime");
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[1]["clause"], "claude.record.status");
    assert_eq!(sent[1]["verdict"], "breach");
    assert_eq!(adapter.status()["runtime_unsent"], 0);
    adapter.watch_once();
    assert_eq!(
        broker.bodies("/api/adapter/runtime").len(),
        2,
        "accepted once"
    );
}

#[test]
fn a_broker_without_the_route_keeps_the_verdict_queued() {
    let broker = Broker::start();
    let source = Verdicts {
        start: Vec::new(),
        run: vec![(Clause::ClaudeRecordStatus, breach("a status"))],
    };
    let (adapter, _) = adapter_reading(&broker, Box::new(source));
    adapter.watch_once();
    adapter.watch_once();
    assert_eq!(
        broker.bodies("/api/adapter/runtime").len(),
        1,
        "the retry window holds the next post"
    );
    assert_eq!(adapter.status()["runtime_unsent"], 1, "kept, not dropped");
}

#[test]
fn a_verdict_the_broker_refuses_for_good_is_dropped_and_blocks_no_other_clause() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    broker.refuses_for_good("codex.queue.flags");
    let task = CodexTask {
        thread_id: "t-9".to_owned(),
        title_text: "Task".to_owned(),
        cwd: "/work".to_owned(),
        codex_argv: vec!["duplex-test-no-such-codex".to_owned()],
    };
    let adapter = Adapter::with_parts(
        AdapterConfig {
            broker_url: broker.url.clone(),
            enrollment_token: "enroll".to_owned(),
            poll_seconds: 0.1,
            token_dir: None,
        },
        Participant::Codex(task),
        std::env::temp_dir(),
        Box::new(Turns::of(&[Turn::of(TurnState::Idle)])),
        Box::new(|_| {
            Ok(Exit {
                code: Some(2),
                stderr: REFUSED.to_owned(),
            })
        }),
    );
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    assert_eq!(adapter.status()["runtime_unsent"], 2);
    adapter.register().unwrap();
    adapter.watch_once();
    adapter.watch_once();
    assert_eq!(
        reports_of(&broker, "codex.queue.flags").len(),
        1,
        "refused once, never sent again"
    );
    assert_eq!(
        reports_of(&broker, "codex.queue.stderr").len(),
        1,
        "the clause after it still went"
    );
    assert_eq!(adapter.status()["runtime_unsent"], 0);
}

#[test]
fn a_verdict_made_before_the_session_is_bound_is_sent_once_it_is() {
    let broker = Broker::start();
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    let task = CodexTask {
        thread_id: "t-9".to_owned(),
        title_text: "Task".to_owned(),
        cwd: "/work".to_owned(),
        codex_argv: vec!["duplex-test-no-such-codex".to_owned()],
    };
    let adapter = Adapter::with_parts(
        AdapterConfig {
            broker_url: broker.url.clone(),
            enrollment_token: "enroll".to_owned(),
            poll_seconds: 0.1,
            token_dir: None,
        },
        Participant::Codex(task),
        std::env::temp_dir(),
        Box::new(Turns::of(&[Turn::of(TurnState::Idle)])),
        Box::new(|_| {
            Ok(Exit {
                code: Some(2),
                stderr: REFUSED.to_owned(),
            })
        }),
    );
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    assert!(broker.bodies("/api/adapter/runtime").is_empty());
    assert_eq!(
        adapter.status()["runtime_unsent"],
        2,
        "the flags breach and the stderr pass wait"
    );
    adapter.register().unwrap();
    adapter.watch_once();
    let flags = reports_of(&broker, "codex.queue.flags");
    assert_eq!(
        (flags.len(), flags[0]["verdict"].clone()),
        (1, json!("breach"))
    );
    assert_eq!(adapter.status()["runtime_unsent"], 0);
}

fn delivery_n(n: u32) -> Value {
    json!({
        "delivery": {"id": format!("d{n}")},
        "message": {"id": format!("m{n}"), "mode": "auto", "text": format!("text {n}")},
        "conversation": {"kind": "direct"},
    })
}

fn state_of(n: u32) -> String {
    format!("/api/adapter/deliveries/d{n}/state")
}

/// What a Codex thread's rollout and queue show, as a test sets them.
struct View {
    busy: bool,
    events: Vec<Event>,
    idle_since: Option<f64>,
    queued: Option<bool>,
}

/// Codex's queue holds the notice until a test says otherwise.
#[derive(Clone)]
struct Thread(Arc<Mutex<View>>);

impl Default for Thread {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(View {
            busy: false,
            events: Vec::new(),
            idle_since: None,
            queued: Some(true),
        })))
    }
}

impl Thread {
    fn takes(&self, at: f64) {
        self.0
            .lock()
            .unwrap()
            .events
            .push(Event::NoticeTaken { at });
    }

    fn idle_since(&self, at: Option<f64>) {
        self.0.lock().unwrap().idle_since = at;
    }

    /// Whether Codex's own queue holds the notice; None leaves it unread, as a store the
    /// adapter cannot open does.
    fn queue_holds(&self, held: Option<bool>) {
        self.0.lock().unwrap().queued = held;
    }
}

impl Source for Thread {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        let events = std::mem::take(&mut self.0.lock().unwrap().events);
        (self.peek_turn(), events)
    }

    fn peek_turn(&mut self) -> Turn {
        Turn::of(if self.0.lock().unwrap().busy {
            TurnState::Busy
        } else {
            TurnState::Idle
        })
    }

    fn idle_since(&mut self) -> Option<f64> {
        self.0.lock().unwrap().idle_since
    }

    fn notice_queued(&mut self) -> Option<bool> {
        self.0.lock().unwrap().queued
    }
}

type Woken = Arc<Mutex<Vec<String>>>;
type Now = Arc<Mutex<f64>>;

/// What a test sets for the wake: whether `codex queue` fails, and how often it was tried.
#[derive(Clone, Default)]
struct Down(Arc<Mutex<(bool, u32)>>);

impl Down {
    fn set(&self, down: bool) {
        self.0.lock().unwrap().0 = down;
    }

    fn tries(&self) -> u32 {
        self.0.lock().unwrap().1
    }
}

/// A Codex adapter on `broker` reading `thread`, its wake recorded and its clock set by the test.
fn notice_adapter(broker: &Broker, thread: &Thread) -> (Adapter, Woken, Now) {
    let (adapter, woken, now, _) = failing_notice_adapter(broker, thread);
    (adapter, woken, now)
}

/// The same, with a wake the test can make fail.
fn failing_notice_adapter(broker: &Broker, thread: &Thread) -> (Adapter, Woken, Now, Down) {
    broker.will_answer_runtime(json!({"breach": null, "requeued": false}));
    let task = CodexTask {
        thread_id: "t-9".to_owned(),
        title_text: "Task".to_owned(),
        cwd: "/work".to_owned(),
        codex_argv: vec!["duplex-test-no-such-codex".to_owned()],
    };
    let woken: Woken = Arc::default();
    let record = Arc::clone(&woken);
    let down = Down::default();
    let gate = down.clone();
    let now: Now = Arc::new(Mutex::new(1000.0));
    let clock = Arc::clone(&now);
    let mut adapter = Adapter::with_parts(
        AdapterConfig {
            broker_url: broker.url.clone(),
            enrollment_token: "enroll".to_owned(),
            poll_seconds: 0.1,
            token_dir: None,
        },
        Participant::Codex(task),
        std::env::temp_dir(),
        Box::new(thread.clone()),
        Box::new(move |text| {
            let mut gate = gate.0.lock().unwrap();
            if gate.0 {
                gate.1 += 1;
                return Ok(Exit {
                    code: Some(1),
                    stderr: "the queue is gone\n".to_owned(),
                });
            }
            record.lock().unwrap().push(text.to_owned());
            Ok(Exit::clean())
        }),
    );
    adapter.wake_retry = std::time::Duration::ZERO;
    adapter.clock = Box::new(move || *clock.lock().unwrap());
    adapter.register().expect("registered");
    (adapter, woken, now, down)
}

/// Moves the test clock on and samples the thread once.
fn tick(adapter: &Adapter, now: &Now, seconds: f64) {
    *now.lock().unwrap() += seconds;
    adapter.watch_once();
}

/// Exercise the in-turn listener through the MCP table, including argument validation.
fn listen(adapter: &Arc<Adapter>, binding: &str) -> Result<Value, String> {
    use duplex_adapter::mcp::tools::{Server, tools};
    let server = Server::new(json!({"host":"codex"}));
    server.set(Arc::clone(adapter));
    let tool = tools()
        .into_iter()
        .find(|t| t.name == "bridge_listen")
        .expect("Codex listener");
    let args = tool.table.normalized(
        json!({"thread_id":"01a23a0e-51e4-7573-b88b-dc73b595de77",
        "binding_id":binding})
        .as_object()
        .unwrap(),
    )?;
    (tool.handler)(&server, &args).map_err(|e| format!("{e:?}"))
}

fn live_thread() -> Thread {
    let thread = Thread::default();
    thread.0.lock().unwrap().busy = true;
    thread
}

fn live_adapter(broker: &Broker, thread: &Thread) -> (Arc<Adapter>, Woken, Clocks) {
    let (mut adapter, woken, wall) = notice_adapter(broker, thread);
    if let Participant::Codex(task) = &mut adapter.identity {
        task.thread_id = "01a23a0e-51e4-7573-b88b-dc73b595de77".into();
    }
    let monotonic = Arc::new(Mutex::new(std::time::Instant::now()));
    let clock = Arc::clone(&monotonic);
    adapter.monotonic = Box::new(move || *clock.lock().unwrap());
    adapter.watch_once();
    (Arc::new(adapter), woken, Clocks { wall, monotonic })
}

#[test]
fn live_mail_is_consumed_in_the_busy_turn_without_a_queue_turn() {
    let broker = Broker::start();
    let thread = live_thread();
    let (adapter, woken, clock) = live_adapter(&broker, &thread);
    let empty = listen(&adapter, "b1").unwrap();
    assert_eq!(empty["pending"], 0);
    assert_eq!(empty["sequence"], 0);
    for n in 1..=2 {
        broker.will_claim(delivery_n(n));
        adapter.poll_once().unwrap();
        let signal = listen(&adapter, "b1").unwrap();
        assert_eq!(signal["pending"], 1);
        assert_eq!(signal["sequence"], n);
        assert!(!signal.to_string().contains("text "));
        assert!(
            broker.bodies(&state_of(n)).is_empty(),
            "a pulse must never accept or consume mail"
        );
        assert!(woken.lock().unwrap().is_empty());
        assert_eq!(
            adapter.receive(None, None).unwrap()[0]["text"],
            format!("text {n}")
        );
        let states = broker.bodies(&state_of(n));
        assert_eq!(states[0]["state"], "accepted");
        assert_eq!(states[1]["state"], "consumed");
        clock.step(&adapter, 1.0);
    }
    clock.step(&adapter, 60.0);
    assert!(woken.lock().unwrap().is_empty());
    assert!(
        broker.bodies("/api/adapter/binding").is_empty(),
        "ticks stay local"
    );
}

#[test]
fn mail_arriving_during_a_read_or_overflowing_it_stays_live_until_read() {
    for how in ["during", "overflow", "explicit", "stopped"] {
        let broker = Broker::start();
        let thread = live_thread();
        let (adapter, woken, clock) = live_adapter(&broker, &thread);
        listen(&adapter, "b1").unwrap();
        broker.will_claim(delivery_n(1));
        adapter.poll_once().unwrap();
        let first = listen(&adapter, "b1").unwrap();
        let mut next = delivery_n(2);
        if how == "explicit" {
            next["message"]["mode"] = json!("queue");
        }
        broker.will_claim(next);
        let during = |_: &mut Value| {
            if how == "during" {
                adapter.poll_once().unwrap();
            }
        };
        let one = |entries: &[Value]| entries.len() <= 1;
        assert_eq!(adapter.receive(Some(&one), Some(&during)).unwrap().len(), 1);
        let rest = listen(&adapter, "b1").unwrap();
        assert_eq!(rest["pending"], 1);
        if how != "explicit" {
            assert!(woken.lock().unwrap().is_empty(), "{how}");
            assert!(broker.bodies(&state_of(2)).is_empty(), "{how}");
            assert_ne!(rest["sequence"], first["sequence"]);
        }
        if how == "stopped" {
            clock.step(&adapter, 15.0);
        }
        let fallback = matches!(how, "explicit" | "stopped");
        assert_eq!(woken.lock().unwrap().len(), usize::from(fallback), "{how}");
        if fallback {
            assert_eq!(broker.bodies(&state_of(2))[0]["state"], "accepted");
        }
        assert_eq!(adapter.receive(None, None).unwrap()[0]["text"], "text 2");
        assert_eq!(broker.bodies(&state_of(2))[1]["state"], "consumed");
    }
}

#[test]
fn a_lost_listener_or_an_unread_signal_always_reaches_the_queue_once() {
    for keep_listening in [false, true] {
        let broker = Broker::start();
        let thread = live_thread();
        let (adapter, woken, clock) = live_adapter(&broker, &thread);
        listen(&adapter, "b1").unwrap();
        broker.will_claim(delivery_n(1));
        adapter.poll_once().unwrap();
        assert!(woken.lock().unwrap().is_empty());
        let deadline = if keep_listening { 25 } else { 15 };
        for passed in 1..=30 {
            if keep_listening && passed % 6 == 0 {
                listen(&adapter, "b1").unwrap();
            }
            clock.step(&adapter, 1.0);
            assert_eq!(woken.lock().unwrap().len(), usize::from(passed >= deadline));
        }
        assert_eq!(*woken.lock().unwrap(), [NOTICE_LINE]);
        let states = broker.bodies(&state_of(1));
        assert_eq!(states.len(), 1);
        assert_eq!(states[0]["state"], "accepted");
        assert_eq!(states[0]["reason"], "queued");
        assert_eq!(adapter.receive(None, None).unwrap().len(), 1);
        thread.queue_holds(Some(false));
        clock.step(&adapter, 1.0);
        assert!(adapter.status()["notice"].is_null());
        assert_eq!(adapter.status()["last_error"], "");
        clock.step(&adapter, 45.0);
        assert_eq!(woken.lock().unwrap().len(), 1);
    }
}

#[test]
fn live_delivery_respects_idle_queued_stale_and_wrong_bindings() {
    for scenario in [
        "idle",
        "queue",
        "stale",
        "wrong",
        "thread",
        "renewed",
        "stopped",
        "no listener",
    ] {
        let broker = Broker::start();
        let thread = live_thread();
        let (adapter, woken, clock) = live_adapter(&broker, &thread);
        match scenario {
            "wrong" => assert!(listen(&adapter, "wrong").is_err()),
            "thread" => assert!(adapter.listen("another-thread", "b1").is_err()),
            "renewed" => {
                listen(&adapter, "b1").unwrap();
                adapter.register().unwrap();
                adapter.watch_once();
            }
            "no listener" => (),
            _ => {
                listen(&adapter, "b1").unwrap();
            }
        }
        if scenario == "idle" {
            thread.0.lock().unwrap().busy = false;
            clock.step(&adapter, 1.0);
        } else if scenario == "stale" {
            clock.step(&adapter, 60.0);
        }
        let mut delivery = delivery_n(1);
        if scenario == "queue" {
            delivery["message"]["mode"] = json!("queue");
        }
        broker.will_claim(delivery);
        adapter.poll_once().unwrap();
        if scenario == "stopped" {
            assert!(woken.lock().unwrap().is_empty());
            thread.0.lock().unwrap().busy = false;
            clock.step(&adapter, 1.0);
        }
        assert_eq!(*woken.lock().unwrap(), [NOTICE_LINE], "{scenario}");
    }
}

#[test]
fn a_failed_fallback_does_not_report_a_read_or_an_accepted_wake() {
    let broker = Broker::start();
    let thread = live_thread();
    let (adapter, woken, _, failure) = failing_notice_adapter(&broker, &thread);
    adapter.watch_once();
    adapter.listen("t-9", "b1").unwrap();
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    assert!(broker.bodies(&state_of(1)).is_empty());
    thread.0.lock().unwrap().busy = false;
    failure.set(true);
    adapter.watch_once();
    assert!(woken.lock().unwrap().is_empty());
    let states = broker.bodies(&state_of(1));
    assert_eq!(states.len(), 1);
    assert_eq!(states[0]["state"], "failed");
    assert_eq!(adapter.waiting(), 0);
}

fn drains(broker: &Broker) -> Vec<Value> {
    reports_of(broker, "codex.queue.drains")
}

/// Delivery 1 is woken for, its line taken by a turn that ends unread, the line after it taken
/// by another that ends unread: two lines sent, none left in the queue, d1 still unread.
fn two_lines_ended_unread(broker: &Broker, thread: &Thread, adapter: &Adapter, now: &Now) {
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    thread.takes(1000.5);
    adapter.watch_once();
    *now.lock().unwrap() = 1010.0;
    thread.idle_since(Some(1009.0));
    adapter.watch_once();
    thread.takes(1011.0);
    thread.idle_since(Some(1020.0));
    adapter.watch_once();
    adapter.watch_once();
}

#[test]
fn twenty_messages_while_a_notice_is_pending_make_one_codex_queue_call() {
    let broker = Broker::start();
    let (adapter, woken, _) = notice_adapter(&broker, &Thread::default());
    for n in 1..=20 {
        broker.will_claim(delivery_n(n));
        assert!(adapter.poll_once().unwrap());
    }
    assert_eq!(
        *woken.lock().unwrap(),
        [NOTICE_LINE],
        "one line, naming no message"
    );
    for n in 1..=20 {
        assert_eq!(
            broker.bodies(&state_of(n)),
            [json!({"state": "accepted", "reason": "queued"})],
            "d{n} waits queued behind the notice"
        );
    }
    let claims = broker.bodies(CLAIM);
    assert_eq!(claims[0]["notice"], json!({"pending": false}));
    assert_eq!(claims[1]["notice"], json!({"pending": true}));
    assert_eq!(adapter.status()["notice"], "queued");
}

#[test]
fn a_read_consumes_every_message_it_returns_and_leaves_the_queued_line_where_it_is() {
    let broker = Broker::start();
    let (adapter, woken, _) = notice_adapter(&broker, &Thread::default());
    broker.will_claim(delivery_n(1));
    assert!(adapter.poll_once().unwrap());
    // The broker hands out the rest as each is read.
    for n in 2..=20 {
        broker.will_claim(delivery_n(n));
    }
    let entries = adapter.receive(None, None).unwrap();
    assert_eq!(entries.len(), 20, "one read drains the queue");
    for n in 1..=20 {
        let states: Vec<Value> = broker
            .bodies(&state_of(n))
            .iter()
            .map(|b| b["state"].clone())
            .collect();
        assert_eq!(states.last(), Some(&json!("consumed")), "d{n}: {states:?}");
    }
    assert_eq!(woken.lock().unwrap().len(), 1, "a read needs no wake");
    assert_eq!(
        adapter.status()["notice"],
        "queued",
        "the line is still in the thread's queue"
    );
    assert_eq!(adapter.status()["pending"], 0);
}

#[test]
fn a_read_while_the_line_is_queued_leaves_it_and_later_messages_add_no_line() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, _) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    // The session reads in a turn of its own while the line waits in the queue.
    assert_eq!(adapter.receive(None, None).unwrap().len(), 1);
    for n in 2..=5 {
        broker.will_claim(delivery_n(n));
        adapter.poll_once().unwrap();
    }
    assert_eq!(*woken.lock().unwrap(), [NOTICE_LINE], "no line stacked");
    let claims = broker.bodies(CLAIM);
    assert_eq!(claims.last().unwrap()["notice"], json!({"pending": true}));
    // The turn that takes the line is the one this line woke.
    thread.takes(1001.0);
    adapter.watch_once();
    assert_eq!(adapter.status()["notice"], "taken");
    assert_eq!(broker.bodies("/api/adapter/deliveries/d5/taken").len(), 1);
}

#[test]
fn a_ladder_rewake_adds_no_line_for_a_codex_session() {
    let broker = Broker::start();
    let (adapter, woken, _) = notice_adapter(&broker, &Thread::default());
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    broker.will_claim(json!({"rewake": {
        "delivery_id": "d1", "message_id": "m1", "conversation_id": "c1",
        "conversation_kind": "direct", "attempt": 1, "limit": 3}}));
    assert!(adapter.poll_once().unwrap());
    assert_eq!(woken.lock().unwrap().len(), 1, "the notice stands alone");
    let outcome = broker.bodies("/api/adapter/deliveries/d1/wake");
    assert_eq!(outcome[0]["ok"], false);
    assert_eq!(outcome[0]["error"], "a notice is already outstanding");
}

#[test]
fn unread_mail_gets_a_new_line_when_the_turn_that_took_the_last_one_ends_and_two_at_most() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    // A turn takes the notice and is still running: the delivery is told it was taken.
    thread.takes(1000.5);
    adapter.watch_once();
    assert_eq!(
        broker.bodies("/api/adapter/deliveries/d1/taken").len(),
        1,
        "said once"
    );
    assert_eq!(adapter.status()["notice"], "taken");
    assert_eq!(woken.lock().unwrap().len(), 1, "no new line while it runs");
    assert_eq!(drains(&broker).last().unwrap()["verdict"], "pass");
    // The turn ends without a read: the line is over and a new one goes out for the mail.
    *now.lock().unwrap() = 1010.0;
    thread.idle_since(Some(1009.0));
    adapter.watch_once();
    adapter.watch_once();
    assert_eq!(*woken.lock().unwrap(), [NOTICE_LINE, NOTICE_LINE]);
    assert_eq!(adapter.status()["notice"], "queued");
    // That one is taken and ends unread too: a sample sends no third.
    thread.takes(1011.0);
    thread.idle_since(Some(1020.0));
    adapter.watch_once();
    adapter.watch_once();
    assert_eq!(woken.lock().unwrap().len(), 2, "two lines between reads");
    assert_eq!(adapter.status()["notice"], Value::Null);
    assert_eq!(
        broker.bodies("/api/adapter/deliveries/d1/taken").len(),
        2,
        "each notice taken is said"
    );
}

#[test]
fn new_mail_after_two_lines_ended_unread_still_gets_a_line() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    two_lines_ended_unread(&broker, &thread, &adapter, &now);
    assert_eq!(woken.lock().unwrap().len(), 2);
    broker.will_claim(delivery_n(2));
    assert!(adapter.poll_once().unwrap());
    assert_eq!(
        woken.lock().unwrap().len(),
        3,
        "a delivery just claimed is woken for"
    );
    assert_eq!(adapter.status()["notice"], "queued");
}

#[test]
fn a_ladder_rewake_sends_a_line_when_none_is_in_the_queue() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    two_lines_ended_unread(&broker, &thread, &adapter, &now);
    broker.will_claim(json!({"rewake": {
        "delivery_id": "d1", "message_id": "m1", "conversation_id": "c1",
        "conversation_kind": "direct", "attempt": 1, "limit": 3}}));
    assert!(adapter.poll_once().unwrap());
    assert_eq!(
        woken.lock().unwrap().len(),
        3,
        "the ladder asked for a wake"
    );
    let outcome = broker.bodies("/api/adapter/deliveries/d1/wake");
    assert_eq!(outcome[0]["ok"], true);
}

#[test]
fn a_read_gives_the_session_a_fresh_allowance_of_lines() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    two_lines_ended_unread(&broker, &thread, &adapter, &now);
    broker.will_claim(delivery_n(2));
    broker.will_claim(delivery_n(3));
    // A read that holds one entry puts the second delivery back, unread.
    let one = |shown: &[Value]| shown.len() <= 1;
    assert_eq!(adapter.receive(Some(&one), None).unwrap().len(), 1);
    assert_eq!(
        woken.lock().unwrap().len(),
        3,
        "the read ended the two-line limit, so what it left unread gets a line"
    );
    assert_eq!(adapter.status()["notice"], "queued");
}

#[test]
fn a_line_that_failed_to_send_is_tried_again_by_a_sample_and_not_in_between() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now, down) = failing_notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    thread.takes(1000.5);
    adapter.watch_once();
    // The turn ends unread and the next line cannot be sent.
    down.set(true);
    *now.lock().unwrap() = 1010.0;
    thread.idle_since(Some(1009.0));
    adapter.watch_once();
    assert_eq!(adapter.status()["notice"], Value::Null, "no line is queued");
    assert_eq!(woken.lock().unwrap().len(), 1);
    // The broker is told so: its ladder will ask for a wake.
    assert!(!adapter.poll_once().unwrap());
    assert_eq!(
        broker.bodies(CLAIM).last().unwrap()["notice"],
        json!({"pending": false})
    );
    // A read that leaves a delivery unread tries at once, and fails the same way.
    *now.lock().unwrap() = 1020.0;
    broker.will_claim(delivery_n(2));
    broker.will_claim(delivery_n(3));
    let one = |shown: &[Value]| shown.len() <= 1;
    assert_eq!(adapter.receive(Some(&one), None).unwrap().len(), 1);
    assert_eq!(adapter.status()["notice"], Value::Null);
    let tries = down.tries();
    // Samples inside the wait leave the queue command alone.
    tick(&adapter, &now, 10.0);
    assert_eq!(down.tries(), tries, "not again at once");
    // The queue works again. Retry at the exact 30 second boundary.
    down.set(false);
    tick(&adapter, &now, 20.0);
    assert_eq!(woken.lock().unwrap().len(), 2);
    assert_eq!(adapter.status()["notice"], "queued");
}

/// 2026-12-02: the desktop removed a queued notice mid-turn without a turn taking it; the adapter
/// held the phantom line, sent no other, and breached the drains on a line that was not there.
#[test]
fn a_notice_that_leaves_the_codex_queue_untaken_is_replaced_and_breaches_nothing() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    tick(&adapter, &now, 2.0);
    assert_eq!(adapter.status()["notice"], "queued");
    // The row goes and no turn shows taking it; a rollout line can lag the row, so it waits.
    thread.queue_holds(Some(false));
    thread.idle_since(Some(1003.0));
    // The first sample without it, at 1004, starts the wait; 1032 is 28 s into it.
    for _ in 0..15 {
        tick(&adapter, &now, 2.0);
    }
    assert_eq!(
        woken.lock().unwrap().len(),
        1,
        "28 s: a turn may still show taking it"
    );
    tick(&adapter, &now, 2.0);
    assert_eq!(
        woken.lock().unwrap().len(),
        2,
        "a new line for the unread delivery"
    );
    assert_eq!(adapter.status()["notice"], "queued");
    assert!(
        adapter.status()["last_error"]
            .as_str()
            .unwrap()
            .contains("left the Codex queue")
    );
    // Idle seconds without the line in Codex's queue never counted toward the drains.
    thread.queue_holds(Some(true));
    for _ in 0..30 {
        tick(&adapter, &now, 2.0);
    }
    assert!(drains(&broker).is_empty(), "{:?}", drains(&broker));
}

/// A turn starts before Codex deletes the row, and the rollout can show it later still: a take
/// inside the wait is a take, not a loss.
#[test]
fn a_take_the_rollout_shows_after_the_row_went_is_not_a_loss() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    tick(&adapter, &now, 2.0);
    thread.queue_holds(Some(false));
    for _ in 0..5 {
        tick(&adapter, &now, 2.0);
    }
    thread.takes(1003.0);
    tick(&adapter, &now, 2.0);
    assert_eq!(adapter.status()["notice"], "taken");
    for _ in 0..30 {
        tick(&adapter, &now, 2.0);
    }
    assert_eq!(woken.lock().unwrap().len(), 1, "taken, not lost");
}

/// Where Codex's queue cannot be read, the line stays outstanding and the drains judge nothing.
#[test]
fn an_unreadable_codex_queue_keeps_the_line_and_judges_no_drains() {
    let broker = Broker::start();
    let thread = Thread::default();
    thread.queue_holds(None);
    let (adapter, woken, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    thread.idle_since(Some(1001.0));
    for _ in 0..120 {
        tick(&adapter, &now, 2.0);
    }
    assert_eq!(woken.lock().unwrap().len(), 1);
    assert_eq!(adapter.status()["notice"], "queued");
    assert!(drains(&broker).is_empty(), "{:?}", drains(&broker));
}

#[test]
fn a_notice_no_turn_takes_within_120_idle_seconds_breaches_the_drains() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, _, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    thread.idle_since(Some(1010.0));
    // The first sample only starts the count; each next one adds the 2 s since.
    for _ in 0..60 {
        tick(&adapter, &now, 2.0);
    }
    assert!(drains(&broker).is_empty(), "118 s is within the wait");
    tick(&adapter, &now, 2.0);
    tick(&adapter, &now, 2.0);
    let sent = drains(&broker);
    assert_eq!(sent.len(), 1, "reported once: {sent:?}");
    assert_eq!(sent[0]["verdict"], "breach");
    let text = sent[0]["evidence"]["text"].as_str().unwrap();
    for part in ["1000", "1010", "t-9"] {
        assert!(text.contains(part), "{part} missing from {text}");
    }
    // A turn that does take it later passes the clause.
    thread.takes(1140.0);
    adapter.watch_once();
    assert_eq!(drains(&broker).last().unwrap()["verdict"], "pass");
}

#[test]
fn time_the_machine_slept_does_not_count_toward_the_drains_wait() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, _, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    thread.idle_since(Some(1010.0));
    tick(&adapter, &now, 2.0);
    // An hour passes between two samples: one gap of the loop's own pace is counted, not the hour.
    tick(&adapter, &now, 3600.0);
    tick(&adapter, &now, 2.0);
    assert!(drains(&broker).is_empty(), "the sleep is not an idle wait");
    // The wait goes on from there: 8 s counted so far, 112 s more make 120.
    for _ in 0..55 {
        tick(&adapter, &now, 2.0);
    }
    assert!(drains(&broker).is_empty());
    tick(&adapter, &now, 2.0);
    assert_eq!(drains(&broker).len(), 1);
}

#[test]
fn a_turn_that_runs_restarts_the_drains_wait() {
    let broker = Broker::start();
    let thread = Thread::default();
    let (adapter, _, now) = notice_adapter(&broker, &thread);
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    thread.idle_since(Some(1010.0));
    for _ in 0..40 {
        tick(&adapter, &now, 2.0);
    }
    // Another turn runs, then the thread is idle again: the count starts over.
    thread.idle_since(None);
    tick(&adapter, &now, 2.0);
    thread.idle_since(Some(1200.0));
    for _ in 0..40 {
        tick(&adapter, &now, 2.0);
    }
    assert!(drains(&broker).is_empty(), "78 s since the restart");
}

#[test]
fn deliveries_a_read_leaves_unread_wait_behind_the_line_still_queued() {
    let broker = Broker::start();
    let (adapter, woken, _) = notice_adapter(&broker, &Thread::default());
    broker.will_claim(delivery_n(1));
    adapter.poll_once().unwrap();
    broker.will_claim(delivery_n(2));
    broker.will_claim(delivery_n(3));
    // A reply that holds one entry: the second delivery is put back, unread.
    let one = |shown: &[Value]| shown.len() <= 1;
    let entries = adapter.receive(Some(&one), None).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        *woken.lock().unwrap(),
        [NOTICE_LINE],
        "the first line is still queued and wakes the session for what the read left"
    );
    assert_eq!(
        broker.bodies(&state_of(2)),
        [json!({"state": "accepted", "reason": "queued"})]
    );
    assert_eq!(adapter.status()["notice"], "queued");
    assert_eq!(adapter.status()["pending"], 1);
}

/// A home folder holding the Claude session records a test writes, removed with it.
struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("duplex-title-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".claude").join("sessions")).unwrap();
        Self(dir)
    }

    /// Writes `~/.claude/sessions/<pid>.json`, as Claude Code keeps it for each process.
    fn record(&self, pid: &str, record: &Value) {
        let path = self
            .0
            .join(".claude")
            .join("sessions")
            .join(format!("{pid}.json"));
        std::fs::write(path, record.to_string()).unwrap();
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The adapter's two clocks as a test drives them: the wall clock and the monotonic one.
struct Clocks {
    wall: Now,
    monotonic: Arc<Mutex<std::time::Instant>>,
}

impl Clocks {
    /// Moves both clocks on and samples the session once.
    fn step(&self, adapter: &Adapter, seconds: f64) {
        *self.wall.lock().unwrap() += seconds;
        *self.monotonic.lock().unwrap() += std::time::Duration::from_secs_f64(seconds);
        adapter.watch_once();
    }
}

/// The Claude session `s-1` in process 22, on `broker`, reading its records under `home`, its
/// clocks set by the test. The fake broker registers every session as "Builder".
fn titled_adapter(broker: &Broker, home: &Home) -> (Adapter, Clocks) {
    let env = HashMap::from([
        ("CLAUDE_CODE_SESSION_ID".to_owned(), "s-1".to_owned()),
        ("CLAUDE_PID".to_owned(), "22".to_owned()),
        (
            "CLAUDE_CODE_MESSAGING_SOCKET".to_owned(),
            "/tmp/none.sock".to_owned(),
        ),
        ("CLAUDE_CODE_MESSAGING_TOKEN".to_owned(), "inbox".to_owned()),
    ]);
    let identity = Participant::Claude(SessionIdentity::from_env(&env).expect("a session"));
    let clocks = Clocks {
        wall: Arc::new(Mutex::new(1000.0)),
        monotonic: Arc::new(Mutex::new(std::time::Instant::now())),
    };
    let mut adapter = Adapter::with_parts(
        AdapterConfig {
            broker_url: broker.url.clone(),
            enrollment_token: "enroll".to_owned(),
            poll_seconds: 0.1,
            token_dir: None,
        },
        identity,
        home.0.clone(),
        Box::new(Turns::of(&[Turn::of(TurnState::Idle)])),
        Box::new(|_| Ok(Exit::clean())),
    );
    let wall = Arc::clone(&clocks.wall);
    adapter.clock = Box::new(move || *wall.lock().unwrap());
    let monotonic = Arc::clone(&clocks.monotonic);
    adapter.monotonic = Box::new(move || *monotonic.lock().unwrap());
    adapter.register().expect("registered");
    (adapter, clocks)
}

fn titles_sent(broker: &Broker) -> Vec<Value> {
    broker
        .bodies(TITLE)
        .into_iter()
        .map(|b| b["title"].clone())
        .collect()
}

#[test]
fn claude_declares_the_frontend_from_its_own_session_record() {
    for (name, session_id, entrypoint, host, frontend) in [
        (
            "desktop",
            "s-1",
            "claude-desktop",
            Some("local_session"),
            Some("desktop"),
        ),
        ("cli", "s-1", "cli", None, Some("cli")),
        ("inherited", "s-1", "claude-desktop", None, None),
        ("unknown", "s-1", "sdk-ts", None, None),
        (
            "wrong-session",
            "s-2",
            "claude-desktop",
            Some("local_session"),
            None,
        ),
    ] {
        let broker = Broker::start();
        let home = Home::new(name);
        home.record(
            "22",
            &json!({
                "sessionId": session_id,
                "entrypoint": entrypoint,
                "hostSessionId": host,
                "version": "2.1.335",
            }),
        );
        let (adapter, _) = titled_adapter(&broker, &home);
        let registers = broker.bodies(REGISTER);
        assert_eq!(registers.len(), 1);
        assert_eq!(registers[0]["provider"], "claude");
        assert_eq!(
            registers[0]["adapter"]["claude_frontend"].as_str(),
            frontend,
            "{name}"
        );
        assert_eq!(
            adapter.status()["adapter"]["claude_frontend"].as_str(),
            frontend,
            "{name}"
        );
    }
}

#[test]
fn a_rename_in_the_session_record_retitles_the_binding_without_registering_again() {
    let broker = Broker::start();
    let home = Home::new("rename");
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    clocks.step(&adapter, 2.0);
    assert!(titles_sent(&broker).is_empty(), "the title it registered");

    // Sent in its normal form: control characters out, edges trimmed.
    home.record(
        "22",
        &json!({"sessionId": "s-1", "name": "  Reviewer\u{1f} "}),
    );
    clocks.step(&adapter, 2.0);
    assert!(titles_sent(&broker).is_empty(), "read at most every 30 s");
    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker), [json!("Reviewer")]);
    assert_eq!(adapter.title(), "Reviewer");
    assert_eq!(adapter.status()["title"], "Reviewer");
    assert_eq!(adapter.binding_id(), "b1");
    assert_eq!(broker.bodies(REGISTER).len(), 1, "no registration again");

    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker).len(), 1, "the name was sent");
}

#[test]
fn a_name_the_broker_answers_in_another_form_is_not_sent_again() {
    let broker = Broker::start();
    let home = Home::new("echo");
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    broker.will_echo_title("reviewer, as the broker keeps it");
    home.record("22", &json!({"sessionId": "s-1", "name": "Reviewer"}));
    for _ in 0..4 {
        clocks.step(&adapter, 30.0);
    }
    assert_eq!(titles_sent(&broker), [json!("Reviewer")]);
}

#[test]
fn the_title_check_keeps_its_cadence_when_the_wall_clock_steps_back() {
    let broker = Broker::start();
    let home = Home::new("wall");
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    clocks.step(&adapter, 2.0);
    // The machine's clock is set back an hour; the monotonic clock goes on.
    *clocks.wall.lock().unwrap() -= 3600.0;
    home.record("22", &json!({"sessionId": "s-1", "name": "Reviewer"}));
    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker), [json!("Reviewer")]);
}

#[test]
fn a_broker_without_the_title_route_is_asked_again_after_ten_minutes() {
    asked_again_after_ten_minutes(404);
}

#[test]
fn a_broker_that_takes_no_post_at_the_title_route_is_asked_again_after_ten_minutes() {
    asked_again_after_ten_minutes(405);
}

fn asked_again_after_ten_minutes(status: u16) {
    let broker = Broker::start();
    let home = Home::new(&format!("old-{status}"));
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    home.record("22", &json!({"sessionId": "s-1", "name": "Reviewer"}));
    broker.will_answer_title(Some(status));
    clocks.step(&adapter, 2.0);
    assert_eq!(titles_sent(&broker).len(), 1);
    for _ in 0..19 {
        clocks.step(&adapter, 30.0);
    }
    assert_eq!(titles_sent(&broker).len(), 1, "570 s on");
    assert!(adapter.is_registered());
    broker.will_answer_title(None);
    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker).len(), 2, "600 s on");
    assert_eq!(adapter.title(), "Reviewer");
}

#[test]
fn a_record_of_another_session_or_with_no_name_retitles_nothing() {
    let broker = Broker::start();
    let home = Home::new("guard");
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    // The pid's file now holds another session: a reused pid, or a stray file.
    home.record("22", &json!({"sessionId": "s-2", "name": "Not mine"}));
    clocks.step(&adapter, 30.0);
    // This session's own record with a blank name, one of control characters, then none.
    home.record("22", &json!({"sessionId": "s-1", "name": "   "}));
    clocks.step(&adapter, 30.0);
    home.record("22", &json!({"sessionId": "s-1", "name": "\u{1c}\t"}));
    clocks.step(&adapter, 30.0);
    home.record("22", &json!({"sessionId": "s-1"}));
    clocks.step(&adapter, 30.0);
    assert!(titles_sent(&broker).is_empty());
    assert_eq!(adapter.title(), "Builder");
}

#[test]
fn a_failed_retitle_keeps_the_binding_and_is_tried_at_the_next_check() {
    let broker = Broker::start();
    let home = Home::new("retry");
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    home.record("22", &json!({"sessionId": "s-1", "name": "Reviewer"}));
    broker.will_answer_title(Some(500));
    clocks.step(&adapter, 2.0);
    assert_eq!(titles_sent(&broker).len(), 1);
    assert!(adapter.is_registered());
    assert_eq!(adapter.binding_id(), "b1");
    assert_eq!(adapter.title(), "Builder");
    clocks.step(&adapter, 2.0);
    assert_eq!(titles_sent(&broker).len(), 1, "not before the next check");
    broker.will_answer_title(None);
    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker).len(), 2);
    assert_eq!(adapter.title(), "Reviewer");
    assert_eq!(broker.bodies(REGISTER).len(), 1);
}

#[test]
fn a_refused_title_is_not_sent_again_until_the_session_is_renamed() {
    let broker = Broker::start();
    let home = Home::new("refused");
    home.record("22", &json!({"sessionId": "s-1", "name": "Builder"}));
    let (adapter, clocks) = titled_adapter(&broker, &home);
    home.record("22", &json!({"sessionId": "s-1", "name": "My ChatGPT"}));
    broker.will_answer_title(Some(422));
    clocks.step(&adapter, 2.0);
    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker), [json!("My ChatGPT")]);
    assert_eq!(adapter.title(), "Builder");
    broker.will_answer_title(None);
    home.record("22", &json!({"sessionId": "s-1", "name": "Reviewer"}));
    clocks.step(&adapter, 30.0);
    assert_eq!(
        titles_sent(&broker),
        [json!("My ChatGPT"), json!("Reviewer")]
    );
    assert_eq!(adapter.title(), "Reviewer");
}

#[test]
fn a_runtime_name_registration_refuses_registers_the_fallback_and_renames_still_follow() {
    let broker = Broker::start();
    let home = Home::new("fallback");
    // A restart under a name the broker refuses: another session's displayed id, say.
    let refused = "0b1d2c3e-4f5a-4b6c-8d7e-9f0a1b2c3d4e";
    home.record("22", &json!({"sessionId": "s-1", "name": refused}));
    broker.will_refuse_registering(refused);
    let (adapter, clocks) = titled_adapter(&broker, &home);
    let sent: Vec<Value> = broker
        .bodies(REGISTER)
        .into_iter()
        .map(|b| b["title"].clone())
        .collect();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0], refused);
    let fallback = sent[1].as_str().unwrap().to_owned();
    assert!(fallback.ends_with(" s-1"), "{fallback}");
    assert!(adapter.is_registered());
    assert_eq!(adapter.title(), fallback);
    clocks.step(&adapter, 30.0);
    assert!(
        titles_sent(&broker).is_empty(),
        "the refused name is not sent again"
    );
    home.record("22", &json!({"sessionId": "s-1", "name": "Reviewer"}));
    clocks.step(&adapter, 30.0);
    assert_eq!(titles_sent(&broker), [json!("Reviewer")]);
    assert_eq!(adapter.title(), "Reviewer");
    assert_eq!(broker.bodies(REGISTER).len(), 2);
}
