//! The Grok session reader: its turn state from the session's own event log.
//!
//! Grok 1.0.112 keeps each session under `$GROK_HOME/sessions/<encoded folder>/<session id>/`
//! and appends one JSON object per line to `events.jsonl` there: `turn_started` when a turn
//! begins and `turn_ended` when it ends, with `loop_started` for each model round inside a turn
//! (measured). The folder's encoding is Grok's, so the reader finds the session by its id under
//! any folder, never by encoding the path itself.

use super::{Observed, Source, Turn, TurnState};
use crate::runtime::{Clause, Observation, Verdict, classify};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The most of the log one sample reads, so a huge history is taken in bounded steps.
const STEP_BYTES: u64 = 4 << 20;

pub struct GrokSource {
    sessions: PathBuf,
    session_id: String,
    path: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
    turn: Turn,
    /// Model rounds seen (`loop_started`) and turn starts seen (`turn_started`).
    rounds: usize,
    starts: usize,
    began: bool,
    observed: Observed,
}

impl GrokSource {
    /// `grok_home` is Grok's home (`identity::grok_home`).
    pub fn new(grok_home: &Path, session_id: &str, _started_at: f64) -> Self {
        Self {
            sessions: grok_home.join("sessions"),
            session_id: session_id.to_owned(),
            path: None,
            offset: 0,
            partial: Vec::new(),
            turn: Turn::UNKNOWN,
            rounds: 0,
            starts: 0,
            began: false,
            observed: Observed::default(),
        }
    }

    /// The session's event log: `sessions/*/<id>/events.jsonl`.
    fn locate(&self) -> Option<PathBuf> {
        if self.session_id.is_empty() || self.session_id.contains(['/', '\\']) {
            return None;
        }
        std::fs::read_dir(&self.sessions)
            .ok()?
            .flatten()
            .map(|folder| folder.path().join(&self.session_id).join("events.jsonl"))
            .find(|p| p.is_file())
    }

    /// Reads what was appended since the last read. A log that shrank is read again from the
    /// start, with what it showed forgotten.
    fn read(&mut self) {
        if self.path.is_none() {
            self.path = self.locate();
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let Ok(mut file) = std::fs::File::open(&path) else {
            return;
        };
        let len = file.metadata().map_or(0, |m| m.len());
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
            self.turn = Turn::UNKNOWN;
            self.rounds = 0;
            self.starts = 0;
        }
        loop {
            if self.offset >= len || file.seek(SeekFrom::Start(self.offset)).is_err() {
                return;
            }
            let mut chunk = Vec::new();
            let Ok(got) = (&mut file).take(STEP_BYTES).read_to_end(&mut chunk) else {
                return;
            };
            if got == 0 {
                return;
            }
            self.offset += got as u64;
            self.partial.extend_from_slice(&chunk);
            while let Some(end) = self.partial.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.partial.drain(..=end).collect();
                self.line(&line);
            }
        }
    }

    fn line(&mut self, raw: &[u8]) {
        let Ok(event) = serde_json::from_slice::<Value>(raw) else {
            return;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("turn_started") => {
                self.starts += 1;
                self.turn = Turn::of(TurnState::Busy);
            }
            Some("turn_ended") => self.turn = Turn::of(TurnState::Idle),
            Some("loop_started") => self.rounds += 1,
            _ => {}
        }
    }

    /// `grok.events.turn_events`: a log that holds model rounds holds turn starts too.
    fn judged(&self) -> Option<(Clause, Verdict)> {
        classify(&Observation::History {
            clause: Clause::GrokEventsTurnEvents,
            turns: self.rounds,
            marks: self.starts,
        })
    }

    fn begin(&mut self) {
        if !self.began {
            self.began = true;
            self.read();
            let found = self.judged();
            self.observed.begin(found);
        }
    }
}

impl Source for GrokSource {
    fn sample(&mut self) -> (Turn, Vec<super::Event>) {
        self.begin();
        self.read();
        let found = self.judged();
        self.observed.note(found);
        (self.turn, Vec::new())
    }

    fn peek_turn(&mut self) -> Turn {
        self.begin();
        self.read();
        self.turn
    }

    fn start_contract(&mut self) -> Vec<(Clause, Verdict)> {
        self.begin();
        self.observed.take_start()
    }

    fn contract(&mut self) -> Vec<(Clause, Verdict)> {
        self.observed.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn home(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("duplex-grok-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn append(path: &Path, lines: &[&str]) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for line in lines {
            writeln!(file, "{line}").unwrap();
        }
    }

    #[test]
    fn a_grok_turn_is_busy_from_its_start_to_its_end_and_found_under_any_folder() {
        let home = home("turns");
        let id = "01a2830f-b0ec-7521-88cb-41174994a38a";
        let mut source = GrokSource::new(&home.0, id, 0.0);
        assert_eq!(source.peek_turn(), Turn::UNKNOWN, "no log yet");
        assert!(source.start_contract().is_empty(), "nothing to judge yet");
        let folder = home.0.join("sessions").join("%2Fwork%2Fapp").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let log = folder.join("events.jsonl");
        append(
            &log,
            &[
                r#"{"ts":"t","type":"mcp_server_starting","server_name":"duplex"}"#,
                r#"{"ts":"t","type":"turn_started","session_id":"x","turn_number":1}"#,
                r#"{"ts":"t","type":"loop_started","loop_index":0}"#,
            ],
        );
        assert_eq!(source.sample().0, Turn::of(TurnState::Busy));
        assert_eq!(
            source.contract(),
            [(Clause::GrokEventsTurnEvents, Verdict::Pass)]
        );
        append(&log, &[r#"{"ts":"t","type":"turn_ended","outcome":"x"}"#]);
        assert_eq!(source.sample().0, Turn::of(TurnState::Idle));
        assert!(source.contract().is_empty(), "a repeated pass is not news");
        // Another session's log in another folder is never read.
        let other = home.0.join("sessions").join("%2Felse").join("other-id");
        std::fs::create_dir_all(&other).unwrap();
        append(&other.join("events.jsonl"), &[r#"{"type":"turn_started"}"#]);
        assert_eq!(source.sample().0, Turn::of(TurnState::Idle));
    }

    #[test]
    fn a_grok_log_with_rounds_and_no_turn_start_breaches_its_clause_at_start() {
        let home = home("breach");
        let id = "s-1";
        let folder = home.0.join("sessions").join("f").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        append(
            &folder.join("events.jsonl"),
            &[
                r#"{"type":"loop_started","loop_index":0}"#,
                r#"{"type":"turn_ended"}"#,
                "not json",
            ],
        );
        let mut source = GrokSource::new(&home.0, id, 0.0);
        let found = source.start_contract();
        assert!(
            matches!(
                found.as_slice(),
                [(Clause::GrokEventsTurnEvents, Verdict::Breach(_))]
            ),
            "{found:?}"
        );
        assert!(source.start_contract().is_empty(), "taken once");
        assert_eq!(source.peek_turn(), Turn::of(TurnState::Idle));
        // A session id that is a path is never looked up.
        let mut escape = GrokSource::new(&home.0, "../f/s-1", 0.0);
        assert_eq!(escape.peek_turn(), Turn::UNKNOWN);
    }
}
