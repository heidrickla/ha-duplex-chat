use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

// Process fixtures share a barrier: concurrent fork/exec can temporarily retain
// another fixture's open executable or lock before close-on-exec runs.
static PROCESS_FIXTURES: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "duplex-agy-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn spec(&self) -> Spec {
        Spec {
            title: "Antigravity fixture".into(),
            cwd: self.0.clone(),
            model: "gemini-3.8-flash-low".into(),
            binary: std::env::current_exe().unwrap(),
            native_home: Some(self.0.clone()),
            quota_url: None,
            trust_memory: false,
        }
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn launch_enforces_subscription_billing_and_native_permissions() {
    let dir = Workspace::new();
    let spec = dir.spec();
    spec.validate().unwrap();
    let command = spec.command();
    let args: Vec<_> = command.get_args().map(|a| a.to_str().unwrap()).collect();
    let settings: Value = serde_json::from_str(args[1]).unwrap();
    assert_eq!(
        settings,
        json!({"useG1Credits":false,"toolPermission":"request-review","enableTerminalSandbox":true})
    );
    assert!(args.contains(&"--sandbox"));
    assert!(
        !args
            .iter()
            .any(|a| a.contains("skip-permission") || a.contains("api-key"))
    );
    for (key, _) in command.get_envs() {
        assert!(!key.to_string_lossy().to_uppercase().contains("TOKEN"));
    }
    let mut trusted = spec.clone();
    trusted.trust_memory = true;
    let trusted_command = trusted.command();
    let trusted_settings: Value =
        serde_json::from_str(trusted_command.get_args().nth(1).unwrap().to_str().unwrap()).unwrap();
    assert_eq!(
        trusted_settings["permissions"],
        json!({"allow":["mcp(agent_memory/*)"]})
    );
    let mut other_settings = trusted_settings.as_object().unwrap().clone();
    other_settings.remove("permissions");
    assert_eq!(Value::Object(other_settings), settings);
    let decoded: Spec = serde_json::from_value(
        json!({"title":spec.title,"cwd":spec.cwd,"binary":spec.binary,"model":spec.model}),
    )
    .unwrap();
    assert!(
        !decoded.trust_memory,
        "legacy configs do not silently grant MCP access"
    );
    for model in ["claude-5.5", "", "gemini-x --api-key", "gpt-4"] {
        let mut invalid = spec.clone();
        invalid.model = model.into();
        assert!(invalid.validate().is_err(), "{model}");
    }
    for model in ["gemini-3.8-flash-low", "gpt-oss-120b-medium"] {
        let mut allowed = spec.clone();
        allowed.model = model.into();
        assert!(allowed.validate().is_ok());
    }
}

#[test]
fn measured_stream_keeps_native_input_and_result_identity_distinct() {
    let id = "6debe8a7-ba92-4886-a696-42d59ceacd46";
    assert!(native::native_id(id));
    assert!(!native::native_id("invented-session"));
    let input=Event::parse(json!({"event":"step_update","step_update":{"conversation_id":id,"step_index":0,"state":"DONE","step_type":"user_input"}})).unwrap();
    assert!(matches!(input,Event::Input{id:actual} if actual==id));
    let result=Event::parse(json!({"event":"result","result":{"conversation_id":id,"status":"SUCCESS","response":"current answer","num_turns":2}})).unwrap();
    assert!(
        matches!(result,Event::Result{id:actual,response,turns:2,..} if actual==id && response=="current answer")
    );
    assert!(
        Event::parse(json!({"event":"result","result":{"response":"not a correlated answer"}}))
            .is_err()
    );
    assert!(Event::parse(json!({"event":"init","conversation_id":"fake","init":{"model":"gemini-3.8-flash-low","permission_mode":"request-review"}})).is_err());
    assert!(Event::parse(json!({"event":"control_request"})).is_err());
}

#[test]
fn state_retry_preserves_interrupted_work_and_credentials_are_private() {
    let dir = Workspace::new();
    let path = dir.0.join("session.json");
    assert!(load(&path).unwrap().native_id.is_none());
    let state = State {
        native_id: Some("6debe8a7-ba92-4886-a696-42d59ceacd46".into()),
        token: "fixture-token".into(),
        last_turn: 7,
        pending: true,
    };
    save(&path, &state).unwrap();
    let before = std::fs::read(&path).unwrap();
    let loaded = load(&path).unwrap();
    assert!(loaded.pending);
    assert_eq!(loaded.last_turn, 7);
    assert_eq!(loaded.native_id, state.native_id);
    save(&path, &loaded).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    std::fs::write(&path, b"invalid-preserved-state").unwrap();
    assert!(load(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"invalid-preserved-state");
}

#[test]
fn one_controller_owns_each_native_state_directory() {
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    let dir = Workspace::new();
    let path = dir.0.join("lock");
    let first = lock(&path).unwrap();
    assert!(lock(&path).is_err());
    first.unlock().unwrap();
    drop(first);
    assert!(lock(&path).is_ok());
}

#[test]
fn usage_is_native_remaining_metadata_with_unknown_resets() {
    let at = "2026-11-30T04:10:00Z".parse().unwrap();
    let usage=usage::parse("Gemini Models\tWeekly Limit Remaining\t99%\t2026-12-07T04:09:00Z\nGemini Models\tFive Hour Limit Remaining\t99%\t2026-11-30T09:09:00Z\nClaude and GPT models\tWeekly Limit Remaining\t100%\t1970-01-01T00:00:00Z\nClaude and GPT models\tFive Hour Limit Remaining\t100%\t1970-01-01T00:00:00Z\n",at).unwrap();
    assert_eq!(usage.windows.len(), 4);
    assert_eq!(usage.windows[0].used_pct, 1.0);
    assert_eq!(
        usage.windows[0].resets_at.as_deref(),
        Some("2026-12-07T04:09:00Z")
    );
    assert_eq!(usage.windows[0].window, "week");
    assert_eq!(usage.windows[1].window, "5h");
    assert_eq!(usage.windows[2].resets_at, None);
    let value = serde_json::to_value(usage).unwrap();
    assert_eq!(value["source"], "native-cli");
    assert!(value.get("plan").is_none());
    assert!(value.get("overall").is_none());
    for remaining in 0..=100 {
        let text =
            format!("Gemini Models\tWeekly Limit Remaining\t{remaining}%\t2026-12-07T04:09:00Z");
        let parsed = usage::parse(&text, at).unwrap();
        assert_eq!(
            parsed.windows[0].remaining_pct + parsed.windows[0].used_pct,
            100.0
        );
    }
}

#[test]
fn usage_keeps_the_active_windows_when_a_bucket_is_disabled() {
    let at = "2026-12-05T18:00:00Z".parse().unwrap();
    let text = concat!(
        "Gemini Models\tWeekly Limit Remaining\t35%\t2026-12-08T09:01:43Z\n",
        "Gemini Models\tFive Hour Limit Remaining\t100%\t2026-12-05T23:18:57Z\n",
        "Claude and GPT models\tWeekly Limit Remaining\t0%\t2026-12-09T08:27:21Z\n",
        "Claude and GPT models\tFive Hour Limit Remaining\tdisabled\t1970-01-01T00:00:00Z\n",
    );
    let parsed = usage::parse(text, at).unwrap();
    let windows: Vec<_> = parsed
        .windows
        .iter()
        .map(|w| (w.model_group.as_str(), w.window, w.remaining_pct))
        .collect();
    assert_eq!(
        windows,
        [
            ("Gemini Models", "week", 35.0),
            ("Gemini Models", "5h", 100.0),
            ("Claude and GPT models", "week", 0.0),
        ]
    );
}

fn structured_usage_fixture() -> Value {
    json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
        {"name":"Gemini Models","buckets":[
            {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.3548803627,
             "reset_time":"2026-12-08T09:01:43Z"},
            {"id":"gemini-5h","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}
        ]},
        {"name":"Claude and GPT models","buckets":[
            {"id":"other-weekly","window":"weekly","remaining_fraction":0},
            {"id":"other-5h","window":"5h","disabled":true,"remaining_fraction":1}
        ]}
    ]}}})
}

#[test]
fn structured_usage_preserves_fractional_zero_and_disabled_observations() {
    let at = "2026-12-05T18:00:00Z".parse().unwrap();
    let expected = 0.3548803627 * 100.0;
    let parsed = usage::parse_json(
        &serde_json::to_vec(&structured_usage_fixture()).unwrap(),
        at,
    )
    .unwrap();
    assert_eq!(parsed.windows.len(), 3);
    assert_eq!(parsed.windows[0].remaining_pct, expected);
    assert_eq!(parsed.windows[0].used_pct, 100.0 - expected);
    assert_eq!(
        parsed.windows[0].resets_at.as_deref(),
        Some("2026-12-08T09:01:43Z")
    );
    assert_eq!(parsed.windows[1].resets_at, None);
    assert_eq!(parsed.windows[2].model_group, "Claude and GPT models");
    assert_eq!(parsed.windows[2].remaining_pct, 0.0);
    assert_eq!(parsed.windows[2].used_pct, 100.0);
    assert_eq!(parsed.windows[2].resets_at, None);
    assert_eq!(parsed.windows[2].window, "week");
    assert_eq!(
        serde_json::to_value(&parsed).unwrap()["source"],
        "native-cli"
    );
    for percent in 0..=100 {
        let mut value = structured_usage_fixture();
        let input = f64::from(percent) / 100.0;
        value["command"]["data"]["groups"][0]["buckets"][0]["remaining_fraction"] = json!(input);
        let parsed = usage::parse_json(&serde_json::to_vec(&value).unwrap(), at).unwrap();
        let reading = &parsed.windows[0];
        assert_eq!(reading.remaining_pct, input * 100.0);
        assert_eq!(reading.used_pct + reading.remaining_pct, 100.0);
    }
}

#[test]
fn structured_usage_rejects_untrusted_or_ambiguous_observations() {
    let at = "2026-12-05T18:00:00Z".parse().unwrap();
    for (pointer, value) in [
        ("/status", json!("ERROR")),
        ("/command/name", json!("models")),
        ("/command/data", json!(false)),
        ("/command/data/groups/0/name", json!(" ")),
        ("/command/data/groups/0/buckets/0/id", json!("gemini-5h")),
        ("/command/data/groups/0/buckets/0/window", json!("monthly")),
        ("/command/data/groups/0/buckets/0/window", json!("5h")),
        (
            "/command/data/groups/0/buckets/0/remaining_fraction",
            json!(1.01),
        ),
        (
            "/command/data/groups/0/buckets/0/remaining_fraction",
            json!(-0.01),
        ),
        (
            "/command/data/groups/0/buckets/0/remaining_fraction",
            Value::Null,
        ),
        (
            "/command/data/groups/0/buckets/0/reset_time",
            json!("unknown"),
        ),
        ("/command/data/groups/1/buckets/1/disabled", json!("true")),
    ] {
        let mut message = structured_usage_fixture();
        *message.pointer_mut(pointer).unwrap() = value;
        assert!(
            usage::parse_json(&serde_json::to_vec(&message).unwrap(), at).is_err(),
            "{pointer}"
        );
    }
    assert!(usage::parse_json(b"truncated", at).is_err());
}

#[cfg(unix)]
#[test]
fn only_an_unsupported_structured_quota_command_uses_legacy_usage() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    let dir = Workspace::new();
    let mut spec = dir.spec();
    spec.binary = dir.0.join("quota-fixture");
    std::fs::write(
        &spec.binary,
        r#"#!/bin/sh
mode=$(cat quota-mode)
case " $* " in
 *' usage --help '*)
  [ "$mode" = bad-help ] && { printf 'not capability help\n'; exit 0; }
  printf '%s\n' 'Usage: agy usage [flags]' '  --help show help'
  [ "$mode" = legacy-output ] || printf '%s\n' '  --json JSON output'
  ;;
 *' usage --json '*)
  printf 'json\n' >> quota-calls
  [ "$mode" = malformed ] && printf 'not JSON\n'
  [ "$mode" = unavailable ] && exit 1
  ;;
 *' --help '*)
  printf '%s\n' 'Usage of agy:' '  --settings session settings' '  --print one prompt'
  [ "$mode" = legacy-subcommand ] || printf '%s\n' '  usage Show account quota usage'
  ;;
 *' --print /usage '*)
  printf 'legacy\n' >> quota-calls
  printf 'Gemini Models\tWeekly Limit Remaining\t0%%\t2099-01-01T00:00:00Z\n'
  ;;
 *) exit 2 ;;
esac
exit 0
"#,
    )
    .unwrap();
    std::fs::set_permissions(&spec.binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (mode, expected_calls, success) in [
        ("legacy-subcommand", "legacy\n", true),
        ("legacy-output", "legacy\n", true),
        ("bad-help", "", false),
        ("malformed", "json\n", false),
        ("unavailable", "json\n", false),
    ] {
        let calls = dir.0.join("quota-calls");
        std::fs::write(&calls, "").unwrap();
        std::fs::write(dir.0.join("quota-mode"), mode).unwrap();
        assert_eq!(usage::collect(&spec).is_ok(), success, "{mode}");
        assert_eq!(
            std::fs::read_to_string(calls).unwrap(),
            expected_calls,
            "{mode}"
        );
    }
}

#[cfg(unix)]
#[test]
fn quota_process_bounds_output_and_drains_descendants_that_hold_stdout() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    let dir = Workspace::new();
    let mut spec = dir.spec();
    spec.binary = dir.0.join("quota-limits-fixture");
    std::fs::write(
        &spec.binary,
        "#!/bin/sh\ncase \"$*\" in *oversized) head -c 1048577 /dev/zero ;; *) /bin/sleep 30 & printf '%s\\n' \"$!\" > descendant.pid ;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&spec.binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        usage::invoke(&spec, &["oversized"], Duration::from_secs(3))
            .unwrap_err()
            .contains("file too large")
    );

    let started = Instant::now();
    assert_eq!(
        usage::invoke(&spec, &["retained-stdout"], Duration::from_millis(350)).unwrap_err(),
        "native usage process timed out"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    #[cfg(target_os = "linux")]
    {
        let pid = std::fs::read_to_string(dir.0.join("descendant.pid")).unwrap();
        let stop_deadline = Instant::now() + Duration::from_secs(1);
        while std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).is_ok_and(|stat| {
            stat.rsplit_once(") ")
                .is_some_and(|(_, tail)| !tail.starts_with('Z'))
        }) {
            assert!(
                Instant::now() < stop_deadline,
                "quota descendant retained stdout after its deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn malformed_or_ambiguous_usage_cannot_become_a_full_quota() {
    let at = "2026-11-30T04:10:00Z".parse().unwrap();
    for text in [
        "",
        "Gemini\tWeekly Limit Remaining\tNaN%\t2026-12-07T04:09:00Z",
        "Gemini\tWeekly Limit Remaining\t101%\t2026-12-07T04:09:00Z",
        "Gemini\tMonthly Limit Remaining\t50%\t2026-12-07T04:09:00Z",
        "Gemini\tWeekly Limit Remaining\t50%\tunknown",
        "Gemini\tWeekly Limit Remaining\t50%\t2026-12-07T04:09:00Z\nGemini\tWeekly Limit Remaining\t50%\t2026-12-07T04:09:00Z",
    ] {
        assert!(usage::parse(text, at).is_err(), "{text}");
    }
    let expired = usage::parse(
        "Gemini\tWeekly Limit Remaining\t0%\t2026-11-29T00:00:00Z",
        at,
    )
    .unwrap();
    assert_eq!(expired.windows[0].resets_at, None);
    assert_eq!(expired.windows[0].used_pct, 100.0);
}

#[cfg(unix)]
#[test]
fn native_reader_registers_only_an_acknowledged_id_and_drains_on_close() {
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    use std::os::unix::fs::PermissionsExt;
    let dir = Workspace::new();
    let script = dir.0.join("fixture-native");
    std::fs::write(&script,r##"#!/bin/sh
printf '%s\n' '{"event":"init","conversation_id":"6debe8a7-ba92-4886-a696-42d59ceacd46","init":{"model":"gemini-3.8-flash-low","permission_mode":"request-review"}}'
while IFS= read -r line; do
printf '%s\n' '{"event":"step_update","step_update":{"conversation_id":"6debe8a7-ba92-4886-a696-42d59ceacd46","state":"DONE","step_type":"user_input"}}'
printf '%s\n' '{"event":"result","result":{"conversation_id":"6debe8a7-ba92-4886-a696-42d59ceacd46","status":"SUCCESS","response":"fixture answer","num_turns":1}}'
done
"##).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut spec = dir.spec();
    spec.binary = script;
    assert!(Native::start(&spec, Some("not-a-native-id")).is_err());
    let mut native = Native::start(&spec, None).unwrap();
    assert_eq!(native.id, "6debe8a7-ba92-4886-a696-42d59ceacd46");
    native.send("fixture-only").unwrap();
    assert!(matches!(
        native.next(Duration::from_secs(2)).unwrap(),
        Some(Event::Input { .. })
    ));
    assert!(matches!(
        native.next(Duration::from_secs(2)).unwrap(),
        Some(Event::Result { turns: 1, .. })
    ));
    let started = Instant::now();
    drop(native);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn fractional_native_quota_survives_the_json_contract() {
    let at = "2026-11-30T04:10:00Z".parse().unwrap();
    let parsed=usage::parse("Gemini Models\tWeekly Limit Remaining\t99.9%\t2026-12-07T04:09:00Z\nGemini Models\tFive Hour Limit Remaining\t33.3%\t2026-11-30T09:09:00Z",at).unwrap();
    let value = serde_json::to_value(parsed).unwrap();
    let encoded = serde_json::to_string(&value).unwrap();
    let decoded: Value = serde_json::from_str(&encoded).unwrap();
    for window in decoded["windows"].as_array().unwrap() {
        assert_eq!(
            window["used_pct"].as_f64().unwrap(),
            100.0 - window["remaining_pct"].as_f64().unwrap()
        );
    }
    println!("NATIVE_QUOTA_FIXTURE={encoded}");
}

#[cfg(unix)]
fn fixture_controller(dir: &Workspace, turns: u64, result_id: &str) -> Controller {
    fixture_controller_with_result(
        dir,
        json!({"conversation_id":result_id,"status":"SUCCESS","response":"fixture reply","num_turns":turns}),
    )
}

#[cfg(unix)]
fn fixture_controller_with_result(dir: &Workspace, result: Value) -> Controller {
    use std::os::unix::fs::PermissionsExt;
    let mut spec = dir.spec();
    spec.binary = dir.0.join("native-script");
    let result_path = dir.0.join("result.json");
    std::fs::write(
        &result_path,
        format!("{}\n", json!({"event":"result","result":result})),
    )
    .unwrap();
    let script = format!(
        r##"#!/bin/sh
printf '%s\n' '{{"event":"init","conversation_id":"6debe8a7-ba92-4886-a696-42d59ceacd46","init":{{"model":"gemini-3.8-flash-low","permission_mode":"request-review"}}}}'
while IFS= read -r line; do
printf '%s\n' "$line" >> '{}'
printf '%s\n' '{{"event":"step_update","step_update":{{"conversation_id":"6debe8a7-ba92-4886-a696-42d59ceacd46","state":"DONE","step_type":"user_input"}}}}'
cat '{}'
done
"##,
        dir.0.join("inputs").display(),
        result_path.display(),
    );
    std::fs::write(&spec.binary, script).unwrap();
    std::fs::set_permissions(&spec.binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let native = Native::start(&spec, None).unwrap();
    let registered:Registered=serde_json::from_value(json!({"token":"fixture","binding":{"id":"binding"},"owner_id":"owner","owner_name":"Owner","broker_version":"0.15.11"})).unwrap();
    Controller {
        spec,
        native,
        broker: BrokerClient::new("http://127.0.0.1:1", Duration::from_secs(1)),
        enrollment: String::new(),
        state: State::default(),
        state_path: dir.0.join("state.json"),
        registered: Some(registered),
        seq: 0,
        held: None,
        quota: usage::Publisher::default(),
    }
}

#[cfg(unix)]
fn held_fixture() -> Held {
    Held {
        claimed: Claimed {
            delivery_id: "delivery".into(),
            message: json!({"id":"message","text":"nonce","actor":{"kind":"service","id":"mission-bridge"}}),
            conversation: json!({"id":"conversation"}),
        },
        phase: Phase::Send,
        since: Instant::now(),
        heartbeat: Instant::now(),
        expected_turn: 1,
    }
}

#[cfg(unix)]
#[test]
fn only_the_current_native_turn_can_clear_pending_or_publish_a_reply() {
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    for (turn, id, matching) in [
        (1, "6debe8a7-ba92-4886-a696-42d59ceacd46", true),
        (2, "6debe8a7-ba92-4886-a696-42d59ceacd46", false),
        (1, "6debe8a7-ba92-4886-a696-42d59ceacd47", false),
    ] {
        let dir = Workspace::new();
        let mut controller = fixture_controller(&dir, turn, id);
        let mut held = held_fixture();
        assert!(controller.held(&mut held).is_ok());
        assert!(load(&controller.state_path).unwrap().pending);
        assert!(matches!(held.phase, Phase::AwaitInput));
        assert!(controller.held(&mut held).is_ok());
        assert!(matches!(held.phase, Phase::Accept));
        held.phase = Phase::Waiting;
        let result = controller.consume(&mut held, false);
        assert_eq!(result.is_ok(), matching);
        assert_eq!(load(&controller.state_path).unwrap().pending, !matching);
        assert_eq!(matches!(held.phase, Phase::Reply(_)), matching);
        assert_eq!(
            std::fs::read_to_string(dir.0.join("inputs"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[cfg(unix)]
#[test]
fn rejected_native_results_expose_only_bounded_shape_metadata() {
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    const RESPONSE: &str = "private-response-fixture";
    const STATUS: &str = "private-status-fixture";
    const PAYLOAD: &str = "private-error-payload-fixture";
    const PROMPT: &str = "private-prompt-fixture";
    let oversized = format!("{RESPONSE}{}", "é".repeat(32768));
    for (status, response, kind, empty, bytes) in [
        (
            STATUS,
            Some(json!(RESPONSE)),
            "string",
            false,
            RESPONSE.len(),
        ),
        ("SUCCESS", None, "missing", true, 0),
        ("SUCCESS", Some(Value::Null), "null", true, 0),
        (
            "SUCCESS",
            Some(json!({"private":PAYLOAD})),
            "non_string",
            true,
            0,
        ),
        ("SUCCESS", Some(json!("")), "string", true, 0),
        ("SUCCESS", Some(json!(" \t")), "string", true, 2),
        (
            "SUCCESS",
            Some(json!(oversized)),
            "string",
            false,
            oversized.len(),
        ),
    ] {
        let dir = Workspace::new();
        let mut event = json!({
            "conversation_id":"6debe8a7-ba92-4886-a696-42d59ceacd46",
            "status":status,"num_turns":4,"error":PAYLOAD
        });
        if let Some(response) = response {
            event["response"] = response;
        }
        let mut controller = fixture_controller_with_result(&dir, event);
        let mut held = held_fixture();
        held.claimed.delivery_id = "44444444444444444444444444444444".into();
        held.claimed.message["text"] = json!(PROMPT);
        held.expected_turn = 4;
        assert!(controller.held(&mut held).is_ok());
        assert!(controller.held(&mut held).is_ok());
        held.phase = Phase::Waiting;
        assert!(controller.consume(&mut held, false).is_ok());
        let Phase::Fail(reason) = &held.phase else {
            panic!("invalid native result must never become a reply");
        };
        for sentinel in [RESPONSE, STATUS, PAYLOAD, PROMPT] {
            assert!(!reason.contains(sentinel));
        }
        assert!(reason.len() < 500);
        let details: Value = serde_json::from_str(
            reason
                .strip_prefix("native turn did not return a successful bounded reply ")
                .expect("bounded metadata is missing"),
        )
        .unwrap();
        assert_eq!(
            details,
            json!({
                "delivery_id":"44444444444444444444444444444444",
                "expected_turn":4,"observed_turn":4,"status_is_success":status=="SUCCESS",
                "response_kind":kind,"trimmed_empty":empty,"response_bytes":bytes,
            })
        );
        let saved = load(&controller.state_path).unwrap();
        assert_eq!(saved.last_turn, 4);
        assert!(!saved.pending);
    }
}

#[cfg(unix)]
#[test]
fn acceptance_retry_keeps_one_native_input_and_attributes_service_senders() {
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    use std::io::{BufRead, Read};
    use std::net::TcpListener;
    let dir = Workspace::new();
    let mut controller = fixture_controller(&dir, 1, "6debe8a7-ba92-4886-a696-42d59ceacd46");
    let mut held = held_fixture();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    controller.broker = BrokerClient::new(&format!("http://{addr}"), Duration::from_secs(2));
    let server = std::thread::spawn(move || {
        let mut bodies = Vec::new();
        for status in [503, 200] {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = std::io::BufReader::new(socket);
            let mut size = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            bodies.push(serde_json::from_slice::<Value>(&body).unwrap());
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Test\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            )
            .unwrap();
        }
        bodies
    });
    assert!(controller.held(&mut held).is_ok());
    assert!(controller.held(&mut held).is_ok());
    assert!(matches!(held.phase, Phase::Accept));
    assert!(matches!(controller.held(&mut held), Err(Fault::Broker(_))));
    assert!(matches!(held.phase, Phase::Accept));
    assert!(controller.held(&mut held).is_ok());
    assert!(matches!(held.phase, Phase::Waiting));
    let bodies = server.join().unwrap();
    assert_eq!(bodies[0], bodies[1]);
    assert_eq!(bodies[0]["state"], "accepted");
    let inputs = std::fs::read_to_string(dir.0.join("inputs")).unwrap();
    assert_eq!(inputs.lines().count(), 1);
    let input: Value = serde_json::from_str(inputs.lines().next().unwrap()).unwrap();
    assert!(
        input["message"]["content"]
            .as_str()
            .unwrap()
            .starts_with("[from \"mission-bridge\" (service), not Owner]\n")
    );
    held.claimed.message["actor"] = json!({"kind":"user","id":"foreign"});
    assert!(controller.prompt(&held.claimed).is_err());
    held.claimed.message["actor"] = json!({"kind":"user","id":"owner"});
    assert_eq!(controller.prompt(&held.claimed).unwrap(), "nonce");
}

#[test]
fn native_configuration_rejects_ordinary_missing_or_mistyped_paths() {
    let dir = Workspace::new();
    let valid = dir.spec();
    let mut cases = Vec::new();
    let mut bad = valid.clone();
    bad.cwd = PathBuf::from("relative-workspace");
    cases.push(bad);
    let mut bad = valid.clone();
    bad.cwd = valid.binary.clone();
    cases.push(bad);
    let mut bad = valid.clone();
    bad.binary = dir.0.join("not-installed");
    cases.push(bad);
    let mut bad = valid.clone();
    bad.binary = PathBuf::from("agy");
    cases.push(bad);
    let mut bad = valid.clone();
    bad.native_home = Some(PathBuf::from("relative-profile"));
    cases.push(bad);
    let mut bad = valid.clone();
    bad.title = String::new();
    cases.push(bad);
    for bad in cases {
        assert!(
            bad.validate().is_err(),
            "a mistaken native path/title was accepted"
        );
    }
    for id in [
        "",
        "6debe8a7-ba92-4886-a696-42d59ceacd4",
        "6debe8a7-ba92-4886-a696-42d59ceacd4g",
        "6debe8a7ba92-4886-a696-42d59ceacd46",
        "6debe8a7-ba92-4886-a696-42d59ceacd46-extra",
    ] {
        assert!(!native::native_id(id), "{id}");
    }
    let directory = dir.0.join("state-is-a-directory");
    std::fs::create_dir(&directory).unwrap();
    assert!(load(&directory).is_err());
    assert!(directory.is_dir());
}

#[cfg(unix)]
#[test]
fn native_version_probe_accepts_compatible_updates_and_rejects_missing_capabilities() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    let dir = Workspace::new();
    let mut spec = dir.spec();
    spec.binary = dir.0.join("version-fixture");
    std::fs::write(
        &spec.binary,
        "#!/bin/sh\ncase \"$*\" in *--version*) cat native-version ;; *--help*) cat native-help >&2 ;; *) exit 2 ;; esac\nexit \"$(cat native-exit)\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&spec.binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let help = "  --settings session settings\n  --model model\n  --sandbox terminal sandbox\n  --input-format text, stream-json\n  --output-format text, stream-json\n  --conversation resume by ID\n  --print one prompt\n  --print-timeout time limit\n";
    for (reported, code, advertised, accepted) in [
        ("1.5.20", 0, help.to_owned(), true),
        ("1.5.21", 0, help.to_owned(), true),
        ("1.6.0", 0, help.to_owned(), true),
        (
            "1.5.21",
            0,
            help.replace("  --sandbox terminal sandbox\n", ""),
            false,
        ),
        ("1.5.21", 0, help.replace("stream-json", "json"), false),
        ("1.5.20", 1, help.to_owned(), false),
        ("2.0.0", 0, help.to_owned(), false),
        ("not-a-version", 0, help.to_owned(), false),
    ] {
        std::fs::write(dir.0.join("native-version"), reported).unwrap();
        std::fs::write(dir.0.join("native-exit"), code.to_string()).unwrap();
        std::fs::write(dir.0.join("native-help"), advertised).unwrap();
        assert_eq!(native::version(&spec).is_ok(), accepted);
    }
}

#[test]
fn installed_cli_capability_probe_when_requested() {
    let Some(paths) = std::env::var_os("DUPLEX_AGY_PROBE_BINARIES") else {
        return;
    };
    let dir = Workspace::new();
    let mut spec = dir.spec();
    spec.native_home = Some(dir.0.join("isolated-native-home"));
    std::fs::create_dir(spec.native_home.as_ref().unwrap()).unwrap();
    let mut count = 0;
    for path in std::env::split_paths(&paths) {
        spec.binary = path;
        let version = native::version(&spec).unwrap();
        assert!(version.starts_with("1."));
        count += 1;
    }
    assert!(count > 0, "DUPLEX_AGY_PROBE_BINARIES named no CLI binaries");
}

#[cfg(unix)]
#[test]
fn a_delivery_past_its_deadline_neither_sends_nor_forwards_a_native_turn() {
    let _guard = PROCESS_FIXTURES.lock().unwrap();
    let dir = Workspace::new();
    let mut controller = fixture_controller(&dir, 1, "6debe8a7-ba92-4886-a696-42d59ceacd46");
    let mut held = held_fixture();
    held.since = Instant::now() - Duration::from_secs(1801);
    assert!(matches!(controller.held(&mut held), Err(Fault::Local(_))));
    assert!(!dir.0.join("inputs").exists());
    assert!(!controller.state.pending);
    assert!(matches!(
        controller.consume(&mut held, false),
        Err(Fault::Local(_))
    ));
    assert!(!matches!(held.phase, Phase::Reply(_)));
}
