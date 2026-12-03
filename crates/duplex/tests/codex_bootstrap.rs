//! Lifecycle reconstruction is independent of the bounded event-history window.
use duplex_adapter::runtime::{Clause, Verdict};
use duplex_adapter::watch::sources::{ClaudeSource, CodexSource};
use duplex_adapter::watch::tail::{Read, Tail};
use duplex_adapter::watch::{Event, Source, TurnState};
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const THREAD: &str = "00000000-0000-7000-8000-000000000099";

struct Rollout {
    home: PathBuf,
    path: PathBuf,
}
impl Rollout {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "duplex-bootstrap-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let folder = home.join(".codex/sessions/2026/11/29");
        std::fs::create_dir_all(&folder).unwrap();
        Self {
            path: folder.join(format!("rollout-bootstrap-{THREAD}.jsonl")),
            home,
        }
    }
    fn append(&self, line: Value) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }
    fn source(&self, start: f64) -> CodexSource {
        CodexSource::new(THREAD, &self.home, start, TimeZone::UTC)
    }
    fn padding(&self, size: usize) {
        self.append(json!({"type":"response_item", "payload":{"type":"function_call_output", "output":"x".repeat(size)}}));
    }
}
impl Drop for Rollout {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.home).unwrap();
    }
}
fn at() -> String {
    (jiff::Timestamp::now() - jiff::SignedDuration::from_secs(660)).to_string()
}
fn mark(kind: &str) -> Value {
    json!({"timestamp":at(),"type":"event_msg","payload":{"type":kind,"turn_id":"synthetic"}})
}
fn user() -> Value {
    json!({"timestamp":at(),"type":"response_item","payload":{"type":"message","role":"user","content":[]}})
}

#[test]
fn an_active_turn_survives_more_than_four_mib_before_steering() {
    let r = Rollout::new();
    r.append(mark("task_started"));
    r.padding(5 * 1024 * 1024);
    r.append(user());
    let mut source = r.source(0.0);
    assert_eq!(source.peek_turn().state, TurnState::Busy);
    source.sample();
    assert!(
        source.contract().is_empty(),
        "steering is inside the reconstructed turn"
    );
    r.append(mark("task_complete"));
    assert_eq!(source.sample().0.state, TurnState::Idle);
    assert_eq!(
        source.contract(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Pass)]
    );
    r.append(mark("task_started"));
    assert_eq!(source.sample().0.state, TurnState::Busy);
    r.append(mark("turn_aborted"));
    assert_eq!(source.sample().0.state, TurnState::Idle);
}

#[test]
fn known_idle_with_a_real_missing_start_still_breaches() {
    let r = Rollout::new();
    r.append(mark("task_complete"));
    r.padding(5 * 1024 * 1024);
    r.append(user());
    let mut source = r.source(0.0);
    assert_eq!(source.peek_turn().state, TurnState::Idle);
    source.sample();
    assert!(matches!(
        source.contract().as_slice(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Breach(_))]
    ));
}

#[test]
fn a_whole_valid_unmarked_history_remains_an_unsupported_runtime() {
    let r = Rollout::new();
    r.append(user());
    let mut source = r.source(0.0);
    assert!(matches!(
        source.start_contract().as_slice(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Breach(_))]
    ));
    source.sample();
    assert!(matches!(
        source.contract().as_slice(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Breach(_))]
    ));
}

#[test]
fn incomplete_history_is_unknown_until_an_authoritative_boundary() {
    let r = Rollout::new();
    r.append(mark("task_started"));
    r.padding(9 * 1024 * 1024);
    r.append(user());
    let mut source = r.source(0.0);
    assert_eq!(source.peek_turn().state, TurnState::Unknown);
    assert!(source.start_contract().is_empty());
    source.sample();
    assert!(source.contract().is_empty());
    r.append(mark("task_complete"));
    assert_eq!(source.sample().0.state, TurnState::Idle);
    source.contract();
    r.append(user());
    source.sample();
    assert!(matches!(
        source.contract().as_slice(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Breach(_))]
    ));
}

#[test]
fn late_and_replaced_rollouts_reconstruct_state_without_historical_effects() {
    let r = Rollout::new();
    let start = jiff::Timestamp::now().as_second() as f64;
    let mut source = r.source(start);
    r.append(mark("task_started"));
    let mut notice = user();
    notice["payload"]["content"] = json!([{"type":"input_text","text":"duplex-chat: you have mail; read it with bridge_receive and reply with bridge_send."}]);
    r.append(notice);
    r.append(json!({"timestamp":at(),"type":"event_msg","payload":{"type":"task_complete","turn_id":"old-limit","error":{"codex_error_info":"usage_limit_exceeded","message":"synthetic historical limit"}}}));
    r.append(mark("task_started"));
    r.padding(5 * 1024 * 1024);
    let (turn, effects) = source.sample();
    assert_eq!(turn.state, TurnState::Busy);
    assert!(
        effects.is_empty(),
        "historical notices, answers and limits do not replay"
    );
    source.contract();
    std::fs::rename(&r.path, r.home.join("old-rollout.jsonl")).unwrap();
    r.append(mark("task_complete"));
    r.append(user());
    let (turn, effects) = source.sample();
    assert_eq!(turn.state, TurnState::Idle);
    assert!(effects.is_empty());
    assert!(matches!(
        source.contract().as_slice(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Breach(_))]
    ));
}

#[test]
fn a_replacement_with_fewer_marks_still_reports_its_first_run_pass() {
    let r = Rollout::new();
    r.append(mark("task_started"));
    r.append(mark("task_complete"));
    r.append(mark("task_started"));
    let mut source = r.source(0.0);
    std::fs::rename(&r.path, r.home.join("old-rollout.jsonl")).unwrap();
    r.append(mark("task_complete"));
    assert_eq!(source.sample().0.state, TurnState::Idle);
    assert_eq!(
        source.contract(),
        [(Clause::CodexRolloutTurnEvents, Verdict::Pass)]
    );
}

#[test]
fn effects_at_the_adapter_start_are_new_and_earlier_effects_are_history() {
    let r = Rollout::new();
    let start = 1_795_946_400.123;
    let mut codex = r.source(start);
    for (stamp, turn) in [
        ("2026-11-29T09:59:59.123Z", "before"),
        ("2026-11-29T10:00:00.123Z", "at"),
    ] {
        r.append(json!({"timestamp":stamp,"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}));
    }
    assert_eq!(codex.sample().1, [Event::Answered]);

    let mut claude = ClaudeSource::new(
        THREAD,
        Arc::new(|| json!({"status":"idle"})),
        &r.home,
        start,
        TimeZone::UTC,
    );
    let folder = r.home.join(".claude/projects/synthetic");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(format!("{THREAD}.jsonl"));
    let mut f = std::fs::File::create(&path).unwrap();
    writeln!(f, "{}", json!({"timestamp":"2026-11-29T09:59:59.123Z","type":"user","uuid":"before","message":{"content":"synthetic"}})).unwrap();
    drop(f);
    assert!(
        claude.sample().1.is_empty(),
        "a pre-start line gives no effect of its own"
    );
    std::fs::rename(&path, r.home.join("old-claude.jsonl")).unwrap();
    std::fs::write(&path, format!("{}\n", json!({"timestamp":"2026-11-29T10:00:00.123Z","type":"user","uuid":"at","message":{"content":"synthetic"}}))).unwrap();
    assert_eq!(claude.sample().1, [Event::Answered]);
}

#[test]
fn a_file_replaced_or_truncated_during_bootstrap_invalidates_the_reconstruction() {
    for replace in [false, true] {
        let r = Rollout::new();
        r.append(mark("task_started"));
        let original = std::fs::read(&r.path).unwrap();
        let path = r.path.clone();
        let mut tail = Tail::new(move || Some(path.clone()));
        let mut changed = false;
        let mut gap = false;
        tail.begin_fold(|read| {
            if matches!(read, Read::Line { .. }) && !changed {
                changed = true;
                if replace {
                    std::fs::rename(&r.path, r.home.join("replaced.jsonl")).unwrap();
                    std::fs::write(&r.path, &original).unwrap();
                } else {
                    std::fs::write(&r.path, b"{}\n").unwrap();
                }
            }
            gap |= matches!(read, Read::Gap);
        });
        assert!(
            changed && gap,
            "a discontinuity cannot certify absence of a turn start"
        );
    }
}
