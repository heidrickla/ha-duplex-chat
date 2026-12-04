//! One controller for a genuine native subscription session. The existing broker owns delivery.
pub mod native;
#[cfg(test)]
mod tests;
pub mod usage;

use crate::compat::adapter_info;
use crate::config::{AdapterConfig, config_dir, default_config_path};
use duplex_proto::contract::{Claim, Claimed, Registered, TurnBody, framed_turn};
use duplex_proto::{BrokerClient, BrokerError};
use native::{Event, Native, Spec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const ENDPOINT_REF: &str = "antigravity-native-stream";
const TURN_TIMEOUT: Duration = Duration::from_secs(1800);

pub fn capabilities() -> Value {
    json!({"receive_messages":"verified","publish_replies":"verified","stream_text":"unsupported","observe_activity":"unsupported","steer":"unsupported","interrupt":"unsupported","relay_approvals":"unsupported","resume_history":"verified","attach_live":"unsupported","send_modes":["auto","queue"],"turn_state":true})
}

pub fn spec(path: &Path) -> Result<Spec, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("cannot read native adapter config: {}", e.kind()))?;
    let spec: Spec =
        serde_json::from_slice(&bytes).map_err(|_| "native adapter config has invalid fields")?;
    spec.validate()?;
    Ok(spec)
}

/// Session identity, broker credential and acknowledgement position. Never conversation history.
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    native_id: Option<String>,
    #[serde(default)]
    token: String,
    #[serde(default)]
    last_turn: u64,
    /// Written before sending: an interrupted input is never silently replayed on restart.
    #[serde(default)]
    pending: bool,
}

fn load(path: &Path) -> Result<State, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| "native session state is invalid; preserved for reconciliation".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(format!("cannot read native session state: {}", e.kind())),
    }
}

fn save(path: &Path, state: &State) -> Result<(), String> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| format!("cannot stage native session state: {}", e.kind()))?;
    let bytes = serde_json::to_vec(state).map_err(|_| "cannot encode native session state")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("cannot keep native session state: {}", e.kind()))
}

fn lock(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("cannot open native controller lock: {}", e.kind()))?;
    file.try_lock()
        .map_err(|_| "another controller owns this Antigravity session")?;
    Ok(file)
}

enum Fault {
    Broker(BrokerError),
    Local(String),
}
impl From<BrokerError> for Fault {
    fn from(value: BrokerError) -> Self {
        Self::Broker(value)
    }
}
impl From<String> for Fault {
    fn from(value: String) -> Self {
        Self::Local(value)
    }
}
impl From<&str> for Fault {
    fn from(value: &str) -> Self {
        Self::Local(value.into())
    }
}

struct Held {
    claimed: Claimed,
    phase: Phase,
    since: Instant,
    heartbeat: Instant,
    expected_turn: u64,
}
enum Phase {
    Send,
    AwaitInput,
    Accept,
    Waiting,
    Reply(String),
    Responded,
    Fail(String),
}

struct Controller {
    spec: Spec,
    native: Native,
    broker: BrokerClient,
    enrollment: String,
    state: State,
    state_path: PathBuf,
    registered: Option<Registered>,
    seq: u64,
    held: Option<Held>,
    quota_at: Instant,
}

impl Controller {
    fn token(&self) -> &str {
        &self.state.token
    }
    fn reading(&mut self, state: &str) -> TurnBody {
        self.seq += 1;
        TurnBody::new(state, None, self.seq)
    }

    fn register(&mut self) -> Result<(), Fault> {
        let version = native::version(&self.spec)?;
        let runtime = HashMap::from([("antigravity".into(), version)]);
        let body = json!({"provider":"antigravity","native_id":self.native.id,"title":self.spec.title,"workspace":self.spec.cwd,"endpoint_ref":ENDPOINT_REF,"capabilities":capabilities(),"current_token":self.state.token,"adapter":adapter_info(&runtime)});
        let answer = self
            .broker
            .post("/api/adapter/register", Some(&body), &self.enrollment)?;
        let registered: Registered =
            serde_json::from_value(answer).map_err(|_| "invalid native registration answer")?;
        if !registered.takes_requests() {
            return Err(
                "broker must identify its owner and support scoped service requests".into(),
            );
        }
        self.state.token.clone_from(&registered.token);
        save(&self.state_path, &self.state)?;
        self.registered = Some(registered);
        self.seq = 0;
        let open = self.broker.get(
            "/api/adapter/deliveries?state=dispatching,accepted",
            self.token(),
        )?;
        for delivery in open.as_array().into_iter().flatten() {
            let id = delivery["id"]
                .as_str()
                .ok_or("delivery identity is missing")?;
            if let Some(held) = self
                .held
                .as_mut()
                .filter(|held| held.claimed.delivery_id == id)
            {
                // A new lease may put the broker acknowledgement back at dispatching. Keep the
                // same native input and reply; never resend a user event to repair a broker lease.
                if matches!(held.phase, Phase::Waiting) {
                    held.phase = Phase::Accept;
                }
            } else {
                self.status(
                    id,
                    "failed",
                    Some("native controller restarted; this turn was not replayed"),
                )?;
            }
        }
        Ok(())
    }

    fn status(&self, id: &str, state: &str, reason: Option<&str>) -> Result<(), Fault> {
        self.broker.post(
            &format!("/api/adapter/deliveries/{id}/state"),
            Some(&json!({"state":state,"native_turn_id":self.native.id,"reason":reason})),
            self.token(),
        )?;
        Ok(())
    }

    fn prompt(&self, claimed: &Claimed) -> Result<String, &'static str> {
        let registered = self
            .registered
            .as_ref()
            .ok_or("native binding is unavailable")?;
        let message = &claimed.message;
        let actor = &message["actor"];
        let id = actor["id"].as_str().ok_or("message actor is missing")?;
        let text = message["text"].as_str().ok_or("message text is missing")?;
        let owner = registered.owner_name.as_deref().unwrap_or("the owner");
        match actor["kind"].as_str() {
            Some("user") if registered.owner_id.as_deref() == Some(id) => Ok(text.to_owned()),
            Some("binding") if id == "broker" => Ok(text.to_owned()),
            Some("service") if registered.takes_requests() => {
                Ok(framed_turn(id, "service", owner, text))
            }
            Some("binding") => {
                let title = message["from"]["title"].as_str().unwrap_or(id);
                Ok(framed_turn(title, "session", owner, text))
            }
            _ => Err("this actor is not the owner or an attributed service/session"),
        }
    }

    fn consume(&mut self, held: &mut Held, accepting: bool) -> Result<(), Fault> {
        if held.since.elapsed() > TURN_TIMEOUT {
            return Err(
                "native turn timed out; interrupted work is preserved for reconciliation".into(),
            );
        }
        match self.native.next(Duration::from_millis(200))? {
            Some(Event::Input { id }) if accepting && id == self.native.id => held.phase = Phase::Accept,
            Some(Event::Result { id, status_is_success, response, response_kind, turns })
                if !accepting && id == self.native.id && turns == held.expected_turn =>
            {
                self.state.last_turn = turns;
                self.state.pending = false;
                save(&self.state_path, &self.state)?;
                let trimmed_empty = response.trim().is_empty();
                let response_bytes = response.len();
                held.phase = if status_is_success && !trimmed_empty && response_bytes <= 64 * 1024 {
                    Phase::Reply(response)
                } else {
                    let metadata = json!({
                        "delivery_id": held.claimed.delivery_id,
                        "expected_turn": held.expected_turn,
                        "observed_turn": turns,
                        "status_is_success": status_is_success,
                        "response_kind": response_kind,
                        "trimmed_empty": trimmed_empty,
                        "response_bytes": response_bytes,
                    });
                    Phase::Fail(format!(
                        "native turn did not return a successful bounded reply {metadata}"
                    ))
                };
            }
            Some(Event::Progress) | None => {},
            _ => return Err("native acknowledgement did not match this session and turn; no response was forwarded".into()),
        }
        Ok(())
    }

    fn held(&mut self, held: &mut Held) -> Result<bool, Fault> {
        if held.since.elapsed() > TURN_TIMEOUT {
            return Err("native delivery timed out; no input was replayed".into());
        }
        match &held.phase {
            Phase::Send => {
                let prompt = self.prompt(&held.claimed)?;
                self.state.pending = true;
                save(&self.state_path, &self.state)?;
                // An uncertain pipe write ends the controller instead of replaying an input.
                self.native.send(&prompt)?;
                held.phase = Phase::AwaitInput;
            }
            Phase::AwaitInput => self.consume(held, true)?,
            Phase::Accept => {
                self.status(&held.claimed.delivery_id, "accepted", None)?;
                held.phase = Phase::Waiting;
                held.heartbeat = Instant::now() - Duration::from_secs(16);
            }
            Phase::Waiting => {
                if held.heartbeat.elapsed() > Duration::from_secs(15) {
                    let body = serde_json::to_value(self.reading("busy"))
                        .map_err(|_| "cannot encode native turn")?;
                    self.broker
                        .post("/api/adapter/turn", Some(&body), self.token())?;
                    held.heartbeat = Instant::now();
                }
                self.consume(held, false)?;
            }
            Phase::Reply(text) => {
                let mut body = json!({"conversation_id":held.claimed.conversation["id"],"client_message_id":format!("reply-{}",held.claimed.delivery_id),"text":text,"parent_id":held.claimed.message["id"]});
                // A session asked in a group: the answer goes back to it. When the owner's controls refuse
                // that (a pause, a stop, the asker gone), it reaches the owner alone instead.
                let asker = &held.claimed.message["actor"];
                let addressed =
                    held.claimed.conversation["kind"] == "group" && asker["kind"] == "binding";
                if addressed {
                    body["recipients"] = json!([asker["id"]]);
                }
                match self
                    .broker
                    .post("/api/adapter/messages", Some(&body), self.token())
                {
                    Err(e) if addressed && matches!(e.status(), Some(403 | 409 | 422 | 429)) => {
                        body.as_object_mut().map(|b| b.remove("recipients"));
                        // Both posts share one key: a 409 here means an earlier pass already stored the
                        // addressed reply before the refusal, so the asker has it.
                        match self
                            .broker
                            .post("/api/adapter/messages", Some(&body), self.token())
                        {
                            Err(e) if e.status() == Some(409) => {}
                            sent => {
                                sent?;
                            }
                        }
                    }
                    sent => {
                        sent?;
                    }
                }
                held.phase = Phase::Responded;
            }
            Phase::Responded => {
                self.status(&held.claimed.delivery_id, "responded", None)?;
                return Ok(true);
            }
            Phase::Fail(reason) => {
                self.status(&held.claimed.delivery_id, "failed", Some(reason))?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn pass(&mut self) -> Result<(), Fault> {
        if self.registered.is_none() {
            self.register()?;
        }
        if let Some(mut held) = self.held.take() {
            match self.held(&mut held) {
                Ok(true) => {}
                result => {
                    self.held = Some(held);
                    result?;
                }
            }
            return Ok(());
        }
        if self.quota_at.elapsed() > Duration::from_secs(300) {
            self.quota_at = Instant::now();
            if let Some(url) = &self.spec.quota_url {
                let body = match usage::collect(&self.spec) {
                    Ok(usage) => {
                        serde_json::to_value(usage).map_err(|_| "cannot encode native usage")?
                    }
                    Err(_) => {
                        json!({"v":1,"at":jiff::Timestamp::now().to_string(),"provider":"antigravity","source":"native-cli","windows":[],"error":"Native quota is unavailable; no API fallback was attempted"})
                    }
                };
                let agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(10)))
                    .build()
                    .new_agent();
                let _ = agent.post(url).send_json(body);
            }
        }
        let body = json!({"turn":self.reading("idle")});
        let answer = self
            .broker
            .post("/api/adapter/claim", Some(&body), self.token())?;
        match Claim::parse(&answer)? {
            Claim::Nothing => {}
            Claim::Rewake(_) => return Err("native stream adapter does not declare rewake".into()),
            Claim::Delivery(claimed) => {
                if let Err(reason) = self.prompt(&claimed) {
                    self.status(&claimed.delivery_id, "failed", Some(reason))?;
                } else {
                    self.held = Some(Held {
                        claimed: *claimed,
                        phase: Phase::Send,
                        since: Instant::now(),
                        heartbeat: Instant::now(),
                        expected_turn: self
                            .state
                            .last_turn
                            .checked_add(1)
                            .ok_or("native turn counter exhausted")?,
                    });
                }
            }
        }
        Ok(())
    }
}

pub fn run() -> Result<(), String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|_| "cannot create native adapter state directory")?;
    let _lock = lock(&dir.join("antigravity.lock"))?;
    let spec = spec(&dir.join("antigravity.json"))?;
    let config = AdapterConfig::load(&default_config_path())?
        .ok_or("Duplex broker enrollment is not configured")?;
    let path = dir.join("antigravity-session.json");
    let mut state = load(&path)?;
    if state.pending {
        return Err("native session has interrupted input; no prompt was replayed or replacement session created. Reconcile the owned native turn before resuming".into());
    }
    let native = Native::start(&spec, state.native_id.as_deref())?;
    state.native_id = Some(native.id.clone());
    save(&path, &state)?;
    let broker = BrokerClient::new(&config.broker_url, Duration::from_secs(15))
        .declaring("antigravity", Some(&native.id));
    let mut controller = Controller {
        spec,
        native,
        broker,
        enrollment: config.enrollment_token,
        state,
        state_path: path,
        registered: None,
        seq: 0,
        held: None,
        quota_at: Instant::now() - Duration::from_secs(301),
    };
    loop {
        match controller.pass() {
            Ok(()) => {}
            Err(Fault::Broker(error)) if error.status() == Some(410) => return Ok(()),
            Err(Fault::Broker(error)) => {
                if matches!(error.status(), Some(401 | 403)) {
                    controller.registered = None;
                }
                eprintln!(
                    "duplex antigravity: broker unavailable ({:?}); retrying without replay",
                    error.status()
                );
                std::thread::sleep(Duration::from_secs(5));
            }
            Err(Fault::Local(why)) => return Err(why),
        }
        if controller.held.is_none() {
            std::thread::sleep(Duration::from_secs_f64(
                config.poll_seconds.clamp(0.2, 10.0),
            ));
        }
    }
}

pub fn quota() -> Result<Value, String> {
    let spec = spec(&config_dir().join("antigravity.json"))?;
    serde_json::to_value(usage::collect(&spec)?).map_err(|_| "cannot encode native usage".into())
}
