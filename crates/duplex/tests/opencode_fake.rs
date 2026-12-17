//! Exercise the proxy worker and real broker using a fresh, local process for each request.

#![cfg(target_os = "linux")]

use duplex_adapter::opencode::config::{Backend, Endpoint};
use duplex_adapter::opencode::session::Worker;
use duplex_proto::BrokerClient;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

#[path = "common/broker.rs"]
mod real_broker;

const SERVICE: &str = "it-service-fq";
const BACKEND: &str = r#"
import json, os, subprocess, sys, time, uuid
from pathlib import Path

assert "DUPLEX_BROKER_PYTHON" not in os.environ
assert os.environ["PWD"] == str(Path.cwd())
text = sys.stdin.read()
identity = uuid.uuid4().hex
with open(Path.cwd() / "calls.jsonl", "a") as out:
    out.write(json.dumps([identity, text]) + "\n")
if text.endswith("backend failure"):
    print("failed backend diagnostics", file=sys.stderr)
    sys.exit(7)
if text.endswith("backend timeout"):
    child = subprocess.Popen(
        [sys.executable, "-c", "from pathlib import Path; import time; time.sleep(1.5); Path('escaped').touch()"],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
    )
    Path("descendant").write_text(str(child.pid))
    time.sleep(10)
if sys.argv[1] == "run":
    assert sys.argv[1:] == ["run", "--format", "json", "--model", "fake/free", "--title", "Duplex proxy"]
    assert os.environ["OPENCODE_DB"] == ":memory:"
    assert os.environ["OPENCODE_DISABLE_AUTOUPDATE"] == "1"
    print(json.dumps({"type": "reasoning", "sessionID": identity, "part": {"text": "omit me"}}))
    print(json.dumps({"type": "text", "sessionID": identity, "part": {"text": "answer " + text}}))
else:
    assert sys.argv[1:] == ["free"]
    assert "OPENCODE_DB" not in os.environ
    print("free " + text)
"#;

fn backend(dir: &Path) -> std::path::PathBuf {
    let executable = dir.join("fake-opencode");
    let python = std::env::var("DUPLEX_BROKER_PYTHON").unwrap();
    std::fs::write(&executable, format!("#!{python}\n{BACKEND}")).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    executable
}

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn proxy_worker_runs_one_isolated_call_for_each_group_and_service_delivery() {
    let scratch = real_broker::Scratch::new("stateless-proxy");
    let served = real_broker::serve(&scratch.0);
    let url = &served.url;
    let executable = backend(&scratch.0);
    let broker = BrokerClient::new(url, Duration::from_secs(4));
    let worker = |title: &str, backend| {
        Worker::new(
            Endpoint {
                title: title.into(),
                cwd: scratch.0.clone(),
                backend,
            },
            None,
            broker.clone(),
            real_broker::ENROLL.into(),
            Some(scratch.0.join("bindings")),
            Duration::from_millis(700),
            env!("CARGO_BIN_EXE_duplex").into(),
        )
    };
    let mut open_code = worker(
        "OpenCode proxy",
        Backend::OpenCode {
            executable: executable.clone(),
            model: "fake/free".into(),
        },
    );
    let mut free = worker(
        "Free proxy",
        Backend::Command {
            executable,
            args: vec!["free".into()],
        },
    );
    assert!(!open_code.step().unwrap());
    assert!(!free.step().unwrap());
    let sessions = real_broker::call(
        "GET",
        &format!("{url}/api/service/forge-queue/sessions"),
        SERVICE,
        None,
    );
    let binding = |title| {
        sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["title"] == title)
            .unwrap()["id"]
            .as_str()
            .unwrap()
    };
    let open_code_id = binding("OpenCode proxy");
    let free_id = binding("Free proxy");

    let owner = real_broker::call(
        "POST",
        &format!("{url}/api/device/enroll"),
        "",
        Some(json!({"pairing_code": real_broker::PAIRING, "device_name": "fixture"})),
    );
    let owner = owner["token"].as_str().unwrap();
    let group = real_broker::call(
        "POST",
        &format!("{url}/api/conversations"),
        owner,
        Some(json!({"title": "Fixture group"})),
    );
    let group_id = group["id"].as_str().unwrap();
    for id in [open_code_id, free_id] {
        real_broker::call(
            "POST",
            &format!("{url}/api/conversations/{group_id}/members"),
            owner,
            Some(json!({"binding_id": id})),
        );
    }
    let group_post = |key, text, mode| {
        real_broker::call(
            "POST",
            &format!("{url}/api/conversations/{group_id}/messages"),
            owner,
            Some(json!({"client_message_id": key, "text": text, "mode": mode,
                    "recipients": [open_code_id, free_id]})),
        )
    };
    let first = group_post("one", "group one", "auto");
    let second = group_post("two", "group two", "queue");
    assert_eq!(
        group_post("one", "group one", "auto")["message"]["id"],
        first["message"]["id"]
    );
    let request = |key, text| {
        real_broker::call(
            "POST",
            &format!("{url}/api/service/forge-queue/requests"),
            SERVICE,
            Some(json!({"to": open_code_id, "client_message_id": key, "text": text})),
        )
    };
    for (key, text) in [
        ("service", "service question"),
        ("fail", "backend failure"),
        ("timeout", "backend timeout"),
        ("after", "after failure"),
    ] {
        request(key, text);
    }
    request("service", "service question");

    for _ in 0..6 {
        assert!(open_code.step().unwrap());
    }
    for _ in 0..2 {
        assert!(free.step().unwrap());
    }
    assert!(!open_code.step().unwrap());
    assert!(!free.step().unwrap());
    let events = real_broker::call(
        "GET",
        &format!("{url}/api/conversations/{group_id}/events"),
        owner,
        None,
    );
    for (post, text) in [(first, "group one"), (second, "group two")] {
        let mut replies: Vec<_> = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| {
                event["type"] == "message.accepted"
                    && event["payload"]["parent_id"] == post["message"]["id"]
            })
            .map(|event| event["payload"]["text"].as_str().unwrap().to_owned())
            .collect();
        replies.sort();
        assert_eq!(replies, [format!("answer {text}"), format!("free {text}")]);
    }
    let record = |key| {
        real_broker::call(
            "GET",
            &format!("{url}/api/service/forge-queue/requests/{key}"),
            SERVICE,
            None,
        )
    };
    for (key, text) in [("service", "service question"), ("after", "after failure")] {
        let record = record(key);
        assert_eq!(record["state"], "answered");
        assert_eq!(
            record["answer"]["text"],
            format!(
                "answer [from \"forge-queue\" (service), not Sam]\n[forge-queue request] {text}"
            )
        );
    }
    assert_eq!(record("timeout")["state"], "failed");
    assert_eq!(
        record("timeout")["delivery"]["reason"],
        "the proxy call timed out"
    );
    assert_eq!(record("fail")["state"], "failed");
    assert!(
        record("fail")["delivery"]["reason"]
            .as_str()
            .unwrap()
            .contains("the proxy command failed")
    );

    let descendant: u32 = std::fs::read_to_string(scratch.0.join("descendant"))
        .unwrap()
        .parse()
        .unwrap();
    // The fake descendant has a short life even under the red witness. If it survives the
    // timeout, it writes an observable result after the worker already started the next call.
    std::thread::sleep(Duration::from_millis(1600));
    assert!(
        !scratch.0.join("escaped").exists(),
        "the descendant outlived its delivery"
    );

    assert!(
        !Path::new(&format!("/proc/{descendant}")).exists(),
        "the supervisor must reap its adopted child"
    );

    let calls = std::fs::read_to_string(scratch.0.join("calls.jsonl")).unwrap();
    let runs: Vec<Value> = calls
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let distinct_processes: std::collections::BTreeSet<_> =
        runs.iter().map(|run| run[0].as_str()).collect();
    assert_eq!(runs.len(), 8);
    assert_eq!(distinct_processes.len(), 8);
    assert!(
        runs.iter()
            .all(|run| run[1].as_str().unwrap().lines().count() <= 2)
    );
}

/// A fake of each agent runtime's headless mode: it checks the arguments the proxy passes,
/// reads the prompt on stdin and answers as the runtime does.
const RUNTIME: &str = r#"
import json, os, sys
from pathlib import Path

runtime = Path(sys.argv[0]).name.removeprefix("fake-")
expected = {
    "grok": ["-p", "-", "--output-format", "json"],
    "gemini": ["--output-format", "json"],
    "cursor": ["--print", "--output-format", "text"],
    "devin": ["--print", "--prompt-file", "/dev/stdin", "--process-model", "in-process"],
    "pi": ["--print", "--no-session"],
}[runtime] + ["--extra"]
assert sys.argv[1:] == expected, sys.argv
assert (os.environ.get("GROK_DISABLE_AUTOUPDATER") == "1") == (runtime == "grok")
text = open("/dev/stdin").read() if runtime == "devin" else sys.stdin.read()
answer = f"{runtime} {text}"
if runtime == "grok":
    print(json.dumps({"text": answer, "sessionId": "s-1", "stopReason": "end_turn"}))
elif runtime == "gemini":
    print(json.dumps({"response": answer, "stats": {}}))
else:
    print(answer)
"#;

#[test]
#[ignore = "needs the real broker: DUPLEX_BROKER_PYTHON"]
fn a_runtime_endpoint_runs_its_headless_mode_once_per_delivery_and_registers_as_its_runtime() {
    use duplex_adapter::identity::Runtime;
    let scratch = real_broker::Scratch::new("runtime-proxy");
    let served = real_broker::serve(&scratch.0);
    let url = &served.url;
    let python = std::env::var("DUPLEX_BROKER_PYTHON").unwrap();
    let broker = BrokerClient::new(url, Duration::from_secs(4));
    let mut workers: Vec<(Runtime, Worker)> = Runtime::ALL
        .into_iter()
        .map(|runtime| {
            let executable = scratch.0.join(format!("fake-{}", runtime.name()));
            std::fs::write(&executable, format!("#!{python}\n{RUNTIME}")).unwrap();
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
            let worker = Worker::new(
                Endpoint {
                    title: format!("{} proxy", runtime.label()),
                    cwd: scratch.0.clone(),
                    backend: Backend::Runtime {
                        runtime,
                        executable,
                        args: vec!["--extra".into()],
                    },
                },
                None,
                broker.clone(),
                real_broker::ENROLL.into(),
                Some(scratch.0.join("bindings")),
                Duration::from_secs(20),
                env!("CARGO_BIN_EXE_duplex").into(),
            );
            (runtime, worker)
        })
        .collect();
    for (_, worker) in &mut workers {
        assert!(!worker.step().unwrap());
    }
    let owner = real_broker::call(
        "POST",
        &format!("{url}/api/device/enroll"),
        "",
        Some(json!({"pairing_code": real_broker::PAIRING, "device_name": "fixture"})),
    );
    let owner = owner["token"].as_str().unwrap();
    let sessions = real_broker::call("GET", &format!("{url}/api/sessions"), owner, None);
    let ids: Vec<String> = workers
        .iter()
        .map(|(runtime, _)| {
            let found = sessions
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["title"] == format!("{} proxy", runtime.label()))
                .unwrap();
            assert_eq!(found["provider"], runtime.name());
            assert_eq!(found["capabilities"]["proxy_only"], true);
            found["id"].as_str().unwrap().to_owned()
        })
        .collect();
    let group = real_broker::call(
        "POST",
        &format!("{url}/api/conversations"),
        owner,
        Some(json!({"title": "Runtime group"})),
    );
    let group_id = group["id"].as_str().unwrap();
    for id in &ids {
        real_broker::call(
            "POST",
            &format!("{url}/api/conversations/{group_id}/members"),
            owner,
            Some(json!({"binding_id": id})),
        );
    }
    let post = real_broker::call(
        "POST",
        &format!("{url}/api/conversations/{group_id}/messages"),
        owner,
        Some(json!({"client_message_id": "nonce", "text": "nonce-7f3a", "recipients": ids})),
    );
    for (_, worker) in &mut workers {
        assert!(worker.step().unwrap());
        assert!(!worker.step().unwrap());
    }
    let events = real_broker::call(
        "GET",
        &format!("{url}/api/conversations/{group_id}/events"),
        owner,
        None,
    );
    let mut replies: Vec<String> = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| {
            e["type"] == "message.accepted" && e["payload"]["parent_id"] == post["message"]["id"]
        })
        .map(|e| e["payload"]["text"].as_str().unwrap().to_owned())
        .collect();
    replies.sort();
    let mut expected: Vec<String> = Runtime::ALL
        .iter()
        .map(|r| format!("{} nonce-7f3a", r.name()))
        .collect();
    expected.sort();
    assert_eq!(replies, expected);
}
