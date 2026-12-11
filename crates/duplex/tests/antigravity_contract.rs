//! The real CLI entrypoints against a synthetic native executable and a recording broker.
//! This test never runs Antigravity, contacts a live service or uses an account credential.
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ID: &str = "6debe8a7-ba92-4886-a696-42d59ceacd46";
const TOKEN: &str = "synthetic-binding-token";

struct Fixture {
    root: PathBuf,
    child: Option<Child>,
}
impl Fixture {
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_duplex"));
        command
            .env_clear()
            .env("HOME", &self.root)
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8");
        // The native child must not inherit even these synthetic API credentials.
        command
            .env("GOOGLE_API_KEY", "synthetic-forbidden")
            .env("ANTHROPIC_API_KEY", "synthetic-forbidden");
        command
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{}", child.id())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(pid) = fs::read_to_string(self.root.join("native.pid"))
            && pid.trim().parse::<u32>().is_ok()
        {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{}", pid.trim())])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn read_request(stream: &TcpStream) -> (String, String, Value) {
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut input = BufReader::new(stream);
    let mut first = String::new();
    input.read_line(&mut first).unwrap();
    let mut size = 0;
    let mut auth = String::new();
    loop {
        let mut line = String::new();
        assert!(input.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            size = value.trim().parse::<usize>().unwrap();
        }
        if line.to_ascii_lowercase().starts_with("authorization:") {
            auth = line.split_once(':').unwrap().1.trim().to_owned();
        }
    }
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (
        first.split_whitespace().nth(1).unwrap().to_owned(),
        auth,
        body,
    )
}
fn answer(mut stream: TcpStream, status: u16, body: Value) {
    let body = body.to_string();
    write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}

#[test]
fn antigravity_cli_registers_acknowledges_and_replies_without_api_fallback() {
    let root = std::env::temp_dir().join(format!("agy-contract-{}", std::process::id()));
    fs::create_dir_all(root.join(".duplex-chat")).unwrap();
    let mut fixture = Fixture { root, child: None };
    let native = fixture.root.join("native-fixture");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write(&native,format!(r##"#!/bin/sh
if [ "${{GOOGLE_API_KEY+x}}" = x ] || [ "${{ANTHROPIC_API_KEY+x}}" = x ]; then exit 99; fi
printf '%s\n' "$@" >> native-args
case " $* " in
 *' usage --help '*) printf '%s\n' 'Usage: agy usage [flags]' '  --json JSON output'; exit 0 ;;
 *' usage --json '*|*' /usage '*)
  if [ ! -e quota-collection-started ]; then
   : > quota-collection-started
   /bin/bash -c 'exec 3<>/dev/tcp/127.0.0.1/$1; printf "GET /quota-collect HTTP/1.1\r\n\r\n" >&3; IFS= read -r status <&3' _ {port} || exit 90
  fi
  case " $* " in
   *' usage --json '*) printf '%s\n' '{{"status":"SUCCESS","command":{{"name":"usage","data":{{"groups":[{{"name":"Gemini Models","buckets":[{{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.999,"reset_time":"2099-01-01T00:00:00Z"}},{{"id":"gemini-5h","window":"5h","remaining_fraction":1}}]}}]}}}}}}' ;;
   *) printf 'Gemini Models\tWeekly Limit Remaining\t99.9%%\t2099-01-01T00:00:00Z\nGemini Models\tFive Hour Limit Remaining\t100%%\t1970-01-01T00:00:00Z\n' ;;
  esac
  exit 0 ;;
esac
for arg in "$@"; do
 if [ "$arg" = --version ]; then printf '1.5.20\n'; exit 0; fi
 if [ "$arg" = --help ]; then
  printf '%s\n' 'Usage of agy:' '  --settings session settings' '  --model model' '  --sandbox terminal sandbox' '  --input-format text, stream-json' '  --output-format text, stream-json' '  --conversation resume by ID' '  --print one prompt' '  --print-timeout time limit' 'Available subcommands:' '  usage           Show account quota usage' >&2
  exit 0
 fi
done
printf '%s\n' "$$" > native.pid
/bin/sleep 60 &
printf '%s\n' "$!" > native-background.pid
printf '%s\n' '{{"event":"init","conversation_id":"{ID}","init":{{"model":"gemini-3.8-flash-low","permission_mode":"request-review"}}}}'
n=0
while IFS= read -r line; do
 n=$((n+1))
 printf '%s\n' "$line" >> native-inputs
 printf '%s\n' '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"RUNNING"}}}}'
 printf '%s\n' '{{"event":"step_update","step_update":{{"conversation_id":"{ID}","step_type":"user_input","state":"DONE"}}}}'
 printf '%s\n' '{{"event":"step_update","step_update":{{"step_type":"agent_response","state":"RUNNING"}}}}'
 printf '{{"event":"result","result":{{"conversation_id":"{ID}","status":"SUCCESS","response":"native-answer-%s","num_turns":%s}}}}\n' "$n" "$n"
done
"##)).unwrap();
    fs::set_permissions(&native, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(fixture.root.join(".duplex-chat/adapter.json"),json!({"broker_url":format!("http://{}",listener.local_addr().unwrap()),"enrollment_token":"synthetic-enrollment","poll_seconds":0.2}).to_string()).unwrap();
    fs::write(fixture.root.join(".duplex-chat/antigravity.json"),json!({"title":"Synthetic native controller","cwd":fixture.root,"model":"gemini-3.8-flash-low","binary":native,"quota_url":format!("http://127.0.0.1:{port}/quota-publish")}).to_string()).unwrap();
    fixture.child = Some(fixture.command().arg("antigravity").spawn().unwrap());
    let mut registered = false;
    let mut claimed = 0;
    let mut accepted = Vec::new();
    let mut replies = Vec::new();
    let mut refused = false;
    let mut responded = Vec::new();
    let mut seq = 0;
    let mut released = false;
    let mut collection = None;
    let mut publication = None;
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        if fixture
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_some()
        {
            break;
        }
        let (stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        let (path, auth, body) = read_request(&stream);
        if path == "/quota-collect" {
            assert!(auth.is_empty());
            assert!(collection.replace(stream).is_none());
            continue;
        }
        if path == "/quota-publish" {
            assert!(auth.is_empty());
            assert_eq!(body["source"], "native-cli");
            assert_eq!(body["windows"][0]["remaining_pct"], 99.9);
            assert!(publication.replace(stream).is_none());
            continue;
        }
        if path == "/api/adapter/register" {
            assert_eq!(auth, "Bearer synthetic-enrollment");
            assert!(!registered);
            assert_eq!(body["provider"], "antigravity");
            assert_eq!(body["native_id"], ID);
            assert_eq!(body["endpoint_ref"], "antigravity-native-stream");
            assert_eq!(body["current_token"], "");
            assert_eq!(body["capabilities"]["receive_messages"], "verified");
            assert_eq!(body["capabilities"]["publish_replies"], "verified");
            assert_eq!(body["capabilities"]["resume_history"], "verified");
            assert_eq!(body["capabilities"]["send_modes"], json!(["auto", "queue"]));
            for key in ["attach_live", "steer", "interrupt", "relay_approvals"] {
                assert_eq!(body["capabilities"][key], "unsupported");
            }
            assert_eq!(body["adapter"]["runtime"]["antigravity"], "1.5.20");
            registered = true;
            answer(
                stream,
                201,
                json!({"token":TOKEN,"binding":{"id":"synthetic-binding"},"owner_id":"owner","owner_name":"Owner","broker_version":"0.16.0"}),
            );
            continue;
        }
        assert!(registered);
        assert_eq!(auth, format!("Bearer {TOKEN}"));
        match path.as_str() {
            "/api/adapter/deliveries?state=dispatching,accepted" => answer(stream, 200, json!([])),
            "/api/adapter/claim" => {
                assert_eq!(body["turn"]["state"], "idle");
                let current = body["turn"]["seq"].as_u64().unwrap();
                assert!(current > seq);
                seq = current;
                if (claimed == 0 && collection.is_none()) || (claimed == 1 && publication.is_none())
                {
                    answer(stream, 200, json!({}));
                    continue;
                }
                if claimed == 3 {
                    released = true;
                    answer(stream, 410, json!({"detail":"fixture released"}));
                    continue;
                }
                let actor = match claimed {
                    0 => json!({"kind":"service","id":"mission-bridge"}),
                    1 => json!({"kind":"binding","id":"peer"}),
                    _ => json!({"kind":"binding","id":"broker"}),
                };
                answer(
                    stream,
                    200,
                    json!({"delivery":{"id":format!("d{claimed}")},"message":{"id":format!("m{claimed}"),"text":format!("request-{claimed}"),"actor":actor,"from":{"title":"Peer builder"}},"conversation":{"id":format!("c{claimed}"),"kind":"group"}}),
                );
                claimed += 1;
            }
            "/api/adapter/turn" => {
                assert_eq!(body["state"], "busy");
                let current = body["seq"].as_u64().unwrap();
                assert!(current > seq);
                seq = current;
                answer(stream, 200, json!({}));
            }
            "/api/adapter/messages" => {
                let i = replies.len();
                assert!(accepted.contains(&format!("d{i}")));
                assert_eq!(body["conversation_id"], format!("c{i}"));
                assert_eq!(body["parent_id"], format!("m{i}"));
                assert_eq!(body["client_message_id"], format!("reply-d{i}"));
                assert_eq!(body["text"], format!("native-answer-{}", i + 1));
                // The service's request goes to the owner; a session's goes back to it, and when the
                // owner's controls refuse that (the second session), the same reply reaches the owner.
                let want = match i {
                    1 => json!(["peer"]),
                    2 if !refused => json!(["broker"]),
                    _ => Value::Null,
                };
                assert_eq!(body["recipients"], want, "reply {i}");
                if i == 2 && !refused {
                    refused = true;
                    answer(stream, 403, json!({"detail":"the owner paused this group"}));
                    continue;
                }
                replies.push(body);
                // The second session's fallback finds its key already used, as after a retry whose
                // addressed post was stored before the refusal: the delivery must still complete.
                let code = if i == 2 { 409 } else { 201 };
                answer(stream, code, json!({}));
            }
            path if path.starts_with("/api/adapter/deliveries/") => {
                assert_eq!(body["native_turn_id"], ID);
                let id = path.split('/').nth(4).unwrap().to_owned();
                match body["state"].as_str().unwrap() {
                    "accepted" => {
                        let inputs =
                            fs::read_to_string(fixture.root.join("native-inputs")).unwrap();
                        assert!(inputs.lines().count() > accepted.len());
                        accepted.push(id);
                    }
                    "responded" => {
                        assert!(replies.len() > responded.len());
                        if id == "d0" {
                            answer(
                                collection.take().expect("quota collection still pending"),
                                200,
                                json!({}),
                            );
                        } else if id == "d1" {
                            answer(
                                publication.take().expect("quota publication still pending"),
                                200,
                                json!({}),
                            );
                        }
                        responded.push(id);
                    }
                    state => panic!("unexpected delivery state {state}"),
                };
                answer(stream, 200, json!({}));
            }
            _ => panic!("unexpected broker route {path}"),
        }
    }
    assert!(
        released,
        "CLI stalled during quota work or did not complete the broker contract"
    );
    assert_eq!(accepted, ["d0", "d1", "d2"]);
    assert_eq!(responded, ["d0", "d1", "d2"]);
    assert_eq!(replies.len(), 3);
    assert!(refused, "the refused addressed reply was never tried");
    let exit_until = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = fixture.child.as_mut().unwrap().try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < exit_until,
            "native controller did not drain"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
    // Native hooks/tools can retain stdout after their parent exits. The controller
    // must drain its own process group before reporting a clean release.
    #[cfg(target_os = "linux")]
    {
        let pid = fs::read_to_string(fixture.root.join("native-background.pid")).unwrap();
        let running = fs::read_to_string(format!("/proc/{}/stat", pid.trim())).is_ok_and(|s| {
            s.rsplit_once(") ")
                .is_some_and(|(_, tail)| !tail.starts_with('Z'))
        });
        assert!(!running, "native descendant retained stdout after release");
    }
    let inputs: Vec<Value> = fs::read_to_string(fixture.root.join("native-inputs"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(inputs.len(), 3);
    assert_eq!(
        inputs[0]["message"]["content"],
        "[from \"mission-bridge\" (service), not Owner]\nrequest-0"
    );
    assert_eq!(
        inputs[1]["message"]["content"],
        "[from \"Peer builder\" (session), not Owner]\nrequest-1"
    );
    let state: Value = serde_json::from_slice(
        &fs::read(fixture.root.join(".duplex-chat/antigravity-session.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(state["native_id"], ID);
    assert_eq!(inputs[2]["message"]["content"], "request-2");
    assert_eq!(state["last_turn"], 3);
    assert_eq!(state["pending"], false);
    assert_eq!(state["token"], TOKEN);
    let quota = fixture
        .command()
        .args(["antigravity", "quota"])
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(quota.status.success());
    let quota: Value = serde_json::from_slice(&quota.stdout).unwrap();
    assert_eq!(quota["provider"], "antigravity");
    assert_eq!(quota["windows"][0]["remaining_pct"], 99.9);
    assert_eq!(
        quota["windows"][0]["used_pct"].as_f64().unwrap(),
        100.0 - 99.9
    );
    assert_eq!(quota["windows"][1]["resets_at"], Value::Null);
    let args = fs::read_to_string(fixture.root.join("native-args")).unwrap();
    assert_eq!(args.lines().filter(|line| *line == "--json").count(), 2);
    assert!(!args.lines().any(|line| line == "/usage"));
    let settings: Vec<Value> = args
        .lines()
        .filter(|l| l.starts_with('{'))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(settings.len() >= 3);
    for settings in settings {
        assert_eq!(settings["useG1Credits"], false);
        assert_eq!(settings["toolPermission"], "request-review");
        assert_eq!(settings["enableTerminalSandbox"], true);
    }
}
