//! A session keeps its binding across a context reset and a second adapter, against a broker
//! double that holds the real broker's token rule: an active session registers again only with its
//! current token or after the owner released it (409 otherwise), and any call with a token the
//! broker no longer holds answers 403.
//!
//! The incident behind it (2026-11-28): a session's shell started `duplex mcp` to list its tools.
//! That process had the session's own id, presented the stored token, registered and rotated it;
//! the adapter serving the session then got 403, registered again with the copy it held in memory,
//! and was refused 409 for good.

use duplex_adapter::adapter::Adapter;
use duplex_adapter::config::AdapterConfig;
use duplex_adapter::identity::{Participant, SessionIdentity};
use duplex_adapter::runtime::Exit;
use duplex_adapter::watch::{Event, Source, Turn, TurnState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SESSION: &str = "s-reset-1";

/// What the double holds: the one binding, its current token, and what it was asked.
#[derive(Default)]
struct Held {
    token: Option<String>,
    lease: u64,
    released: bool,
    /// The owner retired the session: every authenticated call answers 410, which ends `serve`.
    retired: bool,
    /// Registrations taken, with the token each presented.
    registered: Vec<String>,
    refused: usize,
    recover_asked: usize,
    /// Claims answered under the current token.
    claims: usize,
    /// Every notices read, by path and query.
    notices_asked: Vec<String>,
    /// How long a registration's answer waits after the double counted it, as a slow network or
    /// a loaded host does: the gap in which the broker holds a registration the adapter has not
    /// yet stored.
    answer_delay: Duration,
}

struct Broker {
    url: String,
    held: Arc<Mutex<Held>>,
}

impl Broker {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let held = Arc::new(Mutex::new(Held::default()));
        let shared = Arc::clone(&held);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let mut length = 0usize;
                let mut bearer = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                    if lower.starts_with("authorization:") {
                        bearer = line["authorization:".len()..]
                            .trim()
                            .trim_start_matches("Bearer ")
                            .to_owned();
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                let path = first.split_whitespace().nth(1).unwrap_or("").to_owned();
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let (status, reply, delay) = {
                    let mut held = shared.lock().unwrap();
                    let (status, reply) = answer(&mut held, &path, &bearer, &body);
                    let delay = if path == "/api/adapter/register" {
                        held.answer_delay
                    } else {
                        Duration::ZERO
                    };
                    (status, reply, delay)
                };
                std::thread::sleep(delay);
                let reply = reply.to_string();
                let _ = write!(
                    &stream,
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        Self { url, held }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap()
    }

    /// Registers the session as another process would, presenting `token`; the new token.
    fn register_as_another(&self, token: &str) -> Option<String> {
        let body = json!({"native_id": SESSION, "current_token": token});
        let (status, reply) = answer(&mut self.held(), "/api/adapter/register", "enroll", &body);
        (status == 201).then(|| reply["token"].as_str().unwrap().to_owned())
    }
}

fn answer(held: &mut Held, path: &str, bearer: &str, body: &Value) -> (u16, Value) {
    match path {
        "/api/adapter/register" => {
            assert_eq!(
                bearer, "enroll",
                "registration carries the enrollment token"
            );
            assert_eq!(body["native_id"], SESSION);
            let presented = body["current_token"].as_str().unwrap_or("").to_owned();
            let proven = held.token.as_deref() == Some(presented.as_str()) && !presented.is_empty();
            if held.token.is_some() && !proven && !held.released {
                held.refused += 1;
                return (
                    409,
                    json!({"error": "conflict", "detail": "this session is already registered: present its current adapter token, or the owner releases it first"}),
                );
            }
            held.lease += 1;
            held.released = false;
            let token = format!("token-{}", held.lease);
            held.token = Some(token.clone());
            held.registered.push(presented);
            (
                201,
                json!({"token": token, "binding": {"id": "b1", "title": "Builder"}, "owner_name": "Sam"}),
            )
        }
        "/api/adapter/recover" => {
            assert_eq!(
                bearer, "enroll",
                "a recovery request carries the enrollment token"
            );
            held.recover_asked += 1;
            (
                200,
                json!({"binding_id": "b1", "state": "requested", "notified": held.recover_asked == 1, "owner_name": "Sam"}),
            )
        }
        _ if held.retired => (
            410,
            json!({"detail": "this session was retired by its owner"}),
        ),
        _ if held.token.as_deref() != Some(bearer) || held.released => (
            403,
            json!({"detail": "unknown or superseded adapter token"}),
        ),
        "/api/adapter/stream" => (404, json!({"detail": "Not Found"})),
        "/api/adapter/claim" => {
            held.claims += 1;
            (200, json!({}))
        }
        p if p.starts_with("/api/adapter/notices") => {
            held.notices_asked.push(p.to_owned());
            (200, json!({"senders": [], "notices": []}))
        }
        _ => (200, json!({})),
    }
}

/// A folder that is removed when the test ends, panics included.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("duplex-reset-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Idle;

impl Source for Idle {
    fn sample(&mut self) -> (Turn, Vec<Event>) {
        (Turn::of(TurnState::Idle), Vec::new())
    }

    fn peek_turn(&mut self) -> Turn {
        Turn::of(TurnState::Idle)
    }
}

/// An adapter process for the session, its tokens kept in `dir`'s `bindings` folder as
/// `adapter.json` beside it would put them.
fn adapter(broker: &Broker, dir: &Path) -> Arc<Adapter> {
    let env = HashMap::from([
        ("CLAUDE_CODE_SESSION_ID".to_owned(), SESSION.to_owned()),
        (
            "CLAUDE_CODE_MESSAGING_SOCKET".to_owned(),
            dir.join("none.sock").display().to_string(),
        ),
        ("CLAUDE_CODE_MESSAGING_TOKEN".to_owned(), "inbox".to_owned()),
    ]);
    let identity = Participant::Claude(SessionIdentity::from_env(&env).expect("a session"));
    let config = AdapterConfig {
        broker_url: broker.url.clone(),
        enrollment_token: "enroll".to_owned(),
        poll_seconds: 0.05,
        token_dir: Some(dir.join("bindings")),
    };
    Arc::new(Adapter::with_parts(
        config,
        identity,
        dir.to_path_buf(),
        Box::new(Idle),
        Box::new(|_| Ok(Exit::clean())),
    ))
}

/// Runs `serve` on its own thread, as `duplex mcp` does.
fn serving(adapter: &Arc<Adapter>) -> std::thread::JoinHandle<()> {
    let adapter = Arc::clone(adapter);
    std::thread::spawn(move || adapter.serve())
}

/// Waits up to 10 s for `done`, checking every 20 ms.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn stop(broker: &Broker, server: std::thread::JoinHandle<()>) {
    broker.held().retired = true;
    server.join().unwrap();
}

#[test]
fn a_second_adapter_for_the_same_session_never_takes_its_binding() {
    let scratch = Scratch::new("second");
    let broker = Broker::start();
    let serving_adapter = adapter(&broker, &scratch.0);
    let server = serving(&serving_adapter);
    until("the first registration", || {
        broker.held().registered.len() == 1
    });

    // A `duplex mcp` the session's shell starts has the session's id and the stored token.
    let probe = adapter(&broker, &scratch.0);
    let refused = probe
        .register()
        .expect_err("the second adapter does not register");
    assert!(
        refused
            .to_string()
            .contains("another duplex adapter on this machine serves this session"),
        "{refused}"
    );
    drop(probe);
    let before = broker.held().claims;
    until("claims under the first token", || {
        broker.held().claims >= before + 5
    });
    {
        let held = broker.held();
        assert_eq!(held.registered.len(), 1, "the binding was registered once");
        assert_eq!(held.refused, 0);
    }
    let status = serving_adapter.status();
    assert_eq!(status["registered"], true, "{status}");
    assert_eq!(status["binding_id"], "b1");
    stop(&broker, server);
}

/// The token files `dir`'s adapters stored.
fn stored_tokens(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir.join("bindings"))
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "token"))
                .collect()
        })
        .unwrap_or_default()
}

/// The cause of the 2026-11-28 intermittent failure of the test below: the broker has counted a
/// registration before its answer reaches the adapter, and the adapter stores the token only after
/// reading that answer. Waiting for the broker's count is no proof the token file exists; the
/// adapter's own `registered` is, as it is set after the token is stored.
#[test]
fn the_broker_counts_a_registration_before_the_adapter_stores_its_token() {
    let scratch = Scratch::new("count-first");
    let broker = Broker::start();
    broker.held().answer_delay = Duration::from_millis(300);
    let serving_adapter = adapter(&broker, &scratch.0);
    let server = serving(&serving_adapter);
    until("the broker's count", || broker.held().registered.len() == 1);
    assert_eq!(
        stored_tokens(&scratch.0),
        Vec::<PathBuf>::new(),
        "counted, not yet stored"
    );
    assert_eq!(serving_adapter.status()["registered"], false);
    until("the adapter registered", || {
        serving_adapter.status()["registered"] == true
    });
    assert_eq!(
        stored_tokens(&scratch.0).len(),
        1,
        "stored before it reports itself registered"
    );
    stop(&broker, server);
}

#[test]
fn a_stored_token_newer_than_the_one_in_memory_wins_the_registration_after_a_403() {
    let scratch = Scratch::new("newer");
    let broker = Broker::start();
    // The gap between the broker's count and the stored token, held open so the wait below is
    // proven to cover it.
    broker.held().answer_delay = Duration::from_millis(300);
    let serving_adapter = adapter(&broker, &scratch.0);
    let server = serving(&serving_adapter);
    // The broker counts a registration when it answers; the adapter stores the token after it reads the
    // answer and reports itself registered after that, so the file is in place only from then.
    until("the first registration and its stored token", || {
        serving_adapter.status()["registered"] == true
    });
    assert_eq!(broker.held().registered.len(), 1);

    // What the stray process did on 2026-11-28: it presented the stored token, registered, and
    // stored the token it was given. The serving adapter's copy in memory is now superseded.
    let tokens = stored_tokens(&scratch.0);
    let [file] = &tokens[..] else {
        panic!("one stored token: {tokens:?}");
    };
    let current = std::fs::read_to_string(file).unwrap();
    let rotated = broker.register_as_another(current.trim()).expect("taken");
    std::fs::write(file, &rotated).unwrap();

    until("a registration with the stored token", || {
        broker.held().registered.len() == 3
    });
    let held_now = broker.held().registered.clone();
    assert_eq!(held_now[2], rotated, "it presented the stored token");
    until("registered again", || {
        serving_adapter.status()["registered"] == true
    });
    let before = broker.held().claims;
    until("claims after it", || broker.held().claims >= before + 3);
    assert_eq!(serving_adapter.status()["binding_id"], "b1");
    stop(&broker, server);
}

#[test]
fn a_restart_after_a_context_reset_takes_the_binding_back_with_the_stored_token() {
    let scratch = Scratch::new("restart");
    let broker = Broker::start();
    let before_reset = adapter(&broker, &scratch.0);
    before_reset.register().expect("registered");
    drop(before_reset); // the MCP server exits: its lock goes with it

    let after_reset = adapter(&broker, &scratch.0);
    after_reset.register().expect("registered again");
    let held = broker.held();
    assert_eq!(
        held.registered,
        ["", "token-1"],
        "the second presented the first's token"
    );
    assert_eq!(held.refused, 0);
    drop(held);
    assert_eq!(after_reset.status()["binding_id"], "b1");
}

#[test]
fn a_session_that_lost_its_token_asks_the_owner_and_registers_only_after_release() {
    let scratch = Scratch::new("lost");
    let broker = Broker::start();
    // The binding is held under a token this machine never stored.
    let other = broker.register_as_another("").expect("first registration");
    let lost = adapter(&broker, &scratch.0);
    let server = serving(&lost);
    until("a recovery request", || broker.held().recover_asked == 1);
    until("the request in bridge_status", || {
        lost.status()["recovery"]["state"] == "requested"
    });
    let status = lost.status();
    assert_eq!(status["registered"], false);
    assert!(
        status["recovery"]["detail"]
            .as_str()
            .unwrap()
            .contains("Sam was asked in the Duplex broker conversation to release it"),
        "{status}"
    );
    until("more refused registrations", || broker.held().refused >= 2);
    {
        let held = broker.held();
        assert_eq!(held.token.as_deref(), Some(other.as_str()), "nothing moved");
        assert_eq!(held.registered.len(), 1);
        assert_eq!(held.recover_asked, 1, "asked once");
    }

    broker.held().released = true; // the owner releases the session
    until("registered after the release", || {
        lost.status()["registered"] == true
    });
    assert_eq!(lost.status()["recovery"], Value::Null);
    assert_eq!(lost.status()["binding_id"], "b1");
    stop(&broker, server);
}

/// `bridge_notices` reads on demand: a list without a sender, a sender's page with `after` only when
/// given, and a name outside the broker's service rule is refused before any call.
#[test]
fn notices_are_read_by_asking_and_a_name_outside_the_service_rule_is_never_sent() {
    let scratch = Scratch::new("notices");
    let broker = Broker::start();
    let session = adapter(&broker, &scratch.0);
    session.register().unwrap();
    session.notices(None, None, 20).unwrap();
    session.notices(Some("forge-queue"), None, 20).unwrap();
    session.notices(Some("forge-queue"), Some(7), 5).unwrap();
    for name in ["..", "../owner", "Forge", "-queue", "", &"q".repeat(41)] {
        let refused = session.notices(Some(name), None, 20).expect_err(name);
        assert!(
            refused.to_string().contains("is not a sender's name"),
            "{refused}"
        );
    }
    assert_eq!(
        broker.held().notices_asked,
        [
            "/api/adapter/notices",
            "/api/adapter/notices/forge-queue?limit=20",
            "/api/adapter/notices/forge-queue?limit=5&after=7",
        ]
    );
    assert_eq!(broker.held().claims, 0, "reading notices claims nothing");
}

/// The 2026-12-04 incident: the Codex app-server started a second `duplex mcp` for a thread and
/// kept the first alive, which held the session's lock while nothing called it; the thread's calls
/// reached the second, which was refused. The process the client calls takes the session over:
/// the holder lets go at its next watch, the caller registers with the stored token, and the
/// holder, superseded, does not register again until it is called.
#[test]
fn the_process_the_client_calls_takes_the_session_over_from_one_nobody_calls() {
    let scratch = Scratch::new("takeover");
    let broker = Broker::start();
    let stale = adapter(&broker, &scratch.0);
    stale.spawn();
    until("the first registration", || {
        stale.status()["registered"] == true
    });

    let called = adapter(&broker, &scratch.0);
    called
        .answer_call()
        .expect("the called process takes the session over");
    assert_eq!(called.status()["registered"], true);
    assert_eq!(
        broker.held().registered,
        ["", "token-1"],
        "it presented the token the holder stored"
    );
    until("the holder superseded", || {
        stale.status()["registered"] == false
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        broker.held().registered.len(),
        2,
        "the superseded holder does not take the session back by itself"
    );

    // Called again, the first process takes it back the same way.
    called.spawn();
    stale.answer_call().expect("taken back when called");
    assert_eq!(broker.held().registered.len(), 3);
    assert_eq!(broker.held().refused, 0);
}

/// A process the client has not called (a shell's `duplex mcp`) asks for nothing, and a holder
/// that does not let go within the wait leaves the caller refused with the holder named.
#[test]
fn a_holder_that_never_watches_leaves_the_caller_refused_after_the_wait() {
    let scratch = Scratch::new("no-yield");
    let broker = Broker::start();
    let holder = adapter(&broker, &scratch.0);
    holder.register().expect("registered");
    let bindings = scratch.0.join("bindings");
    let markers: Vec<_> = std::fs::read_dir(&bindings)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "holder"))
        .collect();
    assert_eq!(
        markers.len(),
        1,
        "the holder publishes its PID beside the lock"
    );
    assert_eq!(
        std::fs::read_to_string(&markers[0]).unwrap(),
        std::process::id().to_string(),
        "the PID can be read without opening the locked file"
    );
    let started = Instant::now();
    let refused = adapter(&broker, &scratch.0)
        .answer_call()
        .expect_err("refused: the holder runs no watch");
    assert!(
        started.elapsed() >= duplex_adapter::adapter::lock::TAKEOVER_WAIT,
        "it waited for the holder"
    );
    let text = refused.to_string();
    assert!(
        text.contains(&format!("process {} holds", std::process::id()))
            && text.contains("did not let go"),
        "{text}"
    );
    let leftover: Vec<PathBuf> = std::fs::read_dir(scratch.0.join("bindings"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "takeover"))
        .collect();
    assert!(
        leftover.is_empty(),
        "the request is withdrawn: {leftover:?}"
    );
    assert_eq!(broker.held().registered.len(), 1);
    drop(holder);
    assert!(!markers[0].exists(), "releasing the lock clears its PID");
}
