//! The clauses the adapter rests on in Claude Code, Codex and Grok, and the one judge of what was
//! observed against them. A breach is one clause failing on one runtime version; a fault is a
//! failure no clause explains, reported but never a breach alone.

use crate::redact::redact;
use crate::watch::{RecordStatus, record_status};
use duplex_proto::wake::CODEX_RESUME_WARNING;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::io;
use std::sync::OnceLock;

/// How much of what a runtime printed goes into evidence, after redaction.
pub const EVIDENCE_CHARS: usize = 300;
/// How long a Codex rollout may hold a user line with no turn event before the turn events
/// count as gone.
pub const UNTURNED_SECONDS: f64 = 600.0;
/// The flags the wake passes to `codex queue`.
pub const QUEUE_FLAGS: [&str; 3] = ["--thread", "--message", "--resume"];
/// How long a notice queued in a Codex thread may wait, once the thread's turn has ended, for a
/// turn to take it before `codex.queue.drains` is breached.
pub const DRAIN_SECONDS: f64 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Clause {
    CodexQueueFlags,
    CodexQueueStderr,
    CodexQueueDrains,
    CodexRolloutTurnEvents,
    CodexRolloutRateLimits,
    ClaudeInboxAccepts,
    ClaudeRecordStatus,
    ClaudeTranscriptTurnEnd,
    ClaudeTranscriptLimit,
    GrokMcpSessionEnv,
    GrokEventsTurnEvents,
}

impl Clause {
    pub const ALL: [Self; 11] = [
        Self::CodexQueueFlags,
        Self::CodexQueueStderr,
        Self::CodexQueueDrains,
        Self::CodexRolloutTurnEvents,
        Self::CodexRolloutRateLimits,
        Self::ClaudeInboxAccepts,
        Self::ClaudeRecordStatus,
        Self::ClaudeTranscriptTurnEnd,
        Self::ClaudeTranscriptLimit,
        Self::GrokMcpSessionEnv,
        Self::GrokEventsTurnEvents,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::CodexQueueFlags => "codex.queue.flags",
            Self::CodexQueueStderr => "codex.queue.stderr",
            Self::CodexQueueDrains => "codex.queue.drains",
            Self::CodexRolloutTurnEvents => "codex.rollout.turn_events",
            Self::CodexRolloutRateLimits => "codex.rollout.rate_limits",
            Self::ClaudeInboxAccepts => "claude.inbox.accepts",
            Self::ClaudeRecordStatus => "claude.record.status",
            Self::ClaudeTranscriptTurnEnd => "claude.transcript.turn_end",
            Self::ClaudeTranscriptLimit => "claude.transcript.limit",
            Self::GrokMcpSessionEnv => "grok.mcp.session_env",
            Self::GrokEventsTurnEvents => "grok.events.turn_events",
        }
    }

    /// The runtime's key in the registration's `runtime` and `built_against`.
    pub fn runtime(self) -> &'static str {
        let name = self.name();
        if name.starts_with("codex.") {
            "codex"
        } else if name.starts_with("grok.") {
            "grok"
        } else {
            "claude_code"
        }
    }

    /// The clauses of one runtime, in order.
    pub fn of(runtime: &str) -> impl Iterator<Item = Self> + '_ {
        Self::ALL
            .into_iter()
            .filter(move |c| c.runtime() == runtime)
    }

    /// Whether a start check judges the clause: a probe or the history of the session, whose result
    /// the registration carries. The broker keeps what it saw as the clause's `start` breach.
    pub fn start_checked(self) -> bool {
        matches!(
            self,
            Self::CodexQueueFlags
                | Self::CodexRolloutTurnEvents
                | Self::ClaudeInboxAccepts
                | Self::ClaudeRecordStatus
                | Self::ClaudeTranscriptTurnEnd
                | Self::GrokMcpSessionEnv
                | Self::GrokEventsTurnEvents
        )
    }

    /// Whether a run-time check judges the clause: a wake or a sample, which `POST /api/adapter/runtime`
    /// reports. The broker keeps what it saw as the clause's `run` breach; a clause with no run check is
    /// never reported there, since its result would open a breach nothing could close.
    pub fn run_checked(self) -> bool {
        matches!(
            self,
            Self::CodexQueueFlags
                | Self::CodexQueueStderr
                | Self::CodexQueueDrains
                | Self::CodexRolloutTurnEvents
                | Self::ClaudeInboxAccepts
                | Self::ClaudeRecordStatus
                | Self::GrokEventsTurnEvents
        )
    }

    /// How the clause is checked: a start-time probe, a run-time classifier, or the broker.
    pub fn check(self) -> &'static str {
        match self {
            Self::CodexQueueFlags => {
                "probe: codex queue --help lists --thread, --message and --resume; run time: codex queue exits non-zero refusing an argument"
            }
            Self::CodexQueueStderr => {
                "run time: codex queue exits 0 with no stderr or the resume warning; any other outcome is a fault"
            }
            Self::CodexQueueDrains => {
                "run time: a notice queued in the thread is taken by a turn within 120 s of the thread's turn ending"
            }
            Self::CodexRolloutTurnEvents => {
                "probe: the rollout history marks a turn wherever it holds a user line; run time: a user line with no turn event for 10 minutes"
            }
            Self::CodexRolloutRateLimits => {
                "replay: token_count rate_limits (limit_id codex) and a usage_limit_exceeded task_complete read as a limit"
            }
            Self::ClaudeInboxAccepts => {
                "probe: CLAUDE_CODE_MESSAGING_SOCKET and its token are set and the pipe or socket exists; run time: the inbox takes the line"
            }
            Self::ClaudeRecordStatus => {
                "probe and run time: the session record's status, once written, is busy, shell, idle, waiting or blocked"
            }
            Self::ClaudeTranscriptTurnEnd => {
                "probe: a transcript history holding two prompts marks the end of a turn"
            }
            Self::ClaudeTranscriptLimit => {
                "replay: the rate_limit line with quotaLimits.resetsAt and its reset text reads as a limit"
            }
            Self::GrokMcpSessionEnv => {
                "probe: an MCP server whose parent process is grok has GROK_SESSION_ID set to a session id"
            }
            Self::GrokEventsTurnEvents => {
                "probe and run time: the session's events.jsonl marks a turn_started wherever it holds a loop_started"
            }
        }
    }

    /// The replay fixture under `tests/fixtures/replay` that proves the clause.
    pub fn fixture(self) -> &'static str {
        match self {
            Self::CodexQueueFlags => "codex-0.172.0/codex-queue-help",
            Self::CodexQueueStderr => "codex-0.172.0/codex-queue-stderr",
            Self::CodexQueueDrains => "codex-0.172.0/codex-queue-drains",
            Self::CodexRolloutTurnEvents => "codex-0.172.0/codex-queued-turn",
            Self::CodexRolloutRateLimits => "codex-0.167.1/codex-usage-limit",
            Self::ClaudeInboxAccepts => "claude-2.1.321/claude-inbox",
            Self::ClaudeRecordStatus => "claude-2.1.321/session-busy",
            Self::ClaudeTranscriptTurnEnd => "claude-2.1.321/claude-turn-end",
            Self::ClaudeTranscriptLimit => "claude-2.1.321/claude-limit",
            Self::GrokMcpSessionEnv => "grok-1.0.112/grok-session-env",
            Self::GrokEventsTurnEvents => "grok-1.0.112/grok-turn-events",
        }
    }
}

/// What was seen, in fixed fields: a fixed description, the exit code when a program ran,
/// and what it printed, redacted and cut to `EVIDENCE_CHARS`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub observed: &'static str,
    pub exit: Option<i32>,
    pub text: String,
}

impl Evidence {
    pub fn new(observed: &'static str, exit: Option<i32>, raw: &str) -> Self {
        Self {
            observed,
            exit,
            text: redact(raw.trim()).chars().take(EVIDENCE_CHARS).collect(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"observed": self.observed, "exit": self.exit, "text": self.text})
    }
}

impl std::fmt::Display for Evidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.observed)?;
        if let Some(code) = self.exit {
            write!(f, " (exit {code})")?;
        }
        if !self.text.is_empty() {
            write!(f, ": {}", self.text)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Breach(Evidence),
    Fault(Evidence),
}

impl Verdict {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Breach(_) => "breach",
            Self::Fault(_) => "fault",
        }
    }

    pub fn evidence(&self) -> Option<&Evidence> {
        match self {
            Self::Pass => None,
            Self::Breach(e) | Self::Fault(e) => Some(e),
        }
    }

    /// `{verdict, evidence?}`, as a registration's contract and a run-time report carry it.
    pub fn to_json(&self) -> Value {
        let mut out = json!({"verdict": self.kind()});
        if let Some(evidence) = self.evidence() {
            out["evidence"] = evidence.to_json();
        }
        out
    }
}

/// How a program the adapter ran ended: its exit code (None when killed) and its stderr.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub stderr: String,
}

impl Exit {
    /// A wake that ended cleanly with nothing to say, as the Claude inbox ends.
    pub fn clean() -> Self {
        Self {
            code: Some(0),
            stderr: String::new(),
        }
    }

    pub fn succeeded(&self) -> bool {
        self.code == Some(0)
    }
}

/// A wake's raw outcome, before the contract judges it.
pub type WakeOutcome = io::Result<Exit>;

/// Something seen of a runtime, for `classify`.
pub enum Observation<'a> {
    /// What `codex queue --help` printed, stdout and stderr together.
    QueueHelp(&'a str),
    /// A Claude Code session record; `{}` when none names the session.
    Record(&'a Value),
    /// A history held `turns` turns whose mark must have been written, and `marks` marks.
    History {
        clause: Clause,
        turns: usize,
        marks: usize,
    },
    /// A Codex rollout has held a user line with no turn event for this many seconds.
    Unturned(f64),
    /// A notice queued in a Codex thread has waited this many seconds since the thread's turn ended
    /// (or since the notice, if later), with `detail` naming when, and the thread.
    Undrained { waited: f64, detail: &'a str },
}

/// clap's refusal of an argument or subcommand the wake passes.
fn refused_argument() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)error: (unexpected argument|unrecognized subcommand|found argument .* which wasn't expected)")
            .expect("a fixed pattern")
    })
}

/// The verdict on an observation and the clause it names; None when it shows nothing yet.
pub fn classify(observation: &Observation<'_>) -> Option<(Clause, Verdict)> {
    match observation {
        Observation::QueueHelp(help) => {
            let missing: Vec<&str> = QUEUE_FLAGS
                .into_iter()
                .filter(|flag| !help.contains(flag))
                .collect();
            let verdict = if missing.is_empty() {
                Verdict::Pass
            } else {
                Verdict::Breach(Evidence::new(
                    "codex queue --help does not list a flag the wake passes",
                    None,
                    &missing.join(" "),
                ))
            };
            Some((Clause::CodexQueueFlags, verdict))
        }
        Observation::Record(record) => {
            record.get("sessionId")?;
            let verdict = match record_status(record) {
                RecordStatus::Unwritten => return None,
                RecordStatus::Known(_) => Verdict::Pass,
                RecordStatus::Unknown(value) => Verdict::Breach(Evidence::new(
                    "a session record status outside busy, shell, idle, waiting and blocked",
                    None,
                    &value.to_string(),
                )),
            };
            Some((Clause::ClaudeRecordStatus, verdict))
        }
        Observation::History {
            clause,
            turns,
            marks,
        } => {
            if *turns == 0 {
                return None;
            }
            let verdict = if *marks > 0 {
                Verdict::Pass
            } else {
                Verdict::Breach(Evidence::new(
                    "the history holds turns and no turn mark",
                    None,
                    &format!("{turns} turns, 0 marks"),
                ))
            };
            Some((*clause, verdict))
        }
        Observation::Unturned(seconds) => (*seconds >= UNTURNED_SECONDS).then(|| {
            (
                Clause::CodexRolloutTurnEvents,
                Verdict::Breach(Evidence::new(
                    "the rollout holds a user line and no turn event",
                    None,
                    &format!("{} s", seconds.round()),
                )),
            )
        }),
        Observation::Undrained { waited, detail } => (*waited >= DRAIN_SECONDS).then(|| {
            (
                Clause::CodexQueueDrains,
                Verdict::Breach(Evidence::new(
                    "a queued notice was not taken by a turn after the thread's turn ended",
                    None,
                    detail,
                )),
            )
        }),
    }
}

/// The verdicts on a wake of a session of `provider`, one per clause the wake exercises. A Codex
/// wake exercises both `codex.queue.flags` and `codex.queue.stderr`: a clean exit passes the flags
/// and judges the stderr; an argument refusal breaches the flags and leaves the stderr passing;
/// any other failure is a stderr fault, which says nothing of the flags.
pub fn judge_wake(provider: &str, outcome: &WakeOutcome) -> Vec<(Clause, Verdict)> {
    if provider != "codex" {
        let verdict = match outcome {
            Ok(_) => Verdict::Pass,
            Err(err) => Verdict::Fault(Evidence::new(
                "the inbox did not take the line",
                None,
                &err.to_string(),
            )),
        };
        return vec![(Clause::ClaudeInboxAccepts, verdict)];
    }
    let exit = match outcome {
        Ok(exit) => exit,
        Err(err) => {
            let evidence = Evidence::new("codex queue did not finish", None, &err.to_string());
            return vec![(Clause::CodexQueueStderr, Verdict::Fault(evidence))];
        }
    };
    let stderr = exit.stderr.trim();
    if exit.succeeded() {
        let verdict = if stderr.is_empty() || stderr.contains(CODEX_RESUME_WARNING) {
            Verdict::Pass
        } else {
            Verdict::Fault(Evidence::new(
                "codex queue exited 0 with stderr the contract does not name",
                exit.code,
                stderr,
            ))
        };
        return vec![
            (Clause::CodexQueueFlags, Verdict::Pass),
            (Clause::CodexQueueStderr, verdict),
        ];
    }
    if refused_argument().is_match(stderr) {
        let evidence = Evidence::new(
            "codex queue refused an argument the wake passes",
            exit.code,
            stderr,
        );
        return vec![
            (Clause::CodexQueueFlags, Verdict::Breach(evidence)),
            (Clause::CodexQueueStderr, Verdict::Pass),
        ];
    }
    let evidence = Evidence::new("codex queue failed", exit.code, stderr);
    vec![(Clause::CodexQueueStderr, Verdict::Fault(evidence))]
}

/// The registration's `contract`: every clause of `runtime` with its start-check verdict,
/// "unchecked" where no start check has judged it. A verdict of a clause with no start check is
/// not carried: the broker would book it as a start breach no later pass could close.
pub fn registration(runtime: &str, verdicts: &[(Clause, Verdict)]) -> Value {
    let mut out = Map::new();
    for clause in Clause::of(runtime) {
        let found = verdicts
            .iter()
            .rev()
            .find(|(c, _)| *c == clause && clause.start_checked());
        let entry = found.map_or_else(|| json!({"verdict": "unchecked"}), |(_, v)| v.to_json());
        out.insert(clause.name().to_owned(), entry);
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(clause: Clause, file: &str) -> String {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/replay")
            .join(clause.fixture());
        std::fs::read_to_string(folder.join(file)).unwrap()
    }

    fn codex_exit(code: i32, stderr: &str) -> WakeOutcome {
        Ok(Exit {
            code: Some(code),
            stderr: stderr.to_owned(),
        })
    }

    fn judge(outcome: &WakeOutcome) -> Vec<(Clause, Verdict)> {
        judge_wake("codex", outcome)
    }

    fn of(verdicts: &[(Clause, Verdict)], clause: Clause) -> &Verdict {
        &verdicts.iter().find(|(c, _)| *c == clause).unwrap().1
    }

    #[test]
    fn a_queue_help_without_resume_breaches_codex_queue_flags() {
        let help = fixture(Clause::CodexQueueFlags, "help.txt");
        assert_eq!(
            classify(&Observation::QueueHelp(&help)),
            Some((Clause::CodexQueueFlags, Verdict::Pass)),
            "the 0.172.0 help passes"
        );
        let without = help.replace("--resume", "--restart");
        let (clause, verdict) = classify(&Observation::QueueHelp(&without)).unwrap();
        assert_eq!(clause, Clause::CodexQueueFlags);
        let Verdict::Breach(evidence) = verdict else {
            panic!("{verdict:?}")
        };
        assert_eq!(evidence.text, "--resume");
    }

    #[test]
    fn an_unknown_flag_exit_breaches_while_a_closed_thread_is_a_fault() {
        let refused = fixture(Clause::CodexQueueStderr, "unknown-argument.txt");
        let found = judge(&codex_exit(2, &refused));
        let flags = of(&found, Clause::CodexQueueFlags);
        assert!(matches!(flags, Verdict::Breach(_)), "{flags:?}");
        assert_eq!(flags.evidence().unwrap().exit, Some(2));
        assert_eq!(
            of(&found, Clause::CodexQueueStderr),
            &Verdict::Pass,
            "a refusal is no stderr fault"
        );

        let closed = "Error: thread 01a00000-0000-7000-8000-000000000009 not found";
        let found = judge(&codex_exit(1, closed));
        assert!(
            matches!(
                found.as_slice(),
                [(Clause::CodexQueueStderr, Verdict::Fault(_))]
            ),
            "{found:?}"
        );

        let hung = Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "timed out after 60 s",
        ));
        assert!(matches!(
            judge(&hung).as_slice(),
            [(Clause::CodexQueueStderr, Verdict::Fault(_))]
        ));
    }

    #[test]
    fn a_codex_wake_exercises_both_queue_clauses() {
        let clean = judge(&codex_exit(0, ""));
        assert_eq!(
            clean,
            [
                (Clause::CodexQueueFlags, Verdict::Pass),
                (Clause::CodexQueueStderr, Verdict::Pass)
            ],
            "a clean wake passes both"
        );
        let odd = judge(&codex_exit(0, "something new"));
        assert_eq!(of(&odd, Clause::CodexQueueFlags), &Verdict::Pass);
        assert!(matches!(
            of(&odd, Clause::CodexQueueStderr),
            Verdict::Fault(_)
        ));
        let claude = judge_wake("claude", &Ok(Exit::clean()));
        assert_eq!(claude, [(Clause::ClaudeInboxAccepts, Verdict::Pass)]);
    }

    #[test]
    fn a_notice_that_waits_120_seconds_for_a_turn_breaches_the_drains() {
        let waited = |seconds| Observation::Undrained {
            waited: seconds,
            detail: "notice at 1, task_complete at 2, thread t-9",
        };
        assert_eq!(classify(&waited(119.9)), None);
        let (clause, verdict) = classify(&waited(DRAIN_SECONDS)).unwrap();
        assert_eq!(clause, Clause::CodexQueueDrains);
        let Verdict::Breach(evidence) = verdict else {
            panic!("{verdict:?}")
        };
        assert_eq!(evidence.text, "notice at 1, task_complete at 2, thread t-9");
        assert!(
            Clause::CodexQueueDrains.run_checked() && !Clause::CodexQueueDrains.start_checked()
        );
    }

    #[test]
    fn the_resume_warnings_pass_and_other_stderr_on_exit_0_is_a_fault() {
        for file in ["resume-warning.txt", "active-writer.txt"] {
            let warning = fixture(Clause::CodexQueueStderr, file);
            let found = judge(&codex_exit(0, &warning));
            assert_eq!(
                of(&found, Clause::CodexQueueStderr),
                &Verdict::Pass,
                "{file}"
            );
        }
        assert_eq!(
            of(&judge(&codex_exit(0, "")), Clause::CodexQueueStderr),
            &Verdict::Pass
        );
        assert!(matches!(
            of(
                &judge(&codex_exit(0, "something new")),
                Clause::CodexQueueStderr
            ),
            Verdict::Fault(_)
        ));
    }

    #[test]
    fn an_unknown_record_status_breaches_claude_record_status() {
        for status in ["busy", "shell", "idle", "waiting", "blocked"] {
            let record = json!({"sessionId": "s", "status": status});
            assert_eq!(
                classify(&Observation::Record(&record)),
                Some((Clause::ClaudeRecordStatus, Verdict::Pass)),
                "{status}"
            );
        }
        let record = json!({"sessionId": "s", "status": "napping"});
        let (clause, verdict) = classify(&Observation::Record(&record)).unwrap();
        assert_eq!(clause, Clause::ClaudeRecordStatus);
        assert_eq!(
            verdict,
            Verdict::Breach(Evidence::new(
                "a session record status outside busy, shell, idle, waiting and blocked",
                None,
                "\"napping\""
            ))
        );
        let null = json!({"sessionId": "s", "status": null});
        assert!(matches!(
            classify(&Observation::Record(&null)).unwrap().1,
            Verdict::Breach(_)
        ));
        assert_eq!(
            classify(&Observation::Record(&json!({}))),
            None,
            "no record found shows nothing"
        );
    }

    #[test]
    fn a_record_before_its_first_status_write_shows_nothing_yet() {
        // Claude Code writes the record without a status and adds it at the first state change;
        // a probe that reads it in between has seen nothing of the clause.
        let first_write = json!({"sessionId": "s", "pid": 1, "startedAt": 1_795_670_975_101_u64});
        assert_eq!(classify(&Observation::Record(&first_write)), None);
    }

    #[test]
    fn evidence_is_redacted_and_cut() {
        let secret = format!("ghp_{} {}", "A".repeat(36), "word ".repeat(100));
        let evidence = Evidence::new("seen", Some(1), &secret);
        assert!(
            evidence.text.starts_with("[redacted:github token] word"),
            "{}",
            evidence.text
        );
        assert_eq!(evidence.text.chars().count(), EVIDENCE_CHARS);
    }

    #[test]
    fn a_history_or_a_silence_judges_only_when_it_holds_a_turn() {
        let history = |turns, marks| Observation::History {
            clause: Clause::CodexRolloutTurnEvents,
            turns,
            marks,
        };
        assert_eq!(classify(&history(0, 0)), None);
        assert_eq!(classify(&history(2, 1)).unwrap().1, Verdict::Pass);
        assert!(matches!(
            classify(&history(1, 0)).unwrap().1,
            Verdict::Breach(_)
        ));
        assert_eq!(classify(&Observation::Unturned(599.0)), None);
        assert!(matches!(
            classify(&Observation::Unturned(601.0)).unwrap().1,
            Verdict::Breach(_)
        ));
    }

    #[test]
    fn a_registration_names_every_clause_of_its_runtime() {
        let contract = registration(
            "codex",
            &[
                (Clause::CodexQueueFlags, Verdict::Pass),
                (Clause::ClaudeInboxAccepts, Verdict::Pass),
            ],
        );
        let names: Vec<&String> = contract.as_object().unwrap().keys().collect();
        assert_eq!(names.len(), 5);
        assert_eq!(contract["codex.queue.flags"], json!({"verdict": "pass"}));
        assert_eq!(
            contract["codex.rollout.rate_limits"],
            json!({"verdict": "unchecked"})
        );
        assert!(contract.get("claude.inbox.accepts").is_none());
    }
}
