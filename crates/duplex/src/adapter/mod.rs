//! The broker's adapter side for one session: registers it, claims each delivery and wakes the
//! session with the fixed line, hands the text over through `receive`, and reports the
//! session's turn state and usage limits beside, and what it sees of the runtime contract.
//!
//! The message text never goes into the wake line: it is read with `bridge_receive`, so it
//! arrives as tool data, not as a prompt.

mod chat;
mod flows;
pub mod lock;
mod serve;

use crate::compat::adapter_info;
use crate::config::AdapterConfig;
use crate::identity::{Participant, default_home};
use crate::log;
use crate::paging::PageError;
use crate::policy::mode_refusal;
use crate::runtime::contract::{judge_wake, registration};
use crate::runtime::{
    Clause, Evidence, Exit, HOLD_UNKNOWN, Verdict, WakeOutcome, held_by, probe, summary,
    with_open_breaches,
};
use crate::watch::{Limit, Source, Turn};
use duplex_proto::client::Method;
use duplex_proto::contract::{
    Binding, Claim, Claimed, DeliveryState, FINAL_STATUSES, Refusal, Registered, Rewake, TurnBody,
};
use duplex_proto::wake::{NOTICE_LINE, wake_line};
use duplex_proto::{BrokerClient, BrokerError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const BACKOFF: [f64; 5] = [2.0, 5.0, 15.0, 30.0, 60.0];
/// A failed wake is tried once more after this many seconds, then reported failed: 2 s covers
/// a transient pipe or queue error.
pub const WAKE_RETRY: f64 = 2.0;
/// With the broker's adapter stream open, a claim runs on each nudge and, as a net under a
/// lost nudge, after this many quiet seconds.
pub const STREAM_FALLBACK: Duration = Duration::from_secs(60);
/// A broker without the stream is polled; the stream is tried again after this long.
pub const STREAM_RETRY: Duration = Duration::from_secs(600);
/// How often the session's turn state and transcript are read.
pub const WATCH_SECONDS: f64 = 2.0;
const LISTENER_TTL: Duration = Duration::from_secs(15);
const READ_GRACE: Duration = Duration::from_secs(25);
/// How soon a failed turn-state report is tried again (a broker without the route: after
/// `TURN_UNSUPPORTED`).
pub const TURN_RETRY: Duration = Duration::from_secs(15);
pub const TURN_UNSUPPORTED: Duration = Duration::from_secs(600);
/// How often the watch reads the session's own title for a rename, on the monotonic clock.
pub const TITLE_EVERY: Duration = Duration::from_secs(30);
/// Deliveries a read claims from the broker at most, beyond the ones it was already handed.
pub const DRAIN_LIMIT: usize = 200;
/// A turn the rollout shows this many seconds before the notice went out is not the notice's.
const TAKEN_SLACK: f64 = 1.0;
/// Lines a sample sends for a session between its reads. A line the broker or a new delivery
/// asks for is not counted against it.
const LINES_PER_READ: u32 = 2;
/// A line that failed to send is tried again by a sample after this many seconds.
const LINE_RETRY: f64 = 30.0;
/// A line gone from Codex's queue this long with no turn shown taking it was removed, not taken:
/// a turn starts before Codex deletes the row, and its rollout line follows within moments.
const LOST_SECONDS: f64 = 30.0;
/// A gap between two samples longer than this is the machine or the process asleep, not time the
/// session spent unanswered; the excess is not counted.
const WATCH_GAP: f64 = 3.0 * WATCH_SECONDS;

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Why an adapter call failed.
#[derive(Debug)]
pub enum AdapterError {
    Broker(BrokerError),
    /// A wake or a file failed.
    Io(String),
    /// A refusal for the session: bad names, a page that cannot be made.
    Invalid(String),
}

impl AdapterError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Broker(e) => e.status(),
            _ => None,
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Broker(e) if e.status().is_some() => e.detail().to_owned(),
            other => other.to_string(),
        }
    }
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Broker(e) => write!(f, "{e}"),
            Self::Io(s) | Self::Invalid(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for AdapterError {}

impl From<BrokerError> for AdapterError {
    fn from(e: BrokerError) -> Self {
        Self::Broker(e)
    }
}

impl From<io::Error> for AdapterError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<PageError> for AdapterError {
    fn from(e: PageError) -> Self {
        Self::Invalid(e.0)
    }
}

/// A delivery claimed and woken, waiting for `receive`.
#[derive(Clone)]
pub(crate) struct Pending {
    pub delivery_id: String,
    pub message: Value,
    pub conversation: Value,
    /// The broker has the hand-over as accepted.
    pub accepted: bool,
}

/// The wake line in a Codex thread's queue: sent, then taken by a turn, then gone when that turn
/// ends. A live client can retire an exact queued fallback after a confirmed
/// read. The watcher observes that through the read-only queue view.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Notice {
    pub sent_at: f64,
    /// When a turn took it; None while it waits in the thread's queue.
    pub taken_at: Option<f64>,
    /// The broker has been told the pending deliveries were taken.
    pub taken_reported: bool,
    /// `codex.queue.drains` was reported breached for it.
    pub undrained: bool,
    /// Seconds the thread sat idle with the line queued, summed over the samples that saw it so
    /// that time asleep adds none.
    pub queued_for: f64,
    /// When a sample last saw the line queued, on the adapter's clock.
    pub watched_at: Option<f64>,
    /// When a sample first found Codex's queue without the line, on the adapter's clock.
    pub missing_since: Option<f64>,
}

impl Notice {
    pub(crate) fn new(sent_at: f64) -> Self {
        Self {
            sent_at,
            taken_at: None,
            taken_reported: false,
            undrained: false,
            queued_for: 0.0,
            watched_at: None,
            missing_since: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    pub binding: Option<Binding>,
    pub token: String,
    pub owner_name: String,
    /// In claim order; `keep` puts deliveries back ahead of newer ones.
    pub pending: Vec<Pending>,
    /// message id -> (delivery id, author id)
    pub consumed: HashMap<String, (String, String)>,
    pub stream: &'static str,
    pub stream_retry_at: Option<Instant>,
    pub last_error: String,
    pub retired: bool,
    pub adapter: Option<Value>,
    pub turn_read: Option<Turn>,
    pub watch_error: String,
    pub turn_retry_at: Option<Instant>,
    pub receipts_held: Vec<Value>,
    pub entries_held: Vec<Value>,
    pub limit_runs: HashSet<String>,
    pub limits_pending: Vec<Limit>,
    pub limits_armed: Vec<String>,
    pub limits_skip: Vec<String>,
    /// Each contract clause's latest verdict, from the probes and from run time.
    pub contract: BTreeMap<Clause, Verdict>,
    /// The verdict kind the broker last accepted for each clause since registration.
    pub reported: HashMap<Clause, &'static str>,
    /// The latest run verdict of each clause the broker has not accepted yet.
    pub outbox: BTreeMap<Clause, Verdict>,
    /// The wake line in the thread's queue or in the turn that took it, if the session is woken
    /// by notices.
    pub notice: Option<Notice>,
    /// Heartbeat, fixed deadline for an unread live signal and change counter.
    listen_until: Option<Instant>,
    read_by: Option<Instant>,
    mail_sequence: u64,
    /// Lines sent for the session since it last read.
    pub lines_sent: u32,
    /// A line that failed to send is not tried again by a sample before this, on the clock.
    pub line_retry_at: Option<f64>,
    /// A broker without the runtime route is not sent reports again before this.
    pub runtime_retry_at: Option<Instant>,
    /// When the session's own title is next read for a rename, on the monotonic clock.
    pub title_due_at: Option<Instant>,
    /// The title last sent to the broker, by the registration or a rename, whether it took it or
    /// refused it for good: a rename is sent only when the session's name differs from it, so no
    /// difference between this and the broker's copy can resend it.
    pub title_sent: Option<String>,
    /// What the broker said of this session's request to be released, after a registration it
    /// refused for want of the current token (`POST /api/adapter/recover`); None once registered.
    pub recovery: Option<Value>,
}

impl State {
    fn live(&self, now: Instant) -> bool {
        self.listen_until.is_some_and(|at| now < at)
            && self
                .turn_read
                .is_some_and(|t| t.state == crate::watch::TurnState::Busy)
    }
}

/// A wake that did not wake: why, and whether the broker took the delivery back.
pub(crate) struct WakeFailure {
    pub reason: String,
    pub requeued: bool,
}

type Wake = Box<dyn Fn(&str) -> WakeOutcome + Send + Sync>;
type Clock = Box<dyn Fn() -> f64 + Send + Sync>;
type Monotonic = Box<dyn Fn() -> Instant + Send + Sync>;

enum Registration {
    Explicit,
    IfUnbound,
    ClientCall,
}

pub struct Adapter {
    pub config: AdapterConfig,
    pub identity: Participant,
    pub(crate) client: BrokerClient,
    pub(crate) wake: Wake,
    /// The time the notice's waits are measured by, epoch seconds.
    pub clock: Clock,
    /// The time cadences are kept by, which a wall-clock step does not move.
    pub monotonic: Monotonic,
    pub wake_retry: Duration,
    pub home: PathBuf,
    pub(crate) state: Mutex<State>,
    /// Held across a hand-over: a queued Codex wake can run, and call `bridge_receive`,
    /// before the wake call returns.
    pub(crate) handover: Mutex<()>,
    /// A reading and its number, together: the next sequence number.
    pub(crate) reading: Mutex<u64>,
    pub(crate) source: Mutex<Box<dyn Source>>,
    /// Held while the outbox is sent, so a verdict goes to the broker once.
    pub(crate) outgoing: Mutex<()>,
    /// This session's lock file (`lock`): one adapter per session on this machine registers, so a
    /// second `duplex mcp` with the same session (one a shell in the session started) never
    /// rotates the token from under the one serving it, and the one the client calls takes it over.
    pub(crate) session_lock: Mutex<lock::SessionHold>,
}

impl Adapter {
    pub fn new(config: AdapterConfig, identity: Participant) -> Self {
        let home = default_home();
        let source = identity.source(&home, now());
        let wake_identity = identity.clone();
        Self::with_parts(
            config,
            identity,
            home,
            source,
            Box::new(move |text| wake_identity.wake(text)),
        )
    }

    /// The adapter with its wake and its session reader given, for tests.
    pub fn with_parts(
        config: AdapterConfig,
        identity: Participant,
        home: PathBuf,
        source: Box<dyn Source>,
        wake: Wake,
    ) -> Self {
        let client = BrokerClient::new(&config.broker_url, Duration::from_secs(15))
            .declaring(identity.declared_client(), Some(identity.native_id()));
        Self {
            config,
            identity,
            client,
            wake,
            clock: Box::new(now),
            monotonic: Box::new(Instant::now),
            wake_retry: Duration::from_secs_f64(WAKE_RETRY),
            home,
            state: Mutex::new(State {
                stream: "closed",
                owner_name: "the owner".to_owned(),
                ..State::default()
            }),
            handover: Mutex::new(()),
            reading: Mutex::new(0),
            source: Mutex::new(source),
            outgoing: Mutex::new(()),
            session_lock: Mutex::new(lock::SessionHold::Unheld),
        }
    }

    pub(crate) fn at(&self) -> f64 {
        (self.clock)()
    }

    pub(crate) fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn reading(&self) -> std::sync::MutexGuard<'_, u64> {
        self.reading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn peek_turn(&self) -> Turn {
        self.source
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .peek_turn()
    }

    pub fn owner_name(&self) -> String {
        self.st().owner_name.clone()
    }

    pub fn binding_id(&self) -> String {
        self.st()
            .binding
            .as_ref()
            .map_or_else(String::new, |b| b.id.clone())
    }

    pub fn title(&self) -> String {
        let bound = self.st().binding.as_ref().map(|b| b.title.clone());
        bound.unwrap_or_else(|| self.identity.title(&self.home))
    }

    pub fn is_registered(&self) -> bool {
        let st = self.st();
        st.binding.is_some() && !st.retired
    }

    /// A short-lived, process-local listener for this Codex task. A poll
    /// never takes over a session, calls the broker, or reads messages.
    pub fn listen(&self, thread: &str, binding: &str) -> Result<Value, AdapterError> {
        let held = self
            .session_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut st = self.st();
        if !held.serves()
            || !self.identity.one_notice()
            || self.identity.native_id() != thread
            || st.retired
            || st.binding.as_ref().is_none_or(|b| b.id != binding)
        {
            return Err(AdapterError::Invalid(
                "the active Codex thread and binding must match".into(),
            ));
        }
        let turn = st.turn_read.map(|turn| turn.state.as_str());
        st.listen_until = (turn == Some("busy")).then(|| (self.monotonic)() + LISTENER_TTL);
        Ok(json!({
            "binding_id": binding, "turn": turn, "stream": st.stream,
            "pending": st.pending.len() + st.entries_held.len(),
            "sequence": st.mail_sequence,
            "notice": st.notice.map(|n| if n.taken_at.is_some() {"taken"} else {"queued"}),
        }))
    }

    /// Only a live reader of an automatic message gets this grace period.
    /// Polls cannot postpone the fallback for a delivery already signalled.
    fn signal_listener(&self, st: &mut State) -> bool {
        if !self.identity.one_notice() {
            return false;
        }
        let automatic = st
            .pending
            .iter()
            .all(|p| p.message.get("mode").is_none_or(|mode| mode == "auto"));
        st.mail_sequence = st.mail_sequence.wrapping_add(1);
        let now = (self.monotonic)();
        if automatic && st.notice.is_none() && st.live(now) {
            st.read_by.get_or_insert(now + READ_GRACE);
            return true;
        }
        false
    }

    pub fn status(&self) -> Value {
        let st = self.st();
        let mut out = json!({
            "broker": self.config.broker_url,
            "registered": st.binding.is_some() && !st.retired,
            "retired": st.retired,
            "binding_id": st.binding.as_ref().map(|b| &b.id),
            "title": st.binding.as_ref().map(|b| &b.title),
            "pending": st.pending.len(),
            "stream": st.stream,
            "last_error": st.last_error,
            "adapter": st.adapter,
            "turn": st.turn_read.map(|t| t.state.as_str()),
            "watch_error": st.watch_error,
            "runtime_unsent": st.outbox.len(),
            "notice": st
                .notice
                .map(|n| if n.taken_at.is_some() { "taken" } else { "queued" }),
            "recovery": st.recovery,
        });
        if let Some(adapter) = &st.adapter {
            let runtime: HashMap<String, String> = adapter["runtime"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            out["runtime_contract"] = summary(&runtime, &adapter["built_against"], &st.contract);
        }
        out
    }

    /// Adds to `status` what the broker says of this binding: whether it counts the adapter
    /// behind the newest among active sessions, the live runtime breaches on its version, and
    /// the runtime hold, if any, that keeps it from claiming (`runtime_hold`). A broker before
    /// any of these has no such answer.
    pub fn standing(&self, status: &mut Value) {
        let (behind, breaches, hold) = match self.call(Method::Get, "/api/adapter/binding", None) {
            Ok(binding) => (
                binding
                    .get("adapter_behind")
                    .cloned()
                    .unwrap_or(Value::Null),
                binding
                    .get("runtime_breaches")
                    .and_then(Value::as_array)
                    .cloned(),
                held_by(binding.get("runtime_hold")),
            ),
            Err(e) if e.status() == Some(404) => (
                json!("unknown: the broker does not report it"),
                None,
                json!(HOLD_UNKNOWN),
            ),
            Err(e) => (
                json!(format!("unknown: {e}")),
                None,
                json!(format!("unknown: {e}")),
            ),
        };
        status["adapter_behind"] = behind;
        status["runtime_hold"] = hold;
        let mine = status["adapter"]["version"]
            .as_str()
            .unwrap_or(env!("CARGO_PKG_VERSION"))
            .to_owned();
        if let Some(contract) = status.get_mut("runtime_contract") {
            with_open_breaches(contract, breaches.as_deref(), &mine);
        }
    }

    /// A call as this session's binding.
    pub(crate) fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, BrokerError> {
        let token = self.st().token.clone();
        self.client.call(method, path, body, &token)
    }

    pub(crate) fn post(&self, path: &str, body: Option<&Value>) -> Result<Value, BrokerError> {
        self.call(Method::Post, path, body)
    }

    pub(crate) fn get(&self, path: &str) -> Result<Value, BrokerError> {
        self.call(Method::Get, path, None)
    }

    /// This session's file in the token folder, with `extension`: `token` holds its binding token,
    /// `lock` is held by the one adapter serving it.
    fn session_file(&self, extension: &str) -> Option<PathBuf> {
        let dir = self.config.token_dir.as_ref()?;
        let digest = Sha256::digest(self.identity.native_id().as_bytes());
        let key: String = digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            .chars()
            .take(24)
            .collect();
        Some(dir.join(format!("{}-{key}.{extension}", self.identity.provider())))
    }

    /// The tokens this session may hold, the stored one first: the file is what the last
    /// registration on this machine wrote, so it is newer than this process's copy whenever another
    /// process registered since. The copy in memory follows, for a store that could not be written.
    fn held_tokens(&self) -> Vec<String> {
        let stored = self
            .session_file("token")
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| t.trim().to_owned());
        let mut tokens: Vec<String> = Vec::new();
        for token in [stored, Some(self.st().token.clone())]
            .into_iter()
            .flatten()
        {
            if !token.is_empty() && !tokens.contains(&token) {
                tokens.push(token);
            }
        }
        tokens
    }

    /// Writes the token next to the others, replacing the file in one step so a reader never sees
    /// half of it. A failure is logged: the copy in memory still serves this process.
    fn keep_token(&self, token: &str) {
        let Some(path) = self.session_file("token") else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let fresh = path.with_extension(format!("token.{}", std::process::id()));
        let written = std::fs::write(&fresh, token).and_then(|()| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o600))?;
            }
            std::fs::rename(&fresh, &path)
        });
        if let Err(err) = written {
            let _ = std::fs::remove_file(&fresh);
            log::warn(format!(
                "the binding token could not be stored in {}: {err}; a restart will need the owner to release the session",
                path.display()
            ));
        }
    }

    /// Keeps the session guard from the decision to register through storing the new lease.
    /// The broker loop can arrive while a client call is taking over; when it enters, it checks
    /// whether that call already registered.
    fn register_for(&self, reason: Registration) -> Result<bool, AdapterError> {
        let mut held = self
            .session_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match reason {
            Registration::IfUnbound if self.st().binding.is_some() => return Ok(false),
            Registration::ClientCall if held.serves() => return Ok(false),
            _ => {}
        }
        if !held.serves() {
            *held = match self.session_file("lock") {
                Some(path) => lock::take(&path, matches!(reason, Registration::ClientCall))
                    .map_err(|refused| AdapterError::Invalid(refused.0))?,
                None => lock::SessionHold::Unlockable,
            };
        }
        self.register_held()?;
        Ok(true)
    }

    /// Lets go of the session's lock when another process asked for it: that process is the one
    /// the client calls. This lease ends when it registers; this process registers again only once
    /// it is called or the lock is free. Run from the watch loop.
    pub fn yield_session(&self) {
        let Some(path) = self.session_file("lock") else {
            return;
        };
        let mut held = self
            .session_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(*held, lock::SessionHold::Held(_)) {
            return;
        }
        if let Some(asker) = lock::asked_for(&path) {
            *held = lock::SessionHold::Unheld;
            log::warn(format!(
                "process {asker} was called for this session and takes it over; this one stops serving it"
            ));
        }
    }

    /// Serves the session from this process because its client called it here: takes the lock
    /// over from any other process and registers. A process that holds the lock is left as it is
    /// (registered, retired, or waiting on the owner's release).
    pub fn answer_call(&self) -> Result<(), AdapterError> {
        self.register_for(Registration::ClientCall).map(|_| ())
    }

    /// After a registration refused for want of the current token: asks the broker to tell the
    /// owner, who releases the session if it is this one. It moves nothing at the broker; the next
    /// registration after a release takes the binding back. Asked once per process; a broker before
    /// the route (404, 405) is noted.
    fn ask_recovery(&self) {
        if self.st().recovery.is_some() {
            return;
        }
        let body = json!({
            "provider": self.identity.provider(),
            "native_id": self.identity.native_id(),
        });
        let answer = self.client.call(
            Method::Post,
            "/api/adapter/recover",
            Some(&body),
            &self.config.enrollment_token,
        );
        let mut owner = self.owner_name();
        let recovery = match answer {
            Ok(mut answer) => {
                if let Some(name) = answer["owner_name"].as_str().filter(|n| !n.is_empty()) {
                    name.clone_into(&mut owner);
                    self.st().owner_name = owner.clone();
                }
                answer["detail"] = json!(format!(
                    "this session's adapter token is lost; {owner} was asked in the Duplex broker conversation to release it, and it registers again by itself once released"
                ));
                answer
            }
            Err(err) if matches!(err.status(), Some(404 | 405)) => json!({
                "state": "unsupported",
                "detail": format!("the broker takes no recovery requests: {owner} must release this session (duplex owner release)"),
            }),
            Err(err) => {
                log::warn(format!("the recovery request was not sent: {err}"));
                return;
            }
        };
        log::warn(format!(
            "registration refused: {}",
            recovery["detail"].as_str().unwrap_or("")
        ));
        self.st().recovery = Some(recovery);
    }

    /// This adapter's version, commit, built-against and runtime versions, and `contract`:
    /// the start-time probes and what the session's history showed. Never blocks
    /// registration: without them the broker reads the adapter as old.
    fn describe_self(&self) -> Value {
        let runtime = self.identity.runtime(&self.home);
        let cache = self.home.join(".duplex-chat").join("probes.json");
        let mut found = probe::at_start(&self.identity, &self.home, &runtime, &cache);
        found.extend(
            self.source
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .start_contract(),
        );
        let mut info = adapter_info(&runtime);
        if let Participant::Claude(session) = &self.identity
            && let Some(frontend) = session.frontend(&self.home)
        {
            info["claude_frontend"] = json!(frontend);
        }
        if let Some(name) = runtime.keys().next() {
            info["contract"] = registration(name, &found);
        }
        self.st().contract.extend(found);
        info
    }

    /// Queues run-check verdicts and sends them (`send_runtime`). Only a clause with a run check is
    /// reported: the broker keeps a run report apart from the start check's, so one of a clause that
    /// is checked only at start would open a breach no pass could close. A pass repeating the
    /// latest known verdict of its clause is dropped; any other change waits in the outbox, the
    /// latest per clause, until the broker accepts it. Returns whether the broker says it requeued
    /// `delivery_id`, which rides only on a breach sent now.
    pub(crate) fn report_runtime(
        &self,
        verdicts: Vec<(Clause, Verdict)>,
        delivery_id: Option<&str>,
    ) -> bool {
        {
            let mut st = self.st();
            for (clause, verdict) in verdicts {
                if !clause.run_checked() {
                    log::warn(format!(
                        "{} is checked at start only; its {} is not a run-time report",
                        clause.name(),
                        verdict.kind()
                    ));
                    continue;
                }
                st.contract.insert(clause, verdict.clone());
                let known = st
                    .outbox
                    .get(&clause)
                    .map(Verdict::kind)
                    .or_else(|| st.reported.get(&clause).copied());
                if verdict == Verdict::Pass && known == Some("pass") {
                    continue;
                }
                st.outbox.insert(clause, verdict);
            }
        }
        self.send_runtime(delivery_id)
    }

    /// Sends every verdict in the outbox. One leaves it only when the broker answers 2xx, so a failed
    /// post, a broker without the route (not sent again for `TURN_UNSUPPORTED`) and a session not
    /// yet bound all keep it for the next sample.
    pub(crate) fn send_runtime(&self, delivery_id: Option<&str>) -> bool {
        let _sending = self
            .outgoing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let queued: Vec<(Clause, Verdict)> = {
            let st = self.st();
            if st.binding.is_none() || st.runtime_retry_at.is_some_and(|at| Instant::now() < at) {
                return false;
            }
            st.outbox.iter().map(|(c, v)| (*c, v.clone())).collect()
        };
        let mut requeued = false;
        for (clause, verdict) in queued {
            let back = delivery_id.filter(|_| matches!(verdict, Verdict::Breach(_)));
            let mut body = verdict.to_json();
            body["clause"] = json!(clause.name());
            if let Some(id) = back {
                body["delivery_id"] = json!(id);
            }
            match self.post("/api/adapter/runtime", Some(&body)) {
                Ok(answer) => {
                    let mut st = self.st();
                    if st.outbox.get(&clause) == Some(&verdict) {
                        st.outbox.remove(&clause);
                    }
                    st.reported.insert(clause, verdict.kind());
                    requeued |=
                        back.is_some() && answer.get("requeued") == Some(&Value::Bool(true));
                }
                Err(err) if matches!(err.status(), Some(404 | 405)) => {
                    self.st().runtime_retry_at = Some(Instant::now() + TURN_UNSUPPORTED);
                    log::info(format!(
                        "the broker takes no runtime reports; {} {} not sent",
                        clause.name(),
                        verdict.kind()
                    ));
                    break;
                }
                Err(err) if err.status().is_some_and(|s| FINAL_STATUSES.contains(&s)) => {
                    // The broker refuses this verdict and will every time: it leaves the outbox
                    // and the clauses after it are still sent.
                    let mut st = self.st();
                    if st.outbox.get(&clause) == Some(&verdict) {
                        st.outbox.remove(&clause);
                    }
                    log::warn(format!(
                        "runtime report {} {} refused and dropped: {}",
                        clause.name(),
                        verdict.kind(),
                        err.detail()
                    ));
                }
                Err(err) => {
                    log::warn(format!(
                        "runtime report {} {} not sent, kept for the next sample: {err}",
                        clause.name(),
                        verdict.kind()
                    ));
                    break;
                }
            }
        }
        requeued
    }

    pub fn register(&self) -> Result<(), AdapterError> {
        self.register_for(Registration::Explicit).map(|_| ())
    }

    fn register_held(&self) -> Result<(), AdapterError> {
        let have = self.st().adapter.is_some();
        if !have {
            let info = self.describe_self();
            self.st().adapter = Some(info);
        }
        let adapter = self.st().adapter.clone();
        let title = self.identity.title(&self.home);
        let delivery = if self.identity.on_demand() {
            duplex_proto::contract::DeliveryMode::OnDemand
        } else {
            duplex_proto::contract::DeliveryMode::Wake
        };
        let mut body = json!({
            "provider": self.identity.provider(),
            "native_id": self.identity.native_id(),
            "title": title,
            "workspace": self.identity.workspace(&self.home),
            "endpoint_ref": self.identity.endpoint_ref(),
            "capabilities": duplex_proto::contract::capabilities(self.identity.send_modes(), delivery),
            "current_token": "",
        });
        if let Some(adapter) = adapter {
            body["adapter"] = adapter;
        }
        // The broker resets its reading count when it registers; under the reading lock no
        // reading is numbered between its reset and this one.
        let mut seq = self.reading();
        let register = |body: &Value| {
            self.client.call(
                Method::Post,
                "/api/adapter/register",
                Some(body),
                &self.config.enrollment_token,
            )
        };
        let fallback = self.identity.fallback_title(&self.home);
        let titled = |body: &mut Value| match register(body) {
            // A runtime name the broker refuses (another session's id, say) leaves the session
            // registered by its fallback title; the refused name counts as sent, so the next
            // rename is followed and this one is not sent again.
            Err(err) if err.status() == Some(422) && title != fallback => {
                body["title"] = json!(fallback);
                let answer = register(body)?;
                log::warn(format!(
                    "the session's name {title:?} was refused ({}); registered as {fallback:?}, renames still followed",
                    err.detail()
                ));
                Ok(answer)
            }
            answer => answer,
        };
        // Each token this session may hold, newest first; with none, or none the broker takes (409),
        // the session cannot prove it holds the binding, and the owner is asked to release it.
        let mut tokens = self.held_tokens();
        if tokens.is_empty() {
            tokens.push(String::new());
        }
        let mut answer = None;
        for token in tokens {
            body["current_token"] = json!(token);
            match titled(&mut body) {
                Err(err) if err.status() == Some(409) => answer = Some(Err(err)),
                other => {
                    answer = Some(other);
                    break;
                }
            }
        }
        let answer = match answer.expect("one registration was sent") {
            Err(err) if err.status() == Some(409) => {
                drop(seq);
                self.ask_recovery();
                return Err(err.into());
            }
            other => other?,
        };
        let registered: Registered = serde_json::from_value(answer.clone())
            .map_err(|e| AdapterError::Invalid(format!("registration answer: {e}")))?;
        self.keep_token(&registered.token);
        let mut st = self.st();
        st.token = registered.token;
        st.binding = Some(registered.binding);
        st.title_sent = Some(title);
        st.recovery = None;
        if let Some(name) = answer
            .get("owner_name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
        {
            st.owner_name = name.to_owned();
        }
        st.pending.clear();
        st.listen_until = None;
        st.read_by = None;
        st.consumed.clear();
        st.reported.clear();
        // A notice a turn took is gone from the thread's queue; one still queued is not.
        if st.notice.is_some_and(|n| n.taken_at.is_some()) {
            st.notice = None;
        }
        st.turn_retry_at = None;
        *seq = 0; // from 1 again, as the broker counts
        Ok(())
    }

    /// A turn just read, as the broker takes it, with the next number. Called under the
    /// reading lock, so the numbers run in the order the readings were taken.
    pub(crate) fn numbered(&self, seq: &mut u64, turn: Turn) -> TurnBody {
        *seq += 1;
        {
            let mut st = self.st();
            st.turn_read = Some(turn);
            if turn.state != crate::watch::TurnState::Busy {
                st.listen_until = None;
            }
        }
        TurnBody::new(turn.state.as_str(), turn.waiting_for, *seq)
    }

    /// What the broker has for this session: the next delivery, a re-wake, or nothing. A Codex
    /// adapter says in the claim whether its notice is outstanding, which the wake ladder reads.
    pub(crate) fn claim(&self) -> Result<Claim, AdapterError> {
        let reading = {
            let mut seq = self.reading();
            let turn = self.peek_turn();
            self.numbered(&mut seq, turn)
        };
        let mut body = json!({"turn": reading});
        if self.identity.on_demand() {
            body["pull"] = json!(true);
        }
        if self.identity.one_notice() {
            body["notice"] = json!({"pending": self.st().notice.is_some()});
        }
        let claimed = self.post("/api/adapter/claim", Some(&body))?;
        Claim::parse(&claimed).map_err(AdapterError::Invalid)
    }

    /// Claims at most one delivery and wakes the session for it; true if one came. A session that
    /// reads on demand is never claimed for here: its own read claims (`receive_on_demand`), and
    /// it has no wake to hand a claim to.
    pub fn poll_once(&self) -> Result<bool, AdapterError> {
        if self.identity.on_demand() {
            return Ok(false);
        }
        let claimed = match self.claim()? {
            Claim::Nothing => return Ok(false),
            Claim::Rewake(due) => {
                self.rewake(&due)?;
                return Ok(true);
            }
            Claim::Delivery(claimed) => *claimed,
        };
        if self.refused(&claimed)? {
            return Ok(true);
        }
        // Held until the handover is recorded.
        let _hand = self
            .handover
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let delivery_id = claimed.delivery_id.clone();
        let text = wake_line(
            self.identity.native_id(),
            claimed.message["id"].as_str().unwrap_or(""),
            claimed.conversation["kind"].as_str().unwrap_or("direct"),
        );
        {
            let mut st = self.st();
            st.pending.push(Pending {
                delivery_id: delivery_id.clone(),
                message: claimed.message,
                conversation: claimed.conversation,
                accepted: false,
            });
            if self.signal_listener(&mut st) {
                // Still dispatching. Only a read or a successful fallback can accept it.
                return Ok(true);
            }
        }
        self.deliver_wake(&text, &delivery_id)
    }

    /// The caller holds the handover lock. Report acceptance only after the
    /// runtime takes the wake, whether immediate or a live reader's fallback.
    fn deliver_wake(&self, text: &str, delivery_id: &str) -> Result<bool, AdapterError> {
        if let Err(failure) = self.wake_session(text, delivery_id) {
            self.st().pending.retain(|p| p.delivery_id != delivery_id);
            let reason = format!("wake failed: {}", failure.reason);
            self.st().last_error = reason.clone();
            if failure.requeued {
                // The broker holds the breached runtime's bindings: claiming again at once
                // would wake into the same breach.
                log::info(format!("{delivery_id} went back to the queue: {reason}"));
                return Ok(false);
            }
            self.state(
                delivery_id,
                DeliveryState::Failed,
                Some(&reason.chars().take(300).collect::<String>()),
            )?;
            return Ok(true);
        }
        if let Some(reason) = self.identity.wake_confirms() {
            self.state(delivery_id, DeliveryState::Accepted, Some(reason))?;
            if let Some(p) = self
                .st()
                .pending
                .iter_mut()
                .find(|p| p.delivery_id == delivery_id)
            {
                p.accepted = true;
            }
        }
        Ok(true)
    }

    /// Fails a claimed delivery whose send mode cannot be done now; true if it did.
    pub(crate) fn refused(&self, claimed: &Claimed) -> Result<bool, AdapterError> {
        let mode = claimed
            .message
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .to_owned();
        let Some(refusal) = self.mode_refusal(&mode) else {
            return Ok(false);
        };
        self.state(
            &claimed.delivery_id,
            DeliveryState::Failed,
            Some(&refusal.chars().take(300).collect::<String>()),
        )?;
        Ok(true)
    }

    /// Wakes the session for a claimed delivery. A Codex session has one line in its queue at
    /// most: while there is one, the delivery waits behind it.
    fn wake_session(&self, text: &str, delivery_id: &str) -> Result<(), WakeFailure> {
        if !self.identity.one_notice() {
            return self.hand_over(text, Some(delivery_id));
        }
        self.ensure_line(Some(delivery_id), true)
    }

    /// Puts a line in the Codex thread's queue unless one is there or its turn is running: the
    /// session wakes for every unread delivery, and one line covers any number. The line counts
    /// as sent from before the wake call (a turn can take it before the call returns) and a
    /// failed send leaves none. Without `force`, a session sent `LINES_PER_READ` lines since it
    /// last read gets no more from a sample; a delivery just claimed and a ladder re-wake force
    /// one. The caller holds the hand-over lock.
    pub(crate) fn ensure_line(
        &self,
        delivery_id: Option<&str>,
        force: bool,
    ) -> Result<(), WakeFailure> {
        let at = self.at();
        {
            let mut st = self.st();
            if st.notice.is_some() || !(force || st.lines_sent < LINES_PER_READ) {
                return Ok(());
            }
            st.notice = Some(Notice::new(at));
        }
        let sent = self.hand_over(NOTICE_LINE, delivery_id);
        let mut st = self.st();
        if sent.is_ok() {
            st.lines_sent += 1;
            st.line_retry_at = None;
        } else {
            st.notice = None;
            st.line_retry_at = Some(at + LINE_RETRY);
        }
        sent
    }

    /// Why this delivery's send mode cannot be done now. Steer is checked against the
    /// session's turn as it is now, not as last read.
    fn mode_refusal(&self, mode: &str) -> Option<String> {
        let turn = if mode == "steer" {
            self.peek_turn()
        } else {
            Turn::UNKNOWN
        };
        mode_refusal(self.identity.send_modes(), &self.title(), mode, turn.state)
    }

    /// Sends the fixed wake line again for an unread delivery and reports the outcome. The
    /// check and the wake run under the hand-over lock: a read cannot slip between them.
    fn rewake(&self, due: &Rewake) -> Result<(), AdapterError> {
        let (mut ok, mut error) = (true, None);
        {
            let _hand = self
                .handover
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let message = self
                .st()
                .pending
                .iter()
                .find(|p| p.delivery_id == due.delivery_id)
                .map(|p| p.message["id"].as_str().unwrap_or("").to_owned());
            match message {
                None => {
                    (ok, error) = (false, Some("the adapter holds no such delivery".to_owned()))
                }
                Some(_) if self.identity.one_notice() => {
                    // A line in the queue, or in the turn that took it, is the wake; with none,
                    // this sends one, however many the session has been sent.
                    if self.st().notice.is_some() {
                        error = Some("a notice is already outstanding".to_owned());
                        ok = false;
                    } else if let Err(failure) = self.ensure_line(None, true) {
                        let reason = format!("wake failed: {}", failure.reason);
                        self.st().last_error = reason.clone();
                        (ok, error) = (false, Some(reason));
                    }
                }
                Some(message) => {
                    let text =
                        wake_line(self.identity.native_id(), &message, &due.conversation_kind);
                    if let Err(failure) = self.hand_over(&text, None) {
                        let reason = format!("wake failed: {}", failure.reason);
                        self.st().last_error = reason.clone();
                        (ok, error) = (false, Some(reason));
                    }
                }
            }
        }
        let mut body = json!({"attempt": due.attempt, "ok": ok});
        if let Some(error) = error {
            body["error"] = json!(error.chars().take(300).collect::<String>());
        }
        match self.post(
            &format!("/api/adapter/deliveries/{}/wake", due.delivery_id),
            Some(&body),
        ) {
            Err(e) if matches!(e.status(), Some(409 | 422)) => {
                // The delivery left flight while the line was sent: nothing to count.
                log::info(format!(
                    "re-wake report for {} refused: {}",
                    due.delivery_id,
                    e.detail()
                ));
                Ok(())
            }
            Err(e) => Err(e.into()),
            Ok(_) => Ok(()),
        }
    }

    /// Sends the wake line and reports the contract's verdict on it; a failure is tried once
    /// more after `wake_retry`, unless it is a breach, which the same binary repeats. A
    /// breach of `delivery_id`'s wake asks the broker to take the delivery back.
    fn hand_over(&self, text: &str, delivery_id: Option<&str>) -> Result<(), WakeFailure> {
        let mut retried = false;
        loop {
            let outcome = (self.wake)(text);
            let verdicts = judge_wake(self.identity.provider(), &outcome);
            let woke = outcome.as_ref().is_ok_and(Exit::succeeded);
            if let Ok(exit) = &outcome
                && woke
                && !exit.stderr.trim().is_empty()
            {
                log::info(Evidence::new("the wake printed", exit.code, &exit.stderr));
            }
            let breach = verdicts
                .iter()
                .any(|(_, verdict)| matches!(verdict, Verdict::Breach(_)));
            let reason = verdicts
                .iter()
                .find_map(|(_, verdict)| verdict.evidence())
                .map_or_else(|| "the wake failed".to_owned(), ToString::to_string);
            let back = delivery_id.filter(|_| breach && !woke);
            let requeued = self.report_runtime(verdicts, back);
            if woke {
                return Ok(());
            }
            if breach || retried {
                return Err(WakeFailure { reason, requeued });
            }
            log::info(format!(
                "wake failed ({reason}); trying once more in {:.0} s",
                self.wake_retry.as_secs_f64()
            ));
            std::thread::sleep(self.wake_retry);
            retried = true;
        }
    }

    /// Reports a delivery state.
    pub(crate) fn state(
        &self,
        delivery_id: &str,
        state: DeliveryState,
        reason: Option<&str>,
    ) -> Result<(), BrokerError> {
        let mut body = json!({"state": state.as_str()});
        if let Some(reason) = reason.filter(|r| !r.is_empty()) {
            body["reason"] = json!(reason);
        }
        self.post(
            &format!("/api/adapter/deliveries/{delivery_id}/state"),
            Some(&body),
        )
        .map(|_| ())
    }

    /// Reports the delivery consumed, after reporting it accepted when the broker does not
    /// have that yet: a Claude wake is unconfirmed until this read. `Ok(None)`: the broker has
    /// it as read. `Ok(Some(err))`: the broker confirms the delivery ended unread. Any other
    /// failure leaves the read unconfirmed and the delivery open.
    pub(crate) fn report_read(
        &self,
        delivery_id: &str,
        accepted: &mut bool,
    ) -> Result<Option<BrokerError>, BrokerError> {
        let mut resent = false;
        loop {
            let step = if *accepted {
                DeliveryState::Consumed
            } else {
                DeliveryState::Accepted
            };
            match self.state(delivery_id, step, None) {
                Ok(()) => {
                    if step == DeliveryState::Consumed {
                        return Ok(None);
                    }
                    *accepted = true;
                }
                Err(err) if err.status() == Some(422) => match Refusal::of(err.detail()) {
                    // An earlier report landed and its answer was lost.
                    Some(Refusal::AlreadyRead) => return Ok(None),
                    Some(Refusal::ClosedUnread) => return Ok(Some(err)),
                    Some(Refusal::AlreadyAccepted) => *accepted = true,
                    // The hand-over report was lost: send it again, then the read.
                    Some(Refusal::NotAccepted) if !resent => {
                        *accepted = false;
                        resent = true;
                    }
                    _ => return Err(err),
                },
                Err(err) => return Err(err),
            }
        }
    }

    pub fn waiting(&self) -> usize {
        let st = self.st();
        st.pending.len() + st.entries_held.len()
    }

    pub fn conversation(&self, conversation_id: &str) -> Result<Value, BrokerError> {
        self.get(&format!("/api/adapter/conversations/{conversation_id}"))
    }
}
