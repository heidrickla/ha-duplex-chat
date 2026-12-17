//! What the adapter reads from its own session: whether a turn is running, and whether the
//! session hit a usage limit.
//!
//! A Claude session says it in `~/.claude/sessions/<pid>.json` (turn state) and its
//! transcript `~/.claude/projects/<cwd slug>/<session id>.jsonl` (limit); a Codex task says
//! both in its rollout `~/.codex/sessions/YYYY/MM/DD/rollout-*-<thread id>.jsonl`. A source
//! returns what it saw; reporting it to the broker is the adapter's job. Reads never fail
//! for a missing or half-written file, and only a line written after the adapter started
//! can report a limit.

pub mod grok;
pub mod reset;
pub mod sources;
pub mod tail;

use crate::runtime::{Clause, Verdict};
use duplex_proto::contract::WAIT_KINDS;
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// A reset more than this far past the failure is not a usage-limit window.
pub const MAX_RESET_SECONDS: f64 = 31.0 * 86400.0;
pub const MATCHED_CHARS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnState {
    Busy,
    Idle,
    Waiting,
    Unknown,
}

impl TurnState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Idle => "idle",
            Self::Waiting => "waiting",
            Self::Unknown => "unknown",
        }
    }
}

/// A turn reading. `waiting_for` is one of `WAIT_KINDS`, so no free text reaches a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    pub state: TurnState,
    pub waiting_for: Option<&'static str>,
}

impl Turn {
    pub const UNKNOWN: Self = Self::of(TurnState::Unknown);

    pub const fn of(state: TurnState) -> Self {
        Self {
            state,
            waiting_for: None,
        }
    }

    pub fn waiting(kind: &'static str) -> Self {
        debug_assert!(WAIT_KINDS.contains(&kind));
        Self {
            state: TurnState::Waiting,
            waiting_for: Some(kind),
        }
    }
}

/// A usage-limit failure and when it resets, both epoch seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub run_id: String,
    pub source: &'static str,
    pub matched: String,
    pub failed_at: f64,
    pub reset_at: f64,
}

/// What a sample finds beside the turn.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Limit(Limit),
    /// The session took a new turn after a limit failure.
    Answered,
    /// A turn took what the adapter queued in the thread: a user line equal to the notice, or a
    /// turn the queue started; `at` is when the rollout wrote it, in epoch seconds.
    NoticeTaken {
        at: f64,
    },
}

pub trait Source: Send {
    /// The turn state now, and the limit events written since the last sample.
    fn sample(&mut self) -> (Turn, Vec<Event>);
    /// The turn state now, consuming nothing. A claim's turn is a function of everything the
    /// reader has parsed before the claim; the watch interval never appears in it.
    fn peek_turn(&mut self) -> Turn;
    /// When the session's last turn ended, while it is idle: what a pending notice waits from.
    /// None where the reader does not know.
    fn idle_since(&mut self) -> Option<f64> {
        None
    }
    /// Whether the runtime's own queue holds the notice now. None where the reader cannot see
    /// that queue.
    fn notice_queued(&mut self) -> Option<bool> {
        None
    }
    /// The start-check verdicts: what the history showed when the reader began, taken once for
    /// the registration. They are never run-time reports.
    fn start_contract(&mut self) -> Vec<(Clause, Verdict)> {
        Vec::new()
    }
    /// The run-check verdicts that changed since the last call, for `POST /api/adapter/runtime`.
    /// A clause's start result does not count as its last run result: the broker closes a
    /// breach only on a pass from the check that opened it.
    fn contract(&mut self) -> Vec<(Clause, Verdict)> {
        Vec::new()
    }
}

/// A reader's contract verdicts: the start check's, taken once, and the run check's, each kept
/// only when its kind changes for its clause.
#[derive(Default)]
pub(crate) struct Observed {
    start: Vec<(Clause, Verdict)>,
    last: BTreeMap<Clause, &'static str>,
    changed: Vec<(Clause, Verdict)>,
}

impl Observed {
    /// A start-check verdict, from the history the reader began with.
    pub(crate) fn begin(&mut self, found: Option<(Clause, Verdict)>) {
        self.start.extend(found);
    }

    pub(crate) fn take_start(&mut self) -> Vec<(Clause, Verdict)> {
        std::mem::take(&mut self.start)
    }

    /// A run-check verdict.
    pub(crate) fn note(&mut self, found: Option<(Clause, Verdict)>) {
        let Some((clause, verdict)) = found else {
            return;
        };
        if self.last.insert(clause, verdict.kind()) != Some(verdict.kind()) {
            self.changed.push((clause, verdict));
        }
    }

    pub(crate) fn take(&mut self) -> Vec<(Clause, Verdict)> {
        std::mem::take(&mut self.changed)
    }
}

fn wait_dialog() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z]+Dialog$").expect("a fixed pattern"))
}

/// The kind of wait a session record names: a known one, `dialog_open` for a dialog id,
/// else `user_input`. None when it names nothing. The value's own words are never kept.
pub fn wait_kind(value: &Value) -> Option<&'static str> {
    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    if wait_dialog().is_match(text) {
        return Some("dialog_open");
    }
    // Each run of spaces, underscores and hyphens becomes one underscore.
    let mut known = String::new();
    let mut in_run = false;
    for c in text.to_lowercase().chars() {
        if c.is_whitespace() || c == '_' || c == '-' {
            if !in_run {
                known.push('_');
            }
            in_run = true;
        } else {
            known.push(c);
            in_run = false;
        }
    }
    // `blocked` and `user_input` are not names a record writes.
    WAIT_KINDS
        .iter()
        .copied()
        .find(|k| *k == known && !matches!(*k, "blocked" | "user_input"))
        .or(Some("user_input"))
}

/// A session record's `status` as Claude Code writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordStatus<'a> {
    /// No `status` yet: the record's first write carries none, and the session's first state
    /// change adds it (about a second later in 2.1.330 and 2.1.332).
    Unwritten,
    Known(TurnState),
    /// A value outside the names Claude Code's own record reader takes.
    Unknown(&'a Value),
}

/// The record's status by the names Claude Code's own reader takes (busy, shell, idle, waiting;
/// 2.1.330 and 2.1.332), plus 2.1.321's blocked. `shell` is idle with the shell prompt open.
pub fn record_status(record: &Value) -> RecordStatus<'_> {
    let Some(value) = record.get("status") else {
        return RecordStatus::Unwritten;
    };
    match value.as_str() {
        Some("busy") => RecordStatus::Known(TurnState::Busy),
        Some("idle" | "shell") => RecordStatus::Known(TurnState::Idle),
        Some("waiting" | "blocked") => RecordStatus::Known(TurnState::Waiting),
        _ => RecordStatus::Unknown(value),
    }
}

/// A Claude Code session record as a turn. A blocked session is waiting.
pub fn claude_turn(record: &Value) -> Turn {
    let RecordStatus::Known(state) = record_status(record) else {
        return Turn::UNKNOWN;
    };
    let status = record.get("status").and_then(Value::as_str);
    if state != TurnState::Waiting {
        return Turn::of(state);
    }
    let kind = record
        .get("waitingFor")
        .and_then(wait_kind)
        .or(if status == Some("blocked") {
            Some("blocked")
        } else {
            None
        });
    Turn {
        state,
        waiting_for: kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_wait_names_a_kind_never_its_own_words() {
        assert_eq!(
            wait_kind(&json!("permission_prompt")),
            Some("permission_prompt")
        );
        assert_eq!(
            wait_kind(&json!("Permission Prompt")),
            Some("permission_prompt")
        );
        assert_eq!(wait_kind(&json!("input-needed")), Some("input_needed"));
        assert_eq!(
            wait_kind(&json!("ToolPermissionDialog")),
            Some("dialog_open")
        );
        assert_eq!(
            wait_kind(&json!("Do you want to proceed?")),
            Some("user_input")
        );
        assert_eq!(wait_kind(&json!("blocked")), Some("user_input"));
        assert_eq!(wait_kind(&json!("  ")), None);
        assert_eq!(wait_kind(&json!(7)), None);
    }

    #[test]
    fn a_session_record_reads_as_its_turn() {
        assert_eq!(
            claude_turn(&json!({"status": "busy"})),
            Turn::of(TurnState::Busy)
        );
        assert_eq!(
            claude_turn(&json!({"status": "idle"})),
            Turn::of(TurnState::Idle)
        );
        assert_eq!(
            claude_turn(&json!({"status": "waiting", "waitingFor": "permission_prompt"})),
            Turn::waiting("permission_prompt")
        );
        assert_eq!(claude_turn(&json!({"status": "waiting"})).waiting_for, None);
        assert_eq!(
            claude_turn(&json!({"status": "blocked"})),
            Turn::waiting("blocked")
        );
        assert_eq!(
            claude_turn(&json!({"status": "blocked", "waitingFor": "worker_request"})),
            Turn::waiting("worker_request")
        );
        assert_eq!(
            claude_turn(&json!({"status": "shell"})),
            Turn::of(TurnState::Idle)
        );
        assert_eq!(claude_turn(&json!({"status": "napping"})), Turn::UNKNOWN);
        assert_eq!(claude_turn(&json!({})), Turn::UNKNOWN);
    }
}
