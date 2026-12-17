//! The session readers driven by lines shaped like those Claude Code, Codex and Grok write.
//!
//! Each folder under `tests/fixtures/replay/<runtime>-<version>/<name>/` has a manifest. The
//! lines are synthetic (the keys the readers use, with example ids); a new release is added
//! by copying that shape from a real file by hand.

use duplex_adapter::compat::{manifest, version_key};
use duplex_adapter::identity::{Host, Runtime};
use duplex_adapter::runtime::probe::grok_session_env;
use duplex_adapter::runtime::{Clause, Observation, Verdict, classify};
use duplex_adapter::watch::grok::GrokSource;
use duplex_adapter::watch::reset::epoch;
use duplex_adapter::watch::sources::{
    ClaudeSource, CodexSource, claude_answered, claude_limit, claude_turn_mark,
};
use duplex_adapter::watch::{Event, Source, Turn, TurnState, claude_turn};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn replay() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay")
}

fn read_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("duplex-replay-{}-{name}", std::process::id()));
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

const SESSION: &str = "3d7e1c52-9a40-4b6e-8f21-5c0a7d9e4b13";
const LIMIT_TEXT: &str = "You've hit your session limit \u{b7} resets 8pm (America/Chicago)";

fn claude_limit_file() -> PathBuf {
    replay().join(format!("claude-2.1.321/claude-limit/{SESSION}.jsonl"))
}

fn chicago() -> TimeZone {
    TimeZone::get("America/Chicago").unwrap()
}

#[test]
fn every_fixture_has_a_manifest_naming_its_runtime_and_version() {
    let mut folders = 0;
    for runtime in std::fs::read_dir(replay()).unwrap().flatten() {
        for fixture in std::fs::read_dir(runtime.path()).unwrap().flatten() {
            let manifest: Value = serde_json::from_str(
                &std::fs::read_to_string(fixture.path().join("manifest.json")).unwrap(),
            )
            .unwrap();
            let expected = format!(
                "{}-{}",
                manifest["runtime"].as_str().unwrap(),
                manifest["version"].as_str().unwrap()
            );
            assert_eq!(runtime.file_name().to_string_lossy(), expected);
            folders += 1;
        }
    }
    assert!(folders >= 7, "{folders} fixtures");
}

#[test]
fn session_records_read_as_their_turn_state() {
    let folder = replay().join("claude-2.1.321");
    let expected = [
        ("session-busy", Turn::of(TurnState::Busy)),
        ("session-idle", Turn::of(TurnState::Idle)),
        ("session-waiting", Turn::waiting("permission_prompt")),
        ("session-blocked", Turn::waiting("blocked")),
    ];
    for (name, turn) in expected {
        let record: Value = serde_json::from_str(
            &std::fs::read_to_string(folder.join(name).join("4242.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(claude_turn(&record), turn, "{name}");
    }
}

#[test]
fn a_record_s_first_write_shows_nothing_and_a_shell_status_reads_idle() {
    let folder = replay().join("claude-2.1.332");
    let read = |name: &str| -> Value {
        serde_json::from_str(&std::fs::read_to_string(folder.join(name).join("4242.json")).unwrap())
            .unwrap()
    };
    let starting = read("session-starting");
    assert_eq!(claude_turn(&starting), Turn::UNKNOWN);
    assert_eq!(classify(&Observation::Record(&starting)), None);
    let shell = read("session-shell");
    assert_eq!(claude_turn(&shell), Turn::of(TurnState::Idle));
    assert_eq!(
        classify(&Observation::Record(&shell)),
        Some((Clause::ClaudeRecordStatus, Verdict::Pass))
    );
}

#[test]
fn the_limit_line_is_found_with_its_reset() {
    let lines = read_lines(&claude_limit_file());
    let found: Vec<_> = lines
        .iter()
        .filter_map(|l| claude_limit(l, 0.0, &chicago()))
        .collect();
    assert_eq!(found.len(), 1);
    let limit = &found[0];
    assert_eq!(limit.run_id, "11111111-1111-4111-8111-111111111104");
    assert_eq!(limit.source, "claude-transcript");
    assert_eq!(limit.matched, LIMIT_TEXT);
    assert_eq!(limit.failed_at, 1_788_560_861.308);
    assert_eq!(limit.reset_at, 1_788_570_000.0);
    // The text alone gives the same instant as the line's own quota value.
    let bare: Vec<Value> = lines
        .iter()
        .map(|l| {
            let mut copy = l.clone();
            copy.as_object_mut().unwrap().remove("quotaLimits");
            copy
        })
        .collect();
    let from_text: Vec<_> = bare
        .iter()
        .filter_map(|l| claude_limit(l, 0.0, &chicago()))
        .collect();
    assert_eq!(from_text[0].reset_at, limit.reset_at);
}

#[test]
fn a_failure_before_the_adapter_started_is_not_reported() {
    let lines = read_lines(&claude_limit_file());
    let after = 1_788_560_861.309;
    assert!(
        lines
            .iter()
            .all(|l| claude_limit(l, after, &chicago()).is_none())
    );
}

#[test]
fn a_tool_result_is_not_a_new_turn_and_a_typed_line_is() {
    let answered: Vec<(String, bool)> = read_lines(&claude_limit_file())
        .iter()
        .filter(|l| l["type"] == "user")
        .map(|l| {
            (
                l["uuid"].as_str().unwrap()[24..].to_owned(),
                claude_answered(l),
            )
        })
        .collect();
    assert_eq!(
        answered,
        [
            ("111111111103".to_owned(), false),
            ("111111111105".to_owned(), true)
        ]
    );
    assert!(!claude_answered(
        &json!({"type": "user", "isMeta": true, "message": {"content": "x"}})
    ));
    assert!(!claude_answered(
        &json!({"type": "assistant", "message": {"content": "x"}})
    ));
}

#[test]
fn the_claude_source_reads_the_transcript_as_a_limit_then_an_answer() {
    let home = Scratch::new("claude");
    let record = Arc::new(|| json!({"cwd": "/home/user/project", "status": "idle"}));
    let mut source = ClaudeSource::new(SESSION, record, &home.0, 0.0, chicago());
    assert!(
        source.sample().1.is_empty(),
        "nothing yet: the transcript starts later"
    );
    let target = home.0.join(".claude/projects/-home-user-project");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::copy(claude_limit_file(), target.join(format!("{SESSION}.jsonl"))).unwrap();
    let (turn, events) = source.sample();
    assert_eq!(turn, Turn::of(TurnState::Idle));
    let kinds: Vec<&str> = events
        .iter()
        .map(|e| match e {
            Event::Limit(_) => "limit",
            Event::Answered => "answered",
            Event::NoticeTaken { .. } => "notice taken",
        })
        .collect();
    assert_eq!(kinds, ["limit", "answered"]);
    assert!(source.sample().1.is_empty(), "each event is given once");
}

#[test]
fn a_transcript_read_again_from_its_start_gives_each_event_once() {
    let home = Scratch::new("claude-again");
    let record = Arc::new(|| json!({"status": "idle"}));
    let mut source = ClaudeSource::new(SESSION, record, &home.0, 0.0, chicago());
    let target = home.0.join(".claude/projects/elsewhere");
    std::fs::create_dir_all(&target).unwrap();
    let path = target.join(format!("{SESSION}.jsonl"));
    std::fs::copy(claude_limit_file(), &path).unwrap();
    assert_eq!(
        source.sample().1.len(),
        2,
        "found by its session id under any folder"
    );
    // A resumed session copies its history into a fresh file.
    std::fs::remove_file(&path).unwrap();
    std::fs::copy(claude_limit_file(), &path).unwrap();
    assert!(source.sample().1.is_empty());
}

#[test]
fn background_work_after_the_turn_ends_reads_as_idle() {
    // Claude Code 2.1.330: two background agents keep the record busy after the reply's end_turn.
    let home = Scratch::new("claude-background");
    let record = Arc::new(|| json!({"cwd": "/home/user/project", "status": "busy"}));
    let mut source = ClaudeSource::new(SESSION, record, &home.0, 0.0, chicago());
    let target = home.0.join(".claude/projects/-home-user-project");
    std::fs::create_dir_all(&target).unwrap();
    let path = target.join(format!("{SESSION}.jsonl"));
    let write = |lines: &[Value]| {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    };
    let at = |s: &str| format!("2026-11-23T06:{s}Z");
    write(&[
        json!({"type": "user", "uuid": "u1", "timestamp": at("19:40.000"), "message": {"content": "port the engine"}}),
        json!({"type": "assistant", "uuid": "a1", "timestamp": at("23:30.000"), "message": {"stop_reason": "tool_use", "content": []}}),
        json!({"type": "user", "uuid": "u2", "timestamp": at("23:31.000"), "message": {"content": [{"type": "tool_result"}]}}),
    ]);
    assert_eq!(
        source.sample().0,
        Turn::of(TurnState::Busy),
        "the turn is running"
    );
    write(&[
        json!({"type": "assistant", "uuid": "a2", "timestamp": at("27:18.573"), "message": {"stop_reason": "end_turn", "content": []}}),
        json!({"type": "system", "subtype": "stop_hook_summary", "uuid": "s1", "timestamp": at("27:19.437")}),
        json!({"type": "data-flow-records"}),
    ]);
    assert_eq!(
        source.sample().0,
        Turn::of(TurnState::Idle),
        "only background work runs"
    );
    assert_eq!(source.peek_turn(), Turn::of(TurnState::Idle));
    write(&[
        json!({"type": "user", "uuid": "u3", "timestamp": at("40:00.000"), "message": {"content": "<task-notification>done</task-notification>"}}),
    ]);
    assert_eq!(
        source.sample().0,
        Turn::of(TurnState::Busy),
        "a new turn runs again"
    );
}

#[test]
fn an_idle_or_waiting_record_is_never_overridden() {
    assert_eq!(
        claude_turn_mark(&json!({"type": "data-flow-records"})),
        None
    );
    assert_eq!(
        claude_turn_mark(&json!({"type": "assistant", "message": {"stop_reason": "end_turn"}})),
        Some(true)
    );
    let home = Scratch::new("claude-waiting");
    let record = Arc::new(|| json!({"status": "waiting", "waitingFor": "permission_prompt"}));
    let mut source = ClaudeSource::new(SESSION, record, &home.0, 0.0, chicago());
    assert_eq!(source.sample().0.state, TurnState::Waiting);
}

/// A Codex source that has taken its first reading, with the fixture's first `count` lines
/// then appearing in the rollout of its thread.
fn stage(home: &Scratch, fixture: &Path, count: usize, local: TimeZone) -> CodexSource {
    let name = fixture.file_name().unwrap().to_string_lossy().into_owned();
    let thread = name
        .trim_end_matches(".jsonl")
        .rsplitn(6, '-')
        .take(5)
        .collect::<Vec<_>>();
    let thread_id = thread.into_iter().rev().collect::<Vec<_>>().join("-");
    let mut source = CodexSource::new(&thread_id, &home.0, 0.0, local);
    assert_eq!(source.sample(), (Turn::UNKNOWN, vec![]));
    let folder = home.0.join(".codex/sessions/2026/10/09");
    std::fs::create_dir_all(&folder).unwrap();
    let raw = std::fs::read_to_string(fixture).unwrap();
    let kept: String = raw.split_inclusive('\n').take(count).collect();
    std::fs::write(folder.join(&name), kept).unwrap();
    source
}

fn fixture(folder: &str) -> PathBuf {
    fixture_of("0.167.1", folder)
}

fn fixture_of(version: &str, folder: &str) -> PathBuf {
    let dir = replay().join(format!("codex-{version}/{folder}"));
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .unwrap()
}

#[test]
fn a_codex_turn_is_busy_until_its_task_completes() {
    let home = Scratch::new("codex-turns");
    let path = fixture("codex-turns");
    let mut source = stage(&home, &path, 2, TimeZone::UTC);
    assert_eq!(
        source.peek_turn(),
        Turn::of(TurnState::Busy),
        "peek folds the unread lines"
    );
    assert_eq!(
        source.peek_turn(),
        Turn::of(TurnState::Busy),
        "and consumes nothing"
    );
    let (turn, events) = source.sample();
    assert_eq!(turn, Turn::of(TurnState::Busy));
    assert_eq!(events, [Event::Answered]);
}

#[test]
fn a_finished_codex_turn_is_idle() {
    let home = Scratch::new("codex-done");
    let mut source = stage(&home, &fixture("codex-turns"), 4, TimeZone::UTC);
    assert_eq!(
        source.sample(),
        (Turn::of(TurnState::Idle), vec![Event::Answered])
    );
}

#[test]
fn a_turn_a_codex_0_172_queue_wake_starts_is_read_like_any_other() {
    // Recorded on Codex 0.172.0: the exec turn ends, the duplex wake's queued line starts a
    // turn (turn_trigger queue), and exec's exit aborts it.
    let home = Scratch::new("codex-0172-queued");
    let path = fixture_of("0.172.0", "codex-queued-turn");
    let mut source = stage(&home, &path, 3, TimeZone::UTC);
    assert_eq!(
        source.sample(),
        (Turn::of(TurnState::Idle), vec![Event::Answered]),
        "the exec turn ran and completed"
    );
    let raw = std::fs::read_to_string(&path).unwrap();
    let folder = home.0.join(".codex/sessions/2026/10/09");
    std::fs::write(folder.join(path.file_name().unwrap()), raw).unwrap();
    let (turn, events) = source.sample();
    assert_eq!(turn, Turn::of(TurnState::Idle));
    let [Event::Answered, Event::NoticeTaken { at }] = events.as_slice() else {
        panic!("the queued turn started and was aborted, and it took a notice: {events:?}");
    };
    assert!((at - 1_795_490_656.993).abs() < 0.001, "{at}");
}

fn notice_turns(home: &Scratch, lines: usize) -> CodexSource {
    stage(
        home,
        &fixture_of("0.172.0", "codex-queue-drains"),
        lines,
        TimeZone::UTC,
    )
}

#[test]
fn a_notice_line_in_the_rollout_is_a_turn_taking_it() {
    // Synthetic, in the shape of the recorded queue turn: a user turn ends, the notice shows
    // as a user line, and the turn_trigger queue turn follows 10 ms after.
    let home = Scratch::new("codex-notice-line");
    let mut source = notice_turns(&home, 3);
    let (turn, events) = source.sample();
    assert_eq!(turn, Turn::of(TurnState::Idle));
    let [Event::Answered, Event::NoticeTaken { at }] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert!((at - 1_795_496_430.05).abs() < 0.001, "{at}");
    assert_eq!(
        source.idle_since(),
        Some(1_795_496_430.0),
        "the thread went idle when its turn completed"
    );
    assert!(source.sample().1.is_empty(), "each event is given once");
}

#[test]
fn a_queue_turn_starting_is_a_notice_taken_and_the_thread_is_busy_until_it_ends() {
    let home = Scratch::new("codex-notice-turn");
    let mut source = notice_turns(&home, 3);
    source.sample();
    let path = fixture_of("0.172.0", "codex-queue-drains");
    let raw = std::fs::read_to_string(&path).unwrap();
    let folder = home.0.join(".codex/sessions/2026/10/09");
    let name = path.file_name().unwrap();
    let four: String = raw.split_inclusive('\n').take(4).collect();
    std::fs::write(folder.join(name), four).unwrap();
    let (turn, events) = source.sample();
    assert_eq!(turn, Turn::of(TurnState::Busy));
    let [Event::Answered, Event::NoticeTaken { at }] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert!((at - 1_795_496_430.06).abs() < 0.001, "{at}");
    assert_eq!(source.idle_since(), None, "a turn runs");
    std::fs::write(folder.join(name), raw).unwrap();
    source.sample();
    assert_eq!(source.idle_since(), Some(1_795_496_440.0));
}

#[test]
fn a_user_line_that_is_not_the_notice_takes_nothing() {
    let home = Scratch::new("codex-notice-other");
    let path = fixture_of("0.172.0", "codex-user-turn");
    let mut source = stage(&home, &path, 3, TimeZone::UTC);
    let (_, events) = source.sample();
    assert_eq!(events, [Event::Answered], "a typed prompt is no notice");
}

#[test]
fn an_aborted_codex_turn_is_idle() {
    let home = Scratch::new("codex-abort");
    let mut source = stage(&home, &fixture("codex-turn-aborted"), 2, TimeZone::UTC);
    assert_eq!(
        source.sample(),
        (Turn::of(TurnState::Idle), vec![Event::Answered])
    );
}

#[test]
fn a_usage_limit_resets_when_its_full_window_does() {
    let home = Scratch::new("codex-limit");
    let mut source = stage(&home, &fixture("codex-usage-limit"), 5, TimeZone::UTC);
    let (turn, events) = source.sample();
    assert_eq!(
        turn,
        Turn::of(TurnState::Busy),
        "a new turn began after the failure"
    );
    let [Event::Answered, Event::Limit(limit), Event::Answered] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert_eq!(limit.run_id, "01a00000-0000-7000-8000-0000000000b1");
    assert_eq!(limit.source, "codex-rollout");
    assert_eq!(
        limit.reset_at, 1_791_950_327.0,
        "the snapshot's full window, not the message"
    );
    assert_eq!(limit.failed_at, 1_791_590_495.0);
    assert!(
        limit
            .matched
            .contains("try again at Oct 13th, 2026 10:58 PM")
    );
}

#[test]
fn without_a_snapshot_the_message_time_is_read_in_the_local_zone() {
    let home = Scratch::new("codex-message");
    let path = fixture("codex-usage-limit");
    let raw = std::fs::read_to_string(&path).unwrap();
    // The usage-limit rollout without its token_count lines.
    let lines: Vec<&str> = raw.lines().filter(|l| !l.contains("token_count")).collect();
    let trimmed = home
        .0
        .join("rollout-2026-10-09T13-14-33-01a00000-0000-7000-8000-000000000002.jsonl");
    std::fs::write(&trimmed, lines.join("\n") + "\n").unwrap();
    let mut source = stage(&home, &trimmed, 3, chicago());
    let (_, events) = source.sample();
    let limit = events
        .into_iter()
        .find_map(|e| {
            if let Event::Limit(l) = e {
                Some(l)
            } else {
                None
            }
        })
        .expect("a limit");
    assert_eq!(Some(limit.reset_at), epoch(&json!("2026-10-14T03:58:00Z")));
}

#[test]
fn a_failure_the_rollout_held_before_the_adapter_started_is_history() {
    let home = Scratch::new("codex-history");
    let path = fixture("codex-usage-limit");
    let name = path.file_name().unwrap().to_owned();
    let folder = home.0.join(".codex/sessions/2026/10/09");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::copy(&path, folder.join(&name)).unwrap();
    let thread = "01a00000-0000-7000-8000-000000000002";
    let mut source = CodexSource::new(thread, &home.0, 0.0, TimeZone::UTC);
    assert_eq!(
        source.sample(),
        (Turn::of(TurnState::Busy), vec![]),
        "the state comes from history, no events"
    );
}

#[test]
fn every_clause_names_a_check_and_a_replay_fixture() {
    let manifest = manifest();
    for clause in Clause::ALL {
        let name = clause.name();
        assert!(!clause.check().is_empty(), "{name}");
        let folder = clause.fixture();
        let prefix = match clause.runtime() {
            "codex" => "codex-",
            "grok" => "grok-",
            _ => "claude-",
        };
        assert!(folder.starts_with(prefix), "{name}: {folder}");
        assert!(
            replay().join(folder).join("manifest.json").is_file(),
            "{name}: {folder}"
        );
        let verified = &manifest["built_against"][clause.runtime()]["clauses"][name];
        assert!(
            verified.as_str().and_then(version_key).is_some(),
            "{name} names no verified_on version: {verified}"
        );
    }
    for runtime in ["claude_code", "codex", "grok"] {
        for name in manifest["built_against"][runtime]["clauses"]
            .as_object()
            .unwrap()
            .keys()
        {
            assert!(
                Clause::of(runtime).any(|c| c.name() == name),
                "{runtime} names a clause the adapter does not have: {name}"
            );
        }
    }
}

#[test]
fn a_claude_history_of_two_prompts_needs_the_turn_between_marked_ended() {
    let home = Scratch::new("claude-turn-end");
    let target = home.0.join(".claude/projects/-home-user-project");
    std::fs::create_dir_all(&target).unwrap();
    let fixture = replay().join(format!(
        "{}/{SESSION}.jsonl",
        Clause::ClaudeTranscriptTurnEnd.fixture()
    ));
    let path = target.join(format!("{SESSION}.jsonl"));
    let record = Arc::new(|| json!({"cwd": "/home/user/project"}));
    std::fs::copy(&fixture, &path).unwrap();
    let mut source = ClaudeSource::new(SESSION, record.clone(), &home.0, 0.0, chicago());
    assert_eq!(
        source.start_contract(),
        [(Clause::ClaudeTranscriptTurnEnd, Verdict::Pass)]
    );
    assert!(source.start_contract().is_empty(), "taken once");
    assert!(
        source.contract().is_empty(),
        "a start result is no run-time report"
    );

    let unmarked: Vec<String> = read_lines(&fixture)
        .iter()
        .filter(|l| claude_turn_mark(l) != Some(true))
        .map(Value::to_string)
        .collect();
    std::fs::write(&path, unmarked.join("\n") + "\n").unwrap();
    let mut source = ClaudeSource::new(SESSION, record, &home.0, 0.0, chicago());
    let found = source.start_contract();
    assert!(
        matches!(
            found.as_slice(),
            [(Clause::ClaudeTranscriptTurnEnd, Verdict::Breach(_))]
        ),
        "{found:?}"
    );
    assert!(source.contract().is_empty(), "{found:?}");
}

#[test]
fn a_codex_user_line_with_no_turn_event_for_ten_minutes_breaches_the_turn_events() {
    let home = Scratch::new("codex-user-turn");
    let fixture = fixture_of("0.172.0", "codex-user-turn");
    let folder = home.0.join(".codex/sessions/2026/11/24");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(fixture.file_name().unwrap());
    std::fs::copy(&fixture, &path).unwrap();
    let thread = "01a00000-0000-7000-8000-000000000004";
    let mut source = CodexSource::new(thread, &home.0, 0.0, TimeZone::UTC);
    assert_eq!(
        source.start_contract(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Pass)],
        "the 0.172.0 history marks its turn"
    );
    assert!(
        source.contract().is_empty(),
        "a start result is no run-time report"
    );
    let append = |line: Value| {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    };
    // After the turn completed: a user line 11 minutes old, and no turn began.
    let user = read_lines(&fixture)[1].clone();
    let mut late = user.clone();
    let then = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(660);
    late["timestamp"] = json!(then.to_string());
    append(late);
    source.sample();
    let found = source.contract();
    assert!(
        matches!(
            found.as_slice(),
            [(Clause::CodexRolloutTurnEvents, Verdict::Breach(_))]
        ),
        "{found:?}"
    );
    source.sample();
    assert!(source.contract().is_empty(), "one breach per silence");
    let mut started = read_lines(&fixture)[0].clone();
    started["timestamp"] = json!(jiff::Timestamp::now().to_string());
    append(started);
    source.sample();
    assert_eq!(
        source.contract(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Pass)]
    );
}

#[test]
fn a_codex_turn_event_after_a_passing_history_is_still_a_run_check_pass() {
    let home = Scratch::new("codex-run-pass");
    let fixture = fixture_of("0.172.0", "codex-user-turn");
    let folder = home.0.join(".codex/sessions/2026/11/24");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(fixture.file_name().unwrap());
    std::fs::copy(&fixture, &path).unwrap();
    let thread = "01a00000-0000-7000-8000-000000000004";
    let mut source = CodexSource::new(thread, &home.0, 0.0, TimeZone::UTC);
    assert_eq!(
        source.start_contract(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Pass)]
    );
    // The broker closes a run breach only on a pass from the run check, which a start pass
    // is not: the first turn the run sees marked reports its own pass.
    let mut started = read_lines(&fixture)[0].clone();
    started["timestamp"] = json!(jiff::Timestamp::now().to_string());
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{started}").unwrap();
    }
    source.sample();
    assert_eq!(
        source.contract(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Pass)]
    );
}

#[test]
fn a_grok_event_log_replays_as_one_turn_marked_from_start_to_end() {
    let home = Scratch::new("grok-turn-events");
    let id = "01a2830f-b0ec-7521-88cb-41174994a38a";
    let folder = home.0.join("sessions/%2Fwork%2Fprobe").join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let fixture = replay().join(format!(
        "{}/events.jsonl",
        Clause::GrokEventsTurnEvents.fixture()
    ));
    let lines = std::fs::read_to_string(&fixture).unwrap();
    let all: Vec<&str> = lines.lines().collect();
    let ended = all
        .iter()
        .position(|l| l.contains("\"turn_ended\""))
        .unwrap();
    // The log up to the model's first round: busy, and its contract holds.
    std::fs::write(folder.join("events.jsonl"), all[..ended].join("\n") + "\n").unwrap();
    let mut source = GrokSource::new(&home.0, id, 0.0);
    assert_eq!(
        source.start_contract(),
        [(Clause::GrokEventsTurnEvents, Verdict::Pass)]
    );
    assert_eq!(source.sample().0, Turn::of(TurnState::Busy));
    std::fs::write(folder.join("events.jsonl"), lines.clone()).unwrap();
    assert_eq!(source.sample().0, Turn::of(TurnState::Idle));

    // The same log with its turn starts taken out breaches the clause.
    let unmarked: Vec<&str> = all
        .iter()
        .copied()
        .filter(|l| !l.contains("\"turn_started\""))
        .collect();
    std::fs::write(folder.join("events.jsonl"), unmarked.join("\n") + "\n").unwrap();
    let mut source = GrokSource::new(&home.0, id, 0.0);
    let found = source.start_contract();
    assert!(
        matches!(
            found.as_slice(),
            [(Clause::GrokEventsTurnEvents, Verdict::Breach(_))]
        ),
        "{found:?}"
    );
}

#[test]
fn a_grok_mcp_server_knows_its_host_and_session_by_its_parent_and_grok_session_id() {
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(
            replay().join(format!("{}/env.json", Clause::GrokMcpSessionEnv.fixture())),
        )
        .unwrap(),
    )
    .unwrap();
    let env: HashMap<String, String> = fixture["env"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
        .collect();
    let argv: Vec<String> = fixture["parent"]["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_owned())
        .collect();
    let comm = fixture["parent"]["comm"].as_str();
    // A grok parent wins over the CLAUDECODE=1 it passed on from the Claude session it ran in.
    assert_eq!(
        Host::detect_parent(&env, comm, &argv),
        Host::Pull(Runtime::Grok)
    );
    assert_eq!(
        grok_session_env(env.get("GROK_SESSION_ID").map(String::as_str)),
        Verdict::Pass
    );
    assert!(matches!(grok_session_env(None), Verdict::Breach(_)));
    assert!(matches!(
        grok_session_env(Some("../escape")),
        Verdict::Breach(_)
    ));
}
