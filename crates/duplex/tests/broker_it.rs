//! The adapter against the real broker app from this tree (`duplex_broker/src`), served by
//! uvicorn on a local port. Needs a Python with the broker's runtime dependencies (fastapi,
//! uvicorn, websockets), named by `DUPLEX_BROKER_PYTHON`; run with
//! `cargo nextest run --run-ignored only`.

mod common;

use duplex_adapter::adapter::Adapter;
use duplex_adapter::config::AdapterConfig;
use duplex_adapter::identity::{
    CodexTask, GuiConversation, Participant, PullSession, Runtime, SessionIdentity, fold_case,
};
use duplex_adapter::runtime::Exit;
use duplex_adapter::watch::{Event, Limit, Source, Turn, TurnState};
use duplex_proto::wake::NOTICE_LINE;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "common/broker.rs"]
mod real_broker;

use real_broker::{ENROLL, PAIRING, Scratch, Served, call, serve};

/// A scripted session reader.
struct Scripted {
    turn: Arc<Mutex<Turn>>,
    events: Arc<Mutex<Vec<Event>>>,
}

impl Source for Scripted {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        (
            *self.turn.lock().unwrap(),
            std::mem::take(&mut *self.events.lock().unwrap()),
        )
    }
    fn peek_turn(&mut self) -> Turn {
        *self.turn.lock().unwrap()
    }
}

/// Fields drop in order: the broker stops before its scratch folder is removed, so its
/// database is no longer held open.
struct Harness {
    served: Served,
    _scratch: Scratch,
    owner: String,
    adapter: Arc<Adapter>,
    woken: Arc<Mutex<Vec<String>>>,
    turn: Arc<Mutex<Turn>>,
    events: Arc<Mutex<Vec<Event>>>,
}

fn harness(name: &str, participant: Participant) -> Harness {
    harness_waking(name, participant, Exit::clean())
}

/// The harness with every wake ending as `answer`.
fn harness_waking(name: &str, participant: Participant, answer: Exit) -> Harness {
    let scratch = Scratch::new(name);
    let served = serve(&scratch.0);
    let owner = call(
        "POST",
        &format!("{}/api/device/enroll", served.url),
        "",
        Some(json!({"pairing_code": PAIRING, "device_name": "it"})),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let config = AdapterConfig {
        broker_url: served.url.clone(),
        enrollment_token: ENROLL.to_owned(),
        poll_seconds: 0.1,
        token_dir: Some(scratch.0.join("bindings")),
    };
    let (turn, events) = (
        Arc::new(Mutex::new(Turn::of(TurnState::Idle))),
        Arc::new(Mutex::new(Vec::new())),
    );
    let woken = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&woken);
    let source = Box::new(Scripted {
        turn: Arc::clone(&turn),
        events: Arc::clone(&events),
    });
    let adapter = Adapter::with_parts(
        config,
        participant,
        scratch.0.clone(),
        source,
        Box::new(move |text| {
            sink.lock().unwrap().push(text.to_owned());
            Ok(answer.clone())
        }),
    );
    Harness {
        _scratch: scratch,
        served,
        owner,
        adapter: Arc::new(adapter),
        woken,
        turn,
        events,
    }
}

fn claude() -> Participant {
    Participant::Claude(
        SessionIdentity::from_env(&std::collections::HashMap::from([
            (
                "CLAUDE_CODE_SESSION_ID".to_owned(),
                "5a1d0c7e-2b4f-4e8a-9c3d-7f6e5d4c3b2a".to_owned(),
            ),
            (
                "CLAUDE_CODE_MESSAGING_SOCKET".to_owned(),
                "unused".to_owned(),
            ),
            (
                "CLAUDE_CODE_MESSAGING_TOKEN".to_owned(),
                "unused".to_owned(),
            ),
        ]))
        .unwrap(),
    )
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_gui_conversation_registers_on_demand_without_a_rewake_route() {
    let h = harness(
        "gui-on-demand",
        Participant::Gui(GuiConversation {
            id: "0063b1c0-7632-447f-aacf-6cdd6fa58a39".into(),
            workspace: "/workspace".into(),
        }),
    );
    h.adapter
        .register()
        .expect("GUI registration accepted by broker");
    let sessions = call("GET", &h.url("/api/sessions"), &h.owner, None);
    let binding = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == h.adapter.binding_id().as_str())
        .expect("GUI binding listed");
    assert_eq!(binding["capabilities"]["delivery"], "on_demand");
    assert!(binding["capabilities"].get("rewake").is_none());
}

fn pull(runtime: Runtime, id: &str) -> Participant {
    Participant::Pull(PullSession {
        runtime,
        session_id: id.to_owned(),
        title_text: String::new(),
        cwd: "/work/app".to_owned(),
        from_env: runtime == Runtime::Grok,
        runtime_home: PathBuf::from("/nonexistent"),
    })
}

/// A session of each pull runtime registers as its own provider, reading on demand; a message
/// to it waits queued, wakes nothing, is handed over only to its own read, and its reply lands.
#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_pull_session_registers_as_its_runtime_and_reads_its_mail_only_when_it_asks() {
    for (runtime, id) in [
        (Runtime::Grok, "01a2830f-b0ec-7521-88cb-41174994a38a"),
        (Runtime::Gemini, "gemini-proc-4242-777"),
        (Runtime::Cursor, "cursor-proc-4343-778"),
        (Runtime::Devin, "devin-proc-4444-779"),
    ] {
        let h = harness(&format!("pull-{}", runtime.name()), pull(runtime, id));
        h.adapter
            .answer_call()
            .expect("registered by its first call");
        let sessions = call("GET", &h.url("/api/sessions"), &h.owner, None);
        let binding = sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == h.adapter.binding_id().as_str())
            .expect("the binding is listed")
            .clone();
        assert_eq!(binding["provider"], runtime.name());
        assert_eq!(binding["capabilities"]["delivery"], "on_demand");
        assert_eq!(binding["capabilities"]["send_modes"], json!(["auto"]));
        let (dm, message_id) = h.say(&format!("nonce-{}", runtime.name()));
        assert!(!h.adapter.poll_once().unwrap(), "no claim without a read");
        assert!(h.woken.lock().unwrap().is_empty(), "nothing woke it");
        let read = h.adapter.receive_on_demand(None, None).unwrap();
        assert_eq!(read.len(), 1, "{read:?}");
        let bare = |v: &Value| v.as_str().unwrap_or("").replace('-', "");
        assert_eq!(bare(&read[0]["message_id"]), message_id.replace('-', ""));
        assert_eq!(read[0]["text"], format!("nonce-{}", runtime.name()));
        assert_eq!(h.deliveries(&dm).last().unwrap(), "consumed");
        let sent = h
            .adapter
            .send(&dm, "echo", Some(&message_id), None, None)
            .expect("the reply posts");
        assert!(sent["message_id"].is_string(), "{sent}");
    }
}

impl Harness {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.served.url)
    }

    /// The owner opens a direct conversation with the session and says `text` in it.
    fn say(&self, text: &str) -> (String, String) {
        let binding = self.adapter.binding_id();
        let dm = call(
            "POST",
            &self.url("/api/direct-conversations"),
            &self.owner,
            Some(json!({"binding_id": binding})),
        );
        let id = dm["id"].as_str().unwrap().to_owned();
        let sent = call(
            "POST",
            &self.url(&format!("/api/conversations/{id}/messages")),
            &self.owner,
            Some(json!({"client_message_id": "c-1", "text": text})),
        );
        (id, sent["message"]["id"].as_str().unwrap().to_owned())
    }

    /// The owner says `text` again in `conversation`, as message number `n`.
    fn say_more(&self, conversation: &str, n: usize, text: &str) {
        call(
            "POST",
            &self.url(&format!("/api/conversations/{conversation}/messages")),
            &self.owner,
            Some(json!({"client_message_id": format!("c-{n}"), "text": text})),
        );
    }

    fn deliveries(&self, conversation: &str) -> Vec<String> {
        call(
            "GET",
            &self.url(&format!("/api/conversations/{conversation}/events")),
            &self.owner,
            None,
        )
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "delivery.changed")
        .map(|e| e["payload"]["state"].as_str().unwrap().to_owned())
        .collect()
    }
}

/// A status notice from a service, through the new route or the old one, never wakes the
/// session; `bridge_notices` reads it, and a reply into the notices conversation is refused.
#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_service_notice_never_wakes_the_session_and_is_read_on_demand() {
    let h = harness("notices", claude());
    h.adapter.register().unwrap();
    let binding = h.adapter.binding_id();
    for (route, n) in [("notices", 1), ("notices", 2), ("notify", 3)] {
        call(
            "POST",
            &format!("{}/api/service/forge-queue/{route}", h.served.url),
            "it-service-fq",
            Some(
                json!({"binding_id": binding, "client_message_id": format!("n{n}"), "text": format!("job {n}")}),
            ),
        );
    }
    assert!(!h.adapter.poll_once().unwrap(), "nothing is handed over");
    assert!(
        h.woken.lock().unwrap().is_empty(),
        "nothing woke the session"
    );
    let listed = h.adapter.notices(None, None, 20).unwrap();
    assert_eq!(listed["senders"][0]["sender"], "forge-queue");
    assert_eq!(listed["senders"][0]["unread"], 3);
    let page = h.adapter.notices(Some("forge-queue"), None, 2).unwrap();
    let texts: Vec<&str> = page["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "[forge-queue status data] job 1",
            "[forge-queue status data] job 2"
        ]
    );
    assert!(page["next_after"].is_u64());
    let rest = h.adapter.notices(Some("forge-queue"), None, 20).unwrap();
    assert_eq!(rest["notices"].as_array().unwrap().len(), 1);
    assert_eq!(rest["unread"], 0);
    let conversation = rest["conversation_id"].as_str().unwrap();
    let refused = h
        .adapter
        .send(conversation, "thanks", None, None, None)
        .expect_err("nobody reads a reply here");
    assert_eq!(refused.status(), Some(422));
    assert!(
        refused
            .detail()
            .contains("forge-queue reads nothing in its notices"),
        "{}",
        refused.detail()
    );
}

/// A second adapter for the same session, as a shell in the session would start, does not
/// register; and a session whose stored token is gone gets its binding back only once the owner
/// releases it.
#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_session_keeps_its_binding_from_a_second_adapter_and_recovers_a_lost_token_by_release() {
    let h = harness("binding-kept", claude());
    h.adapter.register().unwrap();
    let binding = h.adapter.binding_id();
    let config = AdapterConfig {
        broker_url: h.served.url.clone(),
        enrollment_token: ENROLL.to_owned(),
        poll_seconds: 0.1,
        token_dir: Some(h._scratch.0.join("bindings")),
    };
    let other = || {
        Adapter::with_parts(
            config.clone(),
            claude(),
            h._scratch.0.clone(),
            Box::new(Scripted {
                turn: Arc::new(Mutex::new(Turn::of(TurnState::Idle))),
                events: Arc::new(Mutex::new(Vec::new())),
            }),
            Box::new(|_| Ok(Exit::clean())),
        )
    };
    let second = other();
    let refused = second
        .register()
        .expect_err("the second adapter does not register");
    assert!(
        refused.to_string().contains("another duplex adapter"),
        "{refused}"
    );
    drop(second);
    assert!(
        !h.adapter.poll_once().unwrap(),
        "the first still holds a live lease"
    );

    // The first exits and its stored token is lost: the next adapter cannot prove the binding.
    let Harness {
        served,
        _scratch: scratch,
        owner,
        adapter,
        ..
    } = h;
    drop(adapter);
    std::fs::remove_dir_all(scratch.0.join("bindings")).unwrap();
    let lost = Adapter::with_parts(
        config.clone(),
        claude(),
        scratch.0.clone(),
        Box::new(Scripted {
            turn: Arc::new(Mutex::new(Turn::of(TurnState::Idle))),
            events: Arc::new(Mutex::new(Vec::new())),
        }),
        Box::new(|_| Ok(Exit::clean())),
    );
    let err = lost.register().expect_err("refused without the token");
    assert_eq!(err.status(), Some(409));
    let status = lost.status();
    assert_eq!(status["recovery"]["state"], "requested", "{status}");
    assert_eq!(status["recovery"]["binding_id"], binding.as_str());
    assert!(lost.register().is_err(), "asking moved nothing");

    call(
        "POST",
        &format!("{}/api/sessions/{binding}/release", served.url),
        &owner,
        None,
    );
    lost.register().expect("registered after the release");
    assert_eq!(lost.binding_id(), binding);
    assert_eq!(lost.status()["recovery"], Value::Null);
    drop(lost);
    drop(served);
    drop(scratch);
}

/// duplex folds a name's case as the broker does (`str.casefold`), for every code point.
#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn names_fold_their_case_as_the_broker_folds_them() {
    let python = std::env::var("DUPLEX_BROKER_PYTHON")
        .expect("DUPLEX_BROKER_PYTHON names a Python with the broker's dependencies");
    let script = "import json, sys, unicodedata\n\
        print(json.dumps({'unicode': unicodedata.unidata_version, 'folds': [[c, chr(c).casefold()]\n\
        for c in range(sys.maxunicode + 1)\n\
        if not 0xD800 <= c < 0xE000 and chr(c).casefold() != chr(c)]}))";
    let out = std::process::Command::new(python)
        .args(["-I", "-c", script])
        .output()
        .expect("runs Python");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    // The folding is the Unicode version's, so a Python of another version (3.12 is Unicode
    // 15.0) folds differently by design: name that before comparing code points.
    let header = include_str!("../src/casefold.rs").lines().next().unwrap();
    let theirs = answer["unicode"].as_str().unwrap();
    assert!(
        header.contains(&format!("(Unicode {theirs})")),
        "the broker's Python is Unicode {theirs} and the table is not ({header}): the broker \
         requires the Python the table was written with; with a new one, run \
         tools/casefold_table.py with it"
    );
    let broker: Vec<(u32, String)> = serde_json::from_value(answer["folds"].clone()).unwrap();
    let ours: Vec<(u32, String)> = (0..=u32::from(char::MAX))
        .filter_map(char::from_u32)
        .filter_map(|c| {
            let folded = fold_case(&c.to_string());
            (folded != c.to_string()).then(|| (u32::from(c), folded))
        })
        .collect();
    assert!(broker.len() > 1000, "{}", broker.len());
    assert!(
        ours == broker,
        "the broker's Python folds case differently: run tools/casefold_table.py with it"
    );
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_claude_session_is_woken_reads_its_message_and_replies() {
    let h = harness("claude", claude());
    h.adapter.register().expect("registers");
    assert!(h.adapter.is_registered());
    assert_eq!(
        h.adapter.owner_name(),
        "Sam",
        "the broker names its owner at registration"
    );
    let (dm, stored_id) = h.say("what is 2+2");
    // Adapters see IDs hyphenated, so a redactor leaves them alone.
    let message_id = duplex_proto::ids::reply_id(&stored_id);

    assert!(h.adapter.poll_once().unwrap(), "a delivery was claimed");
    let woken = h.woken.lock().unwrap().clone();
    assert_eq!(woken.len(), 1);
    assert!(woken[0].starts_with("[duplex-chat] You've got mail for session 5a1d0c7e-2b4f-4e8a-9c3d-7f6e5d4c3b2a: message "), "{}", woken[0]);
    assert!(
        woken[0].contains(&message_id) && woken[0].contains("direct conversation"),
        "{}",
        woken[0]
    );
    assert!(
        !woken[0].contains("2+2"),
        "the text never goes in the wake line"
    );
    assert_eq!(
        h.deliveries(&dm).last().unwrap(),
        "dispatching",
        "a Claude wake proves nothing until the read"
    );
    assert!(!h.adapter.poll_once().unwrap(), "nothing else waits");

    let entries = h.adapter.receive(None, None).expect("receives");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["text"], "what is 2+2");
    assert_eq!(entries[0]["message_id"], message_id);
    assert_eq!(entries[0]["from"]["kind"], "user");
    let rules = entries[0]["policy"]["rules"].as_str().unwrap();
    assert!(
        rules.starts_with("A direct conversation with Sam:"),
        "{rules}"
    );
    assert_eq!(h.deliveries(&dm).last().unwrap(), "consumed");
    assert!(h.adapter.receive(None, None).unwrap().is_empty());

    let sent = h
        .adapter
        .send(&dm, "four", Some(&message_id), None, None)
        .expect("sends");
    assert_eq!(sent["answered"], true);
    assert_eq!(h.deliveries(&dm).last().unwrap(), "responded");
    let events = call(
        "GET",
        &h.url(&format!("/api/conversations/{dm}/events")),
        &h.owner,
        None,
    );
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "message.accepted" && e["payload"]["text"] == "four")
    );

    let receipt = h
        .adapter
        .message(sent["message_id"].as_str().unwrap())
        .expect("a receipt");
    assert_eq!(receipt["message"]["text"], "four");
    let (history, more) = h.adapter.history_batch(&dm, 0, 50).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(more, None);
    let status = h.adapter.status();
    assert_eq!(status["registered"], true);
    assert_eq!(status["adapter"]["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_codex_wake_is_confirmed_and_a_second_registration_keeps_the_binding() {
    let task = CodexTask {
        thread_id: "01a00000-0000-7000-8000-000000000009".into(),
        title_text: "Codex it".into(),
        cwd: "/work".into(),
        codex_argv: vec!["codex".into()],
    };
    let h = harness("codex", Participant::Codex(task));
    h.adapter.register().unwrap();
    let first = h.adapter.binding_id();
    let (dm, _) = h.say("hello");
    assert!(h.adapter.poll_once().unwrap());
    assert_eq!(
        h.deliveries(&dm).last().unwrap(),
        "accepted",
        "codex queue exits 0 once the line is queued"
    );
    // The held token lets the same session register again as the same binding.
    h.adapter.register().unwrap();
    assert_eq!(h.adapter.binding_id(), first);
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_mode_the_session_never_declared_fails_the_delivery_with_the_reason() {
    let h = harness("mode", claude());
    h.adapter.register().unwrap();
    let binding = h.adapter.binding_id();
    let dm = call(
        "POST",
        &h.url("/api/direct-conversations"),
        &h.owner,
        Some(json!({"binding_id": binding})),
    );
    let id = dm["id"].as_str().unwrap();
    // Idle session: steer has nothing to steer into.
    call(
        "POST",
        &h.url(&format!("/api/conversations/{id}/messages")),
        &h.owner,
        Some(json!({"client_message_id": "c-2", "text": "now", "mode": "steer"})),
    );
    let _ = h.adapter.poll_once();
    let states = h.deliveries(id);
    assert!(
        h.woken.lock().unwrap().is_empty(),
        "nothing woke the session: {states:?}"
    );
    assert_eq!(
        states.last().map(String::as_str),
        Some("failed"),
        "{states:?}"
    );
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn the_watch_reports_the_turn_and_a_limit_failure() {
    let h = harness("watch", claude());
    h.adapter.register().unwrap();
    *h.turn.lock().unwrap() = Turn::waiting("permission_prompt");
    h.events.lock().unwrap().push(Event::Limit(Limit {
        run_id: "run-1".into(),
        source: "claude-transcript",
        matched: "You've hit your session limit".into(),
        failed_at: 1_788_560_861.0,
        reset_at: 1_788_570_000.0,
    }));
    h.adapter.watch_once();
    let status = h.adapter.status();
    assert_eq!(status["turn"], "waiting");
    assert_eq!(status["watch_error"], "", "{status}");
    let sessions = call("GET", &h.url("/api/sessions"), &h.owner, None);
    let mine = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == h.adapter.binding_id().as_str())
        .expect("listed");
    assert_eq!(mine["turn_state"], "waiting");
}

/// The `duplex mcp` binary on stdio, started by the system shell linked as `codex`, so
/// the server sees a Codex parent as it does under Codex.
struct Mcp {
    child: Child,
    input: Option<std::process::ChildStdin>,
    output: std::io::BufReader<std::process::ChildStdout>,
    next: u64,
}

impl Mcp {
    fn start(dir: &Path, envs: &[(&str, String)]) -> Self {
        let mut command = codex_parent(dir);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Whatever session runs the tests must not be taken for the one under test.
        for (name, _) in std::env::vars() {
            if name.starts_with("CLAUDE") || name.starts_with("CODEX") || name.starts_with("DUPLEX")
            {
                command.env_remove(name);
            }
        }
        for (k, v) in envs {
            command.env(k, v);
        }
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take();
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
            next: 0,
        }
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        use std::io::{BufRead, Write};
        self.next += 1;
        let line = json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{line}").unwrap();
        input.flush().unwrap();
        let mut answer = String::new();
        self.output.read_line(&mut answer).unwrap();
        let answer: Value =
            serde_json::from_str(&answer).unwrap_or_else(|e| panic!("{e}: {answer:?}"));
        assert_eq!(answer["id"], self.next);
        answer
    }

    /// A tool's answer: whether it was an error, and its text as JSON when it is.
    fn tool(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let answer = self.rpc("tools/call", json!({"name": name, "arguments": arguments}));
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        (
            result["isError"].as_bool().unwrap(),
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }
}

/// Closing stdin ends the server and then its shell; a shell still there after 5 s is killed.
impl Drop for Mcp {
    fn drop(&mut self) {
        self.input.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `duplex mcp` under the system shell, linked as `codex` in `dir`.
fn codex_parent(dir: &Path) -> Command {
    let duplex = env!("CARGO_BIN_EXE_duplex");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        let shell = dir.join("codex.exe");
        std::fs::copy(Path::new(&root).join(r"System32\cmd.exe"), &shell).unwrap();
        let mut command = Command::new(shell);
        command.raw_arg(format!("/d /s /c \"\"{duplex}\" mcp\""));
        command
    }
    #[cfg(not(windows))]
    {
        // A link, not a copy: a copy is a file this process writes, and a test thread forking
        // meanwhile holds it open for writing, so exec fails with ETXTBSY. The parent's name is
        // its comm, which a link sets as a copy does.
        let shell = dir.join("codex");
        std::os::unix::fs::symlink("/bin/sh", &shell).unwrap();
        let mut command = Command::new(shell);
        command.args(["-c", "\"$0\" mcp; exit $?", duplex]);
        command
    }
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
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn the_mcp_server_serves_a_codex_task_from_registration_to_reply() {
    let scratch = Scratch::new("mcp");
    let served = serve(&scratch.0);
    let owner = call(
        "POST",
        &format!("{}/api/device/enroll", served.url),
        "",
        Some(json!({"pairing_code": PAIRING, "device_name": "it"})),
    )["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let config = scratch.0.join("adapter.json");
    std::fs::write(
        &config,
        json!({"broker_url": served.url, "enrollment_token": ENROLL, "poll_seconds": 0.1})
            .to_string(),
    )
    .unwrap();
    let home = scratch.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let codex = fake_codex(&scratch.0);
    let mut mcp = Mcp::start(
        &scratch.0,
        &[
            ("DUPLEX_ADAPTER_CONFIG", config.display().to_string()),
            ("DUPLEX_CODEX", codex.display().to_string()),
            ("USERPROFILE", home.display().to_string()),
            ("HOME", home.display().to_string()),
        ],
    );
    let hello = mcp.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "it", "version": "0"}}));
    assert_eq!(hello["result"]["serverInfo"]["name"], "duplex");
    assert_eq!(
        mcp.rpc("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        23
    );
    let (inactive, status) = mcp.tool("bridge_status", json!({}));
    assert!(!inactive && status["active"] == false, "{status}");

    let thread = "01a00000-0000-7000-8000-00000000000a";
    let (refused, why) = mcp.tool("bridge_register", json!({"thread_id": "nope"}));
    assert!(
        refused && why.as_str().unwrap().contains("CODEX_THREAD_ID"),
        "{why}"
    );
    let (failed, registered) = mcp.tool(
        "bridge_register",
        json!({"thread_id": thread, "title": "Codex it", "workspace": "/work"}),
    );
    assert!(!failed, "{registered}");
    assert_eq!(registered["registered"], true);
    let binding = registered["binding_id"].as_str().unwrap().to_owned();

    let dm = call(
        "POST",
        &format!("{}/api/direct-conversations", served.url),
        &owner,
        Some(json!({"binding_id": binding})),
    );
    let conversation = dm["id"].as_str().unwrap().to_owned();
    call(
        "POST",
        &format!("{}/api/conversations/{conversation}/messages", served.url),
        &owner,
        Some(json!({"client_message_id": "c-1", "text": "hello mcp"})),
    );

    let woke = codex.parent().unwrap().join("woke.txt");
    let deadline = Instant::now() + Duration::from_secs(20);
    // Registration asked for `--version` and probed `queue --help` first; the wake queues.
    while !std::fs::read_to_string(&woke).is_ok_and(|text| text.contains("queue --thread")) {
        assert!(Instant::now() < deadline, "codex queue was never run");
        std::thread::sleep(Duration::from_millis(100));
    }
    let args = std::fs::read_to_string(&woke).unwrap();
    assert!(
        args.contains("queue --thread")
            && args.contains(thread)
            && args.contains("duplex-chat: you have mail"),
        "{args}"
    );
    assert!(
        args.contains("--resume") && !args.contains("hello mcp"),
        "{args}"
    );

    let (failed, received) = mcp.tool("bridge_receive", json!({}));
    assert!(!failed, "{received}");
    let message = &received["messages"][0];
    assert_eq!(message["text"], "hello mcp");
    assert!(
        received["note"]
            .as_str()
            .unwrap()
            .contains("the user (Sam)")
    );
    let sent = mcp.tool("bridge_send", json!({"conversation_id": message["conversation"]["id"], "text": "hi back", "reply_to": message["message_id"]}));
    assert!(!sent.0, "{}", sent.1);
    assert_eq!(sent.1["answered"], true);
    let events = call(
        "GET",
        &format!("{}/api/conversations/{conversation}/events", served.url),
        &owner,
        None,
    );
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "message.accepted" && e["payload"]["text"] == "hi back")
    );
    let (_, members) = mcp.tool(
        "bridge_members",
        json!({"conversation_id": message["conversation"]["id"]}),
    );
    assert!(
        members["rules"]
            .as_str()
            .unwrap()
            .starts_with("A direct conversation with Sam:"),
        "{members}"
    );
    let (_, tasks) = mcp.tool("bridge_task_status", json!({}));
    assert_eq!(tasks["total"], 0);
}

/// One `duplex` command in a fresh profile folder: whether it succeeded, stdout and stderr.
fn duplex(args: &[&str], home: &Path, extra: &[(&str, String)]) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_duplex"));
    command.args(args).stdin(Stdio::null());
    for (name, _) in std::env::vars() {
        if name.starts_with("CLAUDE") || name.starts_with("CODEX") || name.starts_with("DUPLEX") {
            command.env_remove(name);
        }
    }
    command.env("USERPROFILE", home).env("HOME", home);
    for (k, v) in extra {
        command.env(k, v);
    }
    let done = command.output().unwrap();
    (
        done.status.success(),
        String::from_utf8_lossy(&done.stdout).into_owned(),
        String::from_utf8_lossy(&done.stderr).into_owned(),
    )
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_fresh_profile_goes_from_nothing_to_a_registered_session_and_the_owner_commands_see_it() {
    let scratch = Scratch::new("setup");
    let served = serve(&scratch.0);
    let home = scratch.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let adapter_file = home.join(".duplex-chat").join("adapter.json");

    let (ok, said, why) = duplex(
        &[
            "setup",
            "--broker",
            &served.url,
            "--no-claude",
            "--no-codex",
        ],
        &home,
        &[],
    );
    assert!(
        !ok && why.contains("enrollment token is missing"),
        "{said}{why}"
    );
    let (ok, said, why) = duplex(
        &[
            "setup",
            "--broker",
            &served.url,
            "--no-claude",
            "--no-codex",
        ],
        &home,
        &[("DUPLEX_ENROLLMENT_TOKEN", ENROLL.to_owned())],
    );
    assert!(ok, "{said}{why}");
    assert!(
        said.contains(&format!("broker {}", served.url)) && !said.contains(ENROLL),
        "{said}"
    );
    let written: Value =
        serde_json::from_str(&std::fs::read_to_string(&adapter_file).unwrap()).unwrap();
    assert_eq!(written["enrollment_token"], ENROLL);

    let (ok, said, why) = duplex(&["owner", "list"], &home, &[]);
    assert!(!ok && why.contains("duplex owner enroll"), "{said}{why}");
    let (ok, said, why) = duplex(
        &[
            "owner",
            "enroll",
            "--broker",
            &served.url,
            "--pairing-code",
            "wrong",
        ],
        &home,
        &[],
    );
    assert!(!ok && why.contains("HTTP"), "{said}{why}");
    let (ok, said, why) = duplex(
        &[
            "owner",
            "enroll",
            "--broker",
            &served.url,
            "--pairing-code",
            PAIRING,
            "--name",
            "it",
        ],
        &home,
        &[],
    );
    assert!(ok, "{said}{why}");
    let device =
        std::fs::read_to_string(home.join(".duplex-chat").join("owner-device.json")).unwrap();
    assert!(
        !said.contains(
            &serde_json::from_str::<Value>(&device).unwrap()["token"]
                .as_str()
                .unwrap()
                .to_owned()
        ),
        "the token is never printed"
    );

    // A Codex task joins with the config setup wrote: no environment, no flags.
    let codex = fake_codex(&scratch.0);
    let mut mcp = Mcp::start(
        &scratch.0,
        &[
            ("USERPROFILE", home.display().to_string()),
            ("HOME", home.display().to_string()),
            ("DUPLEX_CODEX", codex.display().to_string()),
        ],
    );
    mcp.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "it", "version": "0"}}));
    let (failed, registered) = mcp.tool("bridge_register", json!({"thread_id": "01a00000-0000-7000-8000-00000000000b", "title": "Codex fresh", "workspace": "/work"}));
    assert!(!failed && registered["registered"] == true, "{registered}");

    let owner = |args: &[&str]| {
        let (ok, said, why) = duplex(args, &home, &[]);
        assert!(ok, "{args:?}: {said}{why}");
        said
    };
    let sessions = owner(&["owner", "sessions"]);
    assert!(
        sessions.contains(&format!(
            "codex Codex fresh active adapter {}",
            env!("CARGO_PKG_VERSION")
        )),
        "{sessions}"
    );
    assert!(owner(&["owner", "sessions", "--json"]).contains("\"title\": \"Codex fresh\""));
    let group = owner(&["owner", "group", "Review", "Codex fresh"]);
    let detail: Value = serde_json::from_str(&group).unwrap();
    let conversation = detail["id"].as_str().unwrap().to_owned();
    assert!(owner(&["owner", "list"]).contains("Review"));
    let posted = owner(&["owner", "post", &conversation, "please look", "Codex fresh"]);
    assert!(posted.contains('[') && posted.len() > 40, "{posted}");
    assert!(owner(&["owner", "events", &conversation]).contains("please look"));
    assert!(owner(&["owner", "deliveries", &conversation]).contains("Codex fresh please look"));
    assert!(owner(&["owner", "detail", &conversation]).contains("\"title\": \"Review\""));
    assert!(owner(&["owner", "mode", &conversation, "consult"]).contains("consult"));
    assert!(owner(&["owner", "archive", &conversation]).contains(&conversation));
    for quiet in ["refusals", "tasks", "limits", "waker", "subscriptions"] {
        owner(&["owner", quiet]);
    }
    let (ok, _, why) = duplex(&["owner", "retire", "no such session"], &home, &[]);
    assert!(!ok && why.contains("matches 0 active sessions"), "{why}");
    let (ok, _, why) = duplex(&["owner", "bogus"], &home, &[]);
    assert!(!ok && why.contains("duplex owner sessions"), "{why}");
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn owner_discovery_hides_an_idle_binding_but_existing_chats_keep_it() {
    let scratch = Scratch::new("binding-expiry");
    let served = serve(&scratch.0);
    let owner = |args: &[&str]| {
        let (ok, said, why) = duplex(args, &scratch.0, &[]);
        assert!(ok, "{args:?}: {said}{why}");
        said
    };
    owner(&[
        "owner",
        "enroll",
        "--broker",
        &served.url,
        "--pairing-code",
        PAIRING,
    ]);
    let register = |title: &str| {
        call(
            "POST",
            &format!("{}/api/adapter/register", served.url),
            ENROLL,
            Some(json!({
                "provider": "claude", "native_id": title, "title": title, "workspace": "/work",
                "endpoint_ref": "test", "capabilities": {"send_modes": ["auto"]},
            })),
        )
    };
    let target = register("worker");
    let id = target["binding"]["id"].as_str().unwrap();
    let detail: Value =
        serde_json::from_str(&owner(&["owner", "group", "Work", "worker"])).unwrap();
    let conversation = detail["id"].as_str().unwrap();
    let aged = Command::new(std::env::var("DUPLEX_BROKER_PYTHON").unwrap())
        .args(["-c", r#"
import sqlite3, sys, time
with sqlite3.connect(sys.argv[1]) as db:
    at = time.time() - 7 * 3600
    db.execute("UPDATE session_bindings SET heartbeat_at = ?, created_at = ? WHERE id = ?", (at, at, sys.argv[2]))
"#])
        .arg(scratch.0.join("broker.db"))
        .arg(id)
        .status()
        .unwrap();
    assert!(aged.success());
    assert!(!owner(&["owner", "sessions"]).contains("worker"));
    assert!(owner(&["owner", "sessions", "--idle"]).contains("worker idle"));
    let idle: Value =
        serde_json::from_str(&owner(&["owner", "sessions", "--json", "--idle"])).unwrap();
    assert_eq!(idle[0]["id"], id);
    owner(&["owner", "post", conversation, "while idle", "worker"]);
    assert!(owner(&["owner", "deliveries", conversation]).contains("queued worker while idle"));

    let config = scratch.0.join("adapter.json");
    std::fs::write(
        &config,
        json!({"broker_url": served.url, "enrollment_token": ENROLL}).to_string(),
    )
    .unwrap();
    let codex = fake_codex(&scratch.0);
    let mut mcp = Mcp::start(
        &scratch.0,
        &[
            ("DUPLEX_ADAPTER_CONFIG", config.display().to_string()),
            ("DUPLEX_CODEX", codex.display().to_string()),
            ("USERPROFILE", scratch.0.display().to_string()),
            ("HOME", scratch.0.display().to_string()),
        ],
    );
    mcp.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "it", "version": "0"}}));
    let (failed, joined) = mcp.tool("bridge_register", json!({
        "thread_id": "01a00000-0000-7000-8000-00000000000c", "title": "peer", "workspace": "/work",
    }));
    assert!(!failed && joined["registered"] == true, "{joined}");
    let device: Value = serde_json::from_str(
        &std::fs::read_to_string(scratch.0.join(".duplex-chat/owner-device.json")).unwrap(),
    )
    .unwrap();
    call(
        "POST",
        &format!("{}/api/conversations/{conversation}/members", served.url),
        device["token"].as_str().unwrap(),
        Some(json!({"binding_id": joined["binding_id"]})),
    );
    let (failed, members) = mcp.tool("bridge_members", json!({"conversation_id": conversation}));
    assert!(!failed, "{members}");
    assert_eq!(members["other_sessions"][0]["title"], "worker");
    assert_eq!(members["other_sessions"][0]["idle"], true);

    let claimed = call(
        "POST",
        &format!("{}/api/adapter/claim", served.url),
        target["token"].as_str().unwrap(),
        None,
    );
    assert_eq!(claimed["message"]["text"], "while idle");
    assert!(owner(&["owner", "sessions"]).contains("worker active"));
    assert!(!owner(&["owner", "sessions", "--idle"]).contains("worker"));
}

/// A `codex` that answers `--version` as 0.172.0 and `queue --help` with the recorded help.
fn codex_0_172(dir: &Path) -> PathBuf {
    let help = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/replay/codex-0.172.0/codex-queue-help/help.txt");
    std::fs::copy(help, dir.join("help.txt")).unwrap();
    let (name, body) = if cfg!(windows) {
        (
            "codex.cmd",
            "@echo off\r\nif \"%1\"==\"--version\" (echo codex-cli 0.172.0) else (type \"%~dp0help.txt\")\r\n",
        )
    } else {
        (
            "codex",
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo codex-cli 0.172.0; else cat \"$(dirname \"$0\")/help.txt\"; fi\n",
        )
    };
    let path = dir.join(name);
    common::write_executable(&path, body);
    path
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_breached_wake_requeues_instead_of_failing() {
    let bin = Scratch::new("codex-bin");
    let task = CodexTask {
        thread_id: "01a00000-0000-7000-8000-00000000000b".into(),
        title_text: "Codex breach".into(),
        cwd: "/work".into(),
        codex_argv: vec![codex_0_172(&bin.0).display().to_string()],
    };
    let refused = Exit {
        code: Some(2),
        stderr: "error: unexpected argument '--resume' found\n".into(),
    };
    let h = harness_waking("breach", Participant::Codex(task), refused);
    h.adapter.register().unwrap();
    let (dm, _) = h.say("hello");
    assert!(
        !h.adapter.poll_once().unwrap(),
        "the delivery went back to the queue"
    );
    let states = h.deliveries(&dm);
    assert_eq!(
        states.last().map(String::as_str),
        Some("queued"),
        "{states:?}"
    );
    assert!(!states.iter().any(|s| s == "failed"), "{states:?}");
    let breaches = call("GET", &h.url("/api/runtime/breaches"), &h.owner, None);
    let open: Vec<&Value> = breaches.as_array().unwrap().iter().collect();
    assert_eq!(open.len(), 1, "{breaches}");
    assert_eq!(open[0]["clause"], "codex.queue.flags");
    assert_eq!(open[0]["runtime_version"], "0.172.0");
    assert_eq!(open[0]["check"], "run", "a wake is the run check");
    assert_eq!(open[0]["state"], "open");
    // The status reads the broker's breach and the hold it places on this session.
    let mut status = h.adapter.status();
    h.adapter.standing(&mut status);
    assert_eq!(status["runtime_hold"]["kind"], "breach", "{status}");
    assert_eq!(status["runtime_hold"]["breach_id"], open[0]["id"]);
    let codex = &status["runtime_contract"]["codex"];
    assert_eq!(codex["open_breaches"][0]["id"], open[0]["id"], "{codex}");
    assert_eq!(codex["standing"], "contract breached");
    // The broker holds the breached version: the next claim hands nothing over.
    assert!(!h.adapter.poll_once().unwrap());
    assert_eq!(h.woken.lock().unwrap().len(), 1);
    assert_eq!(h.deliveries(&dm).last().map(String::as_str), Some("queued"));

    let device = h._scratch.0.join("owner.json");
    std::fs::write(
        &device,
        json!({"broker_url": h.served.url, "token": h.owner}).to_string(),
    )
    .unwrap();
    let owner = |args: &[&str]| {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut out = Vec::new();
        duplex_adapter::owner::run(&args, &mut out, &device).unwrap();
        serde_json::from_slice::<Value>(&out).unwrap()
    };
    assert_eq!(owner(&["runtime-reports"]), breaches);
    let id = open[0]["id"].as_str().unwrap();
    let closed = owner(&["runtime-report-close", id]);
    assert_eq!(closed["id"], id);
    assert_eq!(closed["state"], "closed");
    assert_eq!(owner(&["runtime-reports"]), json!([]));
    assert_eq!(owner(&["runtime-reports", "--all"])[0], closed);
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn an_archive_notice_and_other_mail_have_separate_reply_rules() {
    for regular_mail in [false, true] {
        let task = CodexTask {
            thread_id: "01a00000-0000-7000-8000-00000000000a".into(),
            title_text: "Codex archive notice".into(),
            cwd: "/work".into(),
            codex_argv: vec!["codex".into()],
        };
        let h = harness("archive-notice", Participant::Codex(task));
        h.adapter.register().unwrap();
        let conversation = call(
            "POST",
            &h.url("/api/conversations"),
            &h.owner,
            Some(json!({"title": "Retired test"})),
        );
        let group = conversation["id"].as_str().unwrap();
        let group_url = h.url(&format!("/api/conversations/{group}"));
        call(
            "POST",
            &format!("{group_url}/members"),
            &h.owner,
            Some(json!({"binding_id": h.adapter.binding_id()})),
        );
        call("POST", &format!("{group_url}/archive"), &h.owner, None);
        assert!(h.adapter.poll_once().unwrap());
        let wake = h.woken.lock().unwrap();
        assert_eq!(wake.len(), 1);
        assert!(wake[0].contains("Reply only when needed"), "{wake:?}");
        drop(wake);

        let direct = regular_mail.then(|| h.say("Please acknowledge this message"));
        let server = duplex_adapter::mcp::tools::Server::new(json!({"host": "codex"}));
        server.set(Arc::clone(&h.adapter));
        let tools = duplex_adapter::mcp::tools::tools();
        let invoke = |name: &str, arguments: Value| {
            let response = duplex_adapter::mcp::handle(
                &server,
                &tools,
                &json!({"id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}}),
            )
            .unwrap();
            assert_eq!(response["result"]["isError"], false, "{response}");
            serde_json::from_str::<Value>(
                response["result"]["content"][0]["text"].as_str().unwrap(),
            )
            .unwrap()
        };
        let read = invoke("bridge_receive", json!({}));
        let messages = read["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1 + usize::from(regular_mail));
        assert_eq!(messages[0]["notice"]["kind"], "conversation_archived");
        let guidance = read["note"].as_str().unwrap();
        assert!(guidance.contains("conversation_archived") && guidance.contains("needs no reply"));
        if let Some((_, message)) = direct {
            let regular = &messages[1];
            assert_eq!(
                regular["message_id"].as_str().unwrap().replace('-', ""),
                message
            );
            let reply = invoke(
                "bridge_send",
                json!({
                    "conversation_id": regular["conversation"]["id"],
                    "reply_to": regular["message_id"],
                    "text": "Received"
                }),
            );
            assert_eq!(reply["answered"], true);
        }
        assert_eq!(call("GET", &group_url, &h.owner, None)["archived"], true);
    }
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_keyed_mcp_delegation_retries_a_lost_reply_without_a_second_assignment() {
    use duplex_adapter::mcp::{
        handle,
        tools::{Server, tools},
    };

    let h = harness("keyed-delegation", claude());
    h.adapter.register().unwrap();
    call(
        "POST",
        &h.url("/api/adapter/register"),
        ENROLL,
        Some(json!({
            "provider": "claude",
            "native_id": "bbfe1f29-64cc-4afc-b9c1-dd5f52f1a000",
            "title": "Worker",
            "workspace": "/work",
            "endpoint_ref": "test",
            "capabilities": {"receive_messages": "verified", "send_modes": ["auto"], "tasks": true},
        })),
    );
    let server = Server::new(json!({"host": "claude"}));
    server.set(Arc::clone(&h.adapter));
    let listed = tools();
    let invoke = |id, method, params| {
        handle(
            &server,
            &listed,
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
        )
        .unwrap()
    };
    let schema = invoke(1, "tools/list", json!({}));
    let delegation = schema["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "bridge_task_delegate")
        .unwrap();
    assert_eq!(
        delegation["inputSchema"]["properties"]["idempotency_key"]["type"],
        "string"
    );

    let arguments = json!({
        "to": "Worker", "task": "Find the result", "done_when": "Result found", "idempotency_key": "result-1",
    });
    let send = |id, arguments| {
        invoke(
            id,
            "tools/call",
            json!({"name": "bridge_task_delegate", "arguments": arguments}),
        )
    };
    assert_eq!(send(2, arguments.clone())["result"]["isError"], false);
    let before = call("GET", &h.url("/api/tasks?open=0"), &h.owner, None);

    let replay = send(3, arguments.clone());
    assert_eq!(replay["result"]["isError"], false, "{replay}");
    let answer: Value =
        serde_json::from_str(replay["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        answer["task"]["id"].as_str().unwrap().replace('-', ""),
        before[0]["id"]
    );
    let mut conflict = arguments;
    conflict["done_when"] = json!("Different result");
    assert_eq!(send(4, conflict)["result"]["isError"], true);
    let after = call("GET", &h.url("/api/tasks?open=0"), &h.owner, None);
    assert_eq!(before, after);
    assert_eq!(after.as_array().unwrap().len(), 1);
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_live_codex_listener_can_read_and_reply_without_a_desktop_queue_turn() {
    use duplex_adapter::mcp::{
        handle,
        tools::{Server, tools},
    };
    let thread = "01a00000-0000-7000-8000-0000000000ed";
    let task = CodexTask {
        thread_id: thread.into(),
        title_text: "Codex live".into(),
        cwd: "/work".into(),
        codex_argv: vec!["duplex-test-no-such-codex".into()],
    };
    let h = harness("live", Participant::Codex(task));
    *h.turn.lock().unwrap() = Turn::of(TurnState::Busy);
    h.adapter.register().unwrap();
    h.adapter.watch_once();
    let server = Server::new(json!({"host":"codex"}));
    server.set(Arc::clone(&h.adapter));
    let invoke = |name: &str, args: Value| {
        let result = handle(
            &server,
            &tools(),
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":args}}),
        )
        .unwrap();
        assert_eq!(result["result"]["isError"], false, "{result}");
        serde_json::from_str::<Value>(result["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let listen = || {
        invoke(
            "bridge_listen",
            json!({"thread_id":thread,"binding_id":h.adapter.binding_id()}),
        )
    };
    assert_eq!(listen()["turn"], "busy");
    let (dm, id) = h.say("in-turn mail");
    assert!(h.adapter.poll_once().unwrap());
    let notice = listen();
    assert_eq!(notice["binding_id"], h.adapter.binding_id());
    assert_eq!(notice["pending"], 1);
    assert!(!notice.to_string().contains("in-turn mail"));
    assert_eq!(h.deliveries(&dm).last().unwrap(), "dispatching");
    h.say_more(&dm, 2, "second message");
    let body = invoke("bridge_receive", json!({}));
    // The MCP interface formats stored IDs as UUIDs. Reply using the
    // exact identifiers a client sees in the foreground receive.
    let message = &body["messages"][0];
    assert_eq!(message["message_id"].as_str().unwrap().replace('-', ""), id);
    assert_eq!(body["messages"][0]["text"], "in-turn mail");
    assert_eq!(body["messages"][1]["text"], "second message");
    assert_eq!(
        h.deliveries(&dm)
            .iter()
            .filter(|s| *s == "consumed")
            .count(),
        2
    );
    let sent = invoke(
        "bridge_send",
        json!({"conversation_id":message["conversation"]["id"],"text":"live reply","reply_to":message["message_id"]}),
    );
    assert_eq!(sent["answered"], true, "{sent}");
    assert!(h.deliveries(&dm).iter().any(|s| s == "responded"));
    assert_eq!(listen()["pending"], 0);
    assert!(h.woken.lock().unwrap().is_empty());
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn twenty_messages_to_a_codex_session_are_one_notice_and_one_read() {
    let task = CodexTask {
        thread_id: "01a00000-0000-7000-8000-00000000000d".into(),
        title_text: "Codex notice".into(),
        cwd: "/work".into(),
        codex_argv: vec!["codex".into()],
    };
    let h = harness("notice", Participant::Codex(task));
    h.adapter.register().unwrap();
    let (dm, _) = h.say("message 1");
    assert!(h.adapter.poll_once().unwrap());
    for n in 2..=20 {
        h.say_more(&dm, n, &format!("message {n}"));
    }
    // The broker keeps the rest behind the delivery the notice waits on: nothing more to wake.
    assert!(!h.adapter.poll_once().unwrap());
    assert_eq!(*h.woken.lock().unwrap(), [NOTICE_LINE]);
    let events = call(
        "GET",
        &h.url(&format!("/api/conversations/{dm}/events")),
        &h.owner,
        None,
    );
    let queued = events
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["type"] == "delivery.changed" && e["payload"]["reason"] == "queued");
    assert!(queued, "accepted with the reason queued: {events}");

    let read = h.adapter.receive(None, None).unwrap();
    assert_eq!(read.len(), 20, "one read drains every queued delivery");
    let texts: Vec<&str> = read.iter().map(|e| e["text"].as_str().unwrap()).collect();
    assert_eq!(texts[0], "message 1");
    assert_eq!(texts[19], "message 20");
    let consumed = call(
        "GET",
        &h.url(&format!("/api/conversations/{dm}/events")),
        &h.owner,
        None,
    )
    .as_array()
    .unwrap()
    .iter()
    .filter(|e| e["type"] == "delivery.changed" && e["payload"]["state"] == "consumed")
    .count();
    assert_eq!(consumed, 20);
    assert_eq!(h.woken.lock().unwrap().len(), 1, "no line after the read");
    assert_eq!(
        h.adapter.status()["notice"],
        "queued",
        "no turn took the line, so the read leaves it queued"
    );
    // The line is still in the thread's queue: the next message waits behind it.
    h.say_more(&dm, 21, "message 21");
    assert!(h.adapter.poll_once().unwrap());
    assert_eq!(h.woken.lock().unwrap().len(), 1);
}
