//! The loops: serve the broker (push stream with a polling net) and watch the session.

use super::{
    Adapter, AdapterError, BACKOFF, LOST_SECONDS, Notice, Registration, STREAM_FALLBACK,
    STREAM_RETRY, TAKEN_SLACK, TITLE_EVERY, TURN_RETRY, TURN_UNSUPPORTED, WATCH_GAP, WATCH_SECONDS,
};
use crate::log;
use crate::runtime::{Clause, Observation, Verdict, classify};
use crate::watch::{Event, Limit};
use duplex_proto::BrokerError;
use duplex_proto::client::quote;
use duplex_proto::contract::FINAL_STATUSES;
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error as WsError, Message};

fn failed_message(what: &str, err: &AdapterError) -> String {
    format!("{what}: {err}")
}

impl Adapter {
    /// Serves the broker on a thread and watches the session on another; both end with the
    /// process.
    pub fn spawn(self: &Arc<Self>) {
        let watcher = Arc::clone(self);
        std::thread::spawn(move || {
            loop {
                watcher.watch_once();
                std::thread::sleep(Duration::from_secs_f64(WATCH_SECONDS));
            }
        });
        let server = Arc::clone(self);
        std::thread::spawn(move || server.serve());
    }

    /// Watches a session that reads on demand (a pull runtime's): its turn state and contract
    /// verdicts go to the broker, and nothing claims or wakes, since its own `bridge_receive`
    /// reads its mail. Ends with the process.
    pub fn spawn_watch(self: &Arc<Self>) {
        let watcher = Arc::clone(self);
        std::thread::spawn(move || {
            loop {
                watcher.watch_once();
                std::thread::sleep(Duration::from_secs_f64(WATCH_SECONDS));
            }
        });
    }

    /// Lets the session go to a process its client called, then reads the session once and
    /// reports what changed. A failed read or report is noted in `watch_error` and tried again on
    /// the next call: it never ends the loop.
    pub fn watch_once(&self) {
        self.yield_session();
        if !self.is_registered() {
            return;
        }
        let (reading, verdicts, idle_since, queued) = {
            let mut seq = self.reading();
            let mut source = self
                .source
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (turn, events) = source.sample();
            let verdicts = source.contract();
            let idle_since = source.idle_since();
            let queued = source.notice_queued();
            drop(source);
            let reading = self.numbered(&mut seq, turn);
            self.take(events);
            (reading, verdicts, idle_since, queued)
        };
        // Every sample: a verdict the broker has not accepted is sent again, not only a new one.
        self.report_runtime(verdicts, None);
        self.watch_notice(idle_since, queued);
        let mut failed = false;
        for result in [self.report_turn(&reading), self.report_limits()] {
            if let Err(err) = result {
                failed = true;
                self.watch_failed("report", &err);
            }
        }
        if !failed {
            self.st().watch_error.clear();
        }
        self.follow_title();
    }

    /// Follows a rename of the session in its runtime, reading its title at most every
    /// `TITLE_EVERY` on the monotonic clock. A name that differs from the title last sent goes to
    /// `POST /api/adapter/title`; nothing else the binding holds changes, as a registration would
    /// change it. A failed call is logged and tried at the next check, and the binding stays. A
    /// name the broker refuses (422) counts as sent, so it goes again only once the session is
    /// renamed; a broker without the route is asked again after `TURN_UNSUPPORTED`.
    pub(crate) fn follow_title(&self) {
        let now = (self.monotonic)();
        {
            let mut st = self.st();
            if st.binding.is_none() || st.title_due_at.is_some_and(|due| now < due) {
                return;
            }
            st.title_due_at = Some(now + TITLE_EVERY);
        }
        let Some(title) = self.identity.current_title(&self.home) else {
            return;
        };
        let sent = self.st().title_sent.clone();
        if sent.as_deref() == Some(title.as_str()) {
            return;
        }
        let was = sent.unwrap_or_default();
        match self.post("/api/adapter/title", Some(&json!({"title": title}))) {
            Ok(answer) => {
                let shared = answer["shared_with"].as_array().map_or(0, Vec::len);
                {
                    let mut st = self.st();
                    if let Some(binding) = st.binding.as_mut() {
                        binding.title.clone_from(&title);
                    }
                    st.title_sent = Some(title.clone());
                }
                log::info(format!("the session is titled {title:?} now, was {was:?}"));
                if shared > 0 {
                    log::warn(format!(
                        "{shared} other active session(s) have the title {title:?} without case: in a conversation they share, a recipient name for it is refused as ambiguous (duplex and the connector compare without case); a task's `to` compares the exact title among live sessions and stays unique unless a live one has exactly this title"
                    ));
                }
            }
            Err(err) if matches!(err.status(), Some(404 | 405)) => {
                self.st().title_due_at = Some(now + TURN_UNSUPPORTED);
                log::info(format!(
                    "the broker takes no title change; the binding keeps {was:?}"
                ));
            }
            Err(err) if err.status() == Some(422) => {
                self.st().title_sent = Some(title.clone());
                log::warn(format!(
                    "the title {title:?} was refused and the binding keeps {was:?}: {}",
                    err.detail()
                ));
            }
            Err(err) => log::warn(format!(
                "the title {title:?} was not sent, tried again in {} s: {err}",
                TITLE_EVERY.as_secs()
            )),
        }
    }

    fn watch_failed(&self, what: &str, err: &AdapterError) {
        let message = failed_message(what, err);
        let mut st = self.st();
        if st.watch_error != message {
            log::warn(format!("session watch {message}"));
        }
        st.watch_error = message;
    }

    /// Keeps each limit failure for reporting, once per run. A new turn of the session drops
    /// the failures not yet reported and schedules the reported ones for a skip.
    fn take(&self, events: Vec<Event>) {
        let mut st = self.st();
        for event in events {
            match event {
                Event::Limit(limit) => {
                    if st.limit_runs.insert(limit.run_id.clone()) {
                        st.limits_pending.push(limit);
                    }
                }
                Event::Answered => {
                    st.limits_pending.clear();
                    let armed = std::mem::take(&mut st.limits_armed);
                    st.limits_skip.extend(armed);
                }
                Event::NoticeTaken { at } => {
                    if let Some(notice) = st.notice.as_mut()
                        && notice.taken_at.is_none()
                        && at >= notice.sent_at - TAKEN_SLACK
                    {
                        notice.taken_at = Some(at);
                    }
                }
            }
        }
    }

    /// Follows the notice through the thread and keeps a line in its queue for unread
    /// deliveries. Tells the broker when a turn took the line, and ends the line when that turn
    /// ends, read or not. Reports `codex.queue.drains`: a pass when the line was taken, a breach
    /// when the thread sat idle `DRAIN_SECONDS` with the line queued and no turn took it, the
    /// seconds counted sample by sample so a sleeping machine adds none. `idle_since` is when the
    /// thread's last turn ended, None while one runs; `queued` is whether Codex's own queue holds
    /// the line, None where it cannot be read.
    pub(crate) fn watch_notice(&self, idle_since: Option<f64>, queued: Option<bool>) {
        if !self.identity.one_notice() {
            return;
        }
        let at = self.at();
        let held = self.st().notice;
        if let Some(notice) = held {
            match notice.taken_at {
                Some(taken) => self.follow_taken(&notice, taken, idle_since),
                None => self.follow_queued(&notice, at, idle_since, queued),
            }
        }
        self.wake_unread(at);
    }

    fn follow_taken(&self, notice: &Notice, taken: f64, idle_since: Option<f64>) {
        if !notice.taken_reported {
            self.report_taken();
            self.report_runtime(vec![(Clause::CodexQueueDrains, Verdict::Pass)], None);
        }
        if idle_since.is_some_and(|idle| idle >= taken) {
            self.st().notice = None;
        }
    }

    /// Judges the line by what Codex's own queue holds. A line the queue no longer holds and no
    /// turn took within `LOST_SECONDS` (the desktop can delete or edit a queued line) is lost: it
    /// ends, so `wake_unread` sends another. The drains count only samples that saw the line in
    /// the queue; where the queue cannot be read, the line stays outstanding and nothing is judged.
    fn follow_queued(
        &self,
        notice: &Notice,
        at: f64,
        idle_since: Option<f64>,
        queued: Option<bool>,
    ) {
        match queued {
            None => return,
            Some(false) => {
                let mut st = self.st();
                // A queue sample cannot retire a newer line or a line
                // that a turn has already taken.
                let Some(current) = st.notice else { return };
                if current.taken_at.is_some() || current.sent_at != notice.sent_at {
                    return;
                }
                // A foreground read consumed the mail and the exact line
                // has left the queue. There is no lost wake to report.
                if st.pending.is_empty() && st.lines_sent == 0 {
                    st.notice = None;
                    return;
                }
                let since = notice.missing_since.unwrap_or(at);
                if at - since >= LOST_SECONDS {
                    st.notice = None;
                    st.last_error = format!(
                        "the notice sent at {:.0} left the Codex queue by {since:.0} and no turn took it; a new line goes out",
                        notice.sent_at
                    );
                    log::warn(st.last_error.clone());
                } else if let Some(held) = st.notice.as_mut() {
                    held.missing_since = Some(since);
                    held.watched_at = None;
                }
                return;
            }
            Some(true) => {
                if let Some(held) = self.st().notice.as_mut() {
                    held.missing_since = None;
                }
            }
        }
        let Some(idle) = idle_since else {
            // A turn runs, so the queue is not waiting on an idle thread.
            if let Some(held) = self.st().notice.as_mut() {
                held.queued_for = 0.0;
                held.watched_at = None;
            }
            return;
        };
        if notice.undrained {
            return;
        }
        let gap = notice
            .watched_at
            .map_or(0.0, |seen| (at - seen).clamp(0.0, WATCH_GAP));
        let waited = notice.queued_for + gap;
        if let Some(held) = self.st().notice.as_mut() {
            held.queued_for = waited;
            held.watched_at = Some(at);
        }
        let detail = format!(
            "the notice was sent at {:.0} and the thread ended its turn at {idle:.0}; no queue turn took it; thread {}",
            notice.sent_at,
            self.identity.native_id()
        );
        if let Some(judged) = classify(&Observation::Undrained {
            waited,
            detail: &detail,
        }) {
            self.report_runtime(vec![judged], None);
            if let Some(held) = self.st().notice.as_mut() {
                held.undrained = true;
            }
        }
    }

    /// Sends a line for deliveries the session has not read when none is in the queue or in a
    /// running turn: a line that ended with its turn, or one that failed to send. A failed send
    /// is tried again after `LINE_RETRY`.
    fn wake_unread(&self, at: f64) {
        // A read or a send owns the handover. Leave the watcher free to
        // sample the turn and reconsider on the next tick.
        let _hand = match self.handover.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return,
            Err(std::sync::TryLockError::Poisoned(err)) => err.into_inner(),
        };
        let live_delivery = {
            let mut st = self.st();
            if st.notice.is_some()
                || st.pending.is_empty()
                || st.line_retry_at.is_some_and(|retry| at < retry)
            {
                return;
            }
            let now = (self.monotonic)();
            if st.live(now) && st.read_by.is_some_and(|until| now < until) {
                return;
            }
            st.read_by.take().and_then(|_| {
                st.pending
                    .iter()
                    .find(|p| !p.accepted)
                    .map(|p| p.delivery_id.clone())
            })
        };
        if let Some(id) = live_delivery {
            // Reuse the initial handover path, including broker requeue on a breach.
            if let Err(err) = self.deliver_wake(duplex_proto::wake::NOTICE_LINE, &id) {
                log::warn(format!("cannot report the fallback wake: {err}"));
            }
        } else if let Err(failure) = self.ensure_line(None, false) {
            log::warn(format!("the notice was not sent: {}", failure.reason));
        }
    }

    /// Tells the broker the notice was taken, for each delivery waiting behind it; a broker
    /// without the route is left alone.
    fn report_taken(&self) {
        let waiting: Vec<String> = self
            .st()
            .pending
            .iter()
            .filter(|p| p.accepted)
            .map(|p| p.delivery_id.clone())
            .collect();
        for id in waiting {
            match self.post(&format!("/api/adapter/deliveries/{id}/taken"), None) {
                Ok(_) => {}
                Err(err) if matches!(err.status(), Some(404 | 405 | 409 | 422)) => {
                    log::info(format!("taken report for {id} refused: {}", err.detail()));
                }
                Err(err) => {
                    log::warn(format!("taken report for {id} not sent: {err}"));
                    return;
                }
            }
        }
        if let Some(held) = self.st().notice.as_mut() {
            held.taken_reported = true;
        }
    }

    /// Sends a reading, whatever was sent before: the claim sends readings too, so only the
    /// broker, ordering them by seq, knows which one it holds.
    fn report_turn(&self, reading: &duplex_proto::contract::TurnBody) -> Result<(), AdapterError> {
        if self
            .st()
            .turn_retry_at
            .is_some_and(|at| Instant::now() < at)
        {
            return Ok(());
        }
        let body =
            serde_json::to_value(reading).map_err(|e| AdapterError::Invalid(e.to_string()))?;
        if let Err(err) = self.post("/api/adapter/turn", Some(&body)) {
            let wait = if matches!(err.status(), Some(404 | 405)) {
                TURN_UNSUPPORTED
            } else {
                TURN_RETRY
            };
            self.st().turn_retry_at = Some(Instant::now() + wait);
            return Err(err.into());
        }
        Ok(())
    }

    /// Skips the resumes the session answered itself, then reports new failures. A refusal the
    /// broker will repeat drops the item; any other error keeps it.
    fn report_limits(&self) -> Result<(), AdapterError> {
        loop {
            let Some(first) = self.st().limits_skip.first().cloned() else {
                break;
            };
            let path = format!("/api/adapter/limits/{}/skip", quote(&first, ":"));
            self.final_call(&path, &json!({"reason": "answered"}))?;
            self.st().limits_skip.remove(0);
        }
        loop {
            let Some(limit) = self.st().limits_pending.first().cloned() else {
                break;
            };
            let row = self.final_call("/api/adapter/limits", &limit_body(&limit))?;
            self.st().limits_pending.remove(0);
            if let Some(row) = row
                && row.get("state").and_then(Value::as_str) == Some("armed")
                && let Some(id) = row.get("id").and_then(Value::as_str)
            {
                self.st().limits_armed.push(id.to_owned());
            }
        }
        Ok(())
    }

    /// A POST whose refusal the broker will repeat is logged and dropped: `Ok(None)`.
    fn final_call(&self, path: &str, body: &Value) -> Result<Option<Value>, AdapterError> {
        match self.post(path, Some(body)) {
            Ok(value) => Ok(Some(value)),
            Err(err) if err.status().is_some_and(|s| FINAL_STATUSES.contains(&s)) => {
                log::info(format!("POST {path} refused: {}", err.detail()));
                Ok(None)
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Serves the broker until the owner retires the session.
    pub fn serve(&self) {
        let mut attempt = 0usize;
        loop {
            match self.serve_step(&mut attempt) {
                Ok(()) => {}
                Err(AdapterError::Broker(err)) if err.status().is_some() => {
                    self.st().last_error = err.to_string();
                    if err.status() == Some(410) {
                        // The owner retired this session: stop, never register again.
                        self.st().retired = true;
                        return;
                    }
                    if matches!(err.status(), Some(401 | 403)) {
                        // The token no longer names a live lease: register again.
                        self.st().binding = None;
                    }
                    backoff(&mut attempt);
                }
                Err(err) => {
                    self.st().last_error = err.to_string();
                    backoff(&mut attempt);
                }
            }
        }
    }

    fn serve_step(&self, attempt: &mut usize) -> Result<(), AdapterError> {
        let unbound = self.st().binding.is_none();
        if unbound && self.register_for(Registration::IfUnbound)? {
            log::info(format!(
                "registered with the broker as {}",
                self.binding_id()
            ));
        }
        let due = self
            .st()
            .stream_retry_at
            .is_none_or(|at| Instant::now() >= at);
        if due {
            return self.stream(attempt);
        }
        let took = self.poll_once()?;
        *attempt = 0;
        self.st().last_error.clear();
        if !took {
            std::thread::sleep(Duration::from_secs_f64(self.config.poll_seconds));
        }
        Ok(())
    }

    fn drain(&self) -> Result<(), AdapterError> {
        while self.poll_once()? {}
        Ok(())
    }

    /// Claims on each nudge from the broker's adapter stream instead of polling. Returns when
    /// the broker has no stream, so the loop polls; fails when the stream does.
    fn stream(&self, attempt: &mut usize) -> Result<(), AdapterError> {
        let token = self.st().token.clone();
        let mut request = self
            .client
            .ws_url("/api/adapter/stream")
            .into_client_request()
            .map_err(|e| AdapterError::Io(e.to_string()))?;
        request.headers_mut().insert(
            "Authorization",
            format!("Bearer {token}")
                .parse()
                .map_err(|_| AdapterError::Invalid("the token is not a header".into()))?,
        );
        let mut socket = match tungstenite::connect(request) {
            Ok((socket, _)) => socket,
            Err(WsError::Http(answer)) => {
                let mut st = self.st();
                st.stream = "unsupported";
                st.stream_retry_at = Some(Instant::now() + STREAM_RETRY);
                log::info(format!(
                    "the broker has no adapter stream (HTTP {}); polling",
                    answer.status()
                ));
                return Ok(());
            }
            Err(err) => return Err(AdapterError::Io(format!("adapter stream: {err}"))),
        };
        if let MaybeTlsStream::Plain(tcp) = socket.get_mut() {
            tcp.set_read_timeout(Some(STREAM_FALLBACK))
                .map_err(|e| AdapterError::Io(e.to_string()))?;
        }
        self.st().stream = "open";
        *attempt = 0;
        let ended = self.stream_frames(&mut socket);
        let mut st = self.st();
        if st.stream == "open" {
            st.stream = "closed";
        }
        drop(st);
        ended
    }

    fn stream_frames<S: io::Read + io::Write>(
        &self,
        socket: &mut tungstenite::WebSocket<S>,
    ) -> Result<(), AdapterError> {
        loop {
            let frame = match socket.read() {
                Ok(Message::Text(text)) => {
                    serde_json::from_str::<Value>(&text).unwrap_or(Value::Null)
                }
                Ok(Message::Close(_)) => {
                    return Err(AdapterError::Io("adapter stream closed".into()));
                }
                Ok(_) => continue,
                // A quiet stream: claim anyway, as a net under a lost nudge.
                Err(WsError::Io(e))
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    json!({"type": "nudge"})
                }
                Err(e) => return Err(AdapterError::Io(format!("adapter stream closed: {e}"))),
            };
            match frame.get("type").and_then(Value::as_str) {
                Some("error") => {
                    return Err(AdapterError::Broker(BrokerError::Status {
                        code: 401,
                        detail: frame
                            .get("detail")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    }));
                }
                Some("nudge") => {
                    self.drain()?;
                    self.st().last_error.clear();
                }
                _ => {}
            }
        }
    }
}

fn backoff(attempt: &mut usize) {
    std::thread::sleep(Duration::from_secs_f64(
        BACKOFF[(*attempt).min(BACKOFF.len() - 1)],
    ));
    *attempt += 1;
}

fn limit_body(limit: &Limit) -> Value {
    json!({
        "run_id": limit.run_id,
        "source": limit.source,
        "matched": limit.matched,
        "failed_at": limit.failed_at,
        "reset_at": limit.reset_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdapterConfig;
    use crate::identity::{CodexTask, Participant};

    fn offline_codex() -> Adapter {
        Adapter::new(
            AdapterConfig {
                broker_url: "http://127.0.0.1:1".into(),
                enrollment_token: String::new(),
                poll_seconds: 1.0,
                token_dir: None,
            },
            Participant::Codex(CodexTask {
                thread_id: "test-thread".into(),
                title_text: "Test".into(),
                cwd: "/".into(),
                codex_argv: vec![],
            }),
        )
    }

    #[test]
    fn a_matching_binding_without_session_ownership_cannot_listen() {
        let adapter = offline_codex();
        adapter.st().binding = Some(serde_json::from_value(json!({"id":"b1"})).unwrap());
        assert!(adapter.listen("test-thread", "b1").is_err());
    }

    #[test]
    fn a_missing_queue_sample_can_only_retire_the_exact_read_notice() {
        let adapter = offline_codex();
        let line = Notice::new(100.0);
        let mut taken = line;
        taken.taken_at = Some(101.0);
        for current in [taken, Notice::new(102.0)] {
            adapter.st().notice = Some(current);
            adapter.follow_queued(&line, 110.0, None, Some(false));
            let kept = adapter.st().notice.expect("stale sample discarded");
            assert_eq!(kept.sent_at, current.sent_at);
            assert!(kept.missing_since.is_none());
        }
        // A read may still be in progress with the inbox temporarily empty.
        adapter.st().notice = Some(line);
        adapter.st().lines_sent = 1;
        adapter.follow_queued(&line, 110.0, None, Some(false));
        let pending = adapter.st().notice.expect("read has not finished");
        assert_eq!(pending.missing_since, Some(110.0));
        adapter.st().lines_sent = 0;
        adapter.follow_queued(&pending, 111.0, None, Some(false));
        assert!(adapter.st().notice.is_none());
        assert!(adapter.st().last_error.is_empty());
    }
}
