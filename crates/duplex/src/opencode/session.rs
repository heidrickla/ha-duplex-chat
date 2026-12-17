//! A proxy worker owns at most one accepted delivery. It retains the outcome while a broker
//! acknowledgement is missing, so a network retry never runs the backend twice.

use super::Log;
use super::config::Endpoint;
use super::server;
use crate::compat::adapter_info;
use duplex_proto::contract::{Claim, Claimed, Refusal, Registered, framed_turn};
use duplex_proto::{BrokerClient, BrokerError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const SEND_MODES: [&str; 2] = ["auto", "queue"];
pub const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const ENDPOINT_REF: &str = "opencode-proxy";

pub fn capabilities() -> Value {
    json!({
        "proxy_only": true,
        "receive_messages": "verified",
        "publish_replies": "verified",
        "send_modes": SEND_MODES,
    })
}

type Outcome = Result<String, String>;

struct Pending {
    claimed: Box<Claimed>,
    outcome: Option<Outcome>,
}

pub struct Worker {
    pub endpoint: Endpoint,
    pub native_id: String,
    pub broker: BrokerClient,
    pub enrollment_token: String,
    pub token_dir: Option<PathBuf>,
    pub timeout: Duration,
    executable: PathBuf,
    registered: Option<Registered>,
    pending: Option<Pending>,
    needs_reconcile: bool,
}

impl Worker {
    pub fn new(
        endpoint: Endpoint,
        old_native_id: Option<&str>,
        broker: BrokerClient,
        enrollment_token: String,
        token_dir: Option<PathBuf>,
        timeout: Duration,
        executable: PathBuf,
    ) -> Self {
        let native_id = old_native_id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("proxy:{}", endpoint.title));
        Self {
            endpoint,
            native_id,
            broker,
            enrollment_token,
            token_dir,
            timeout,
            executable,
            registered: None,
            pending: None,
            needs_reconcile: true,
        }
    }

    pub fn serve(mut self, poll: Duration, log: &Log) {
        const BACKOFF: [u64; 5] = [2, 5, 15, 30, 60];
        let mut attempts = 0;
        let mut last_error = String::new();
        loop {
            match self.step() {
                Ok(worked) => {
                    attempts = 0;
                    last_error.clear();
                    if !worked {
                        std::thread::sleep(poll);
                    }
                }
                Err(error) if error.status() == Some(410) => return,
                Err(error) if error.status() == Some(426) => {
                    log.warn(format!("{}: {}", self.endpoint.title, error.detail()));
                    return;
                }
                Err(error) => {
                    if error.status() == Some(401) {
                        self.registered = None;
                    }
                    let message = error.to_string();
                    if message != last_error {
                        log.warn(format!("{}: {message}", self.endpoint.title));
                        last_error = message;
                    }
                    std::thread::sleep(Duration::from_secs(BACKOFF[attempts]));
                    attempts = (attempts + 1).min(BACKOFF.len() - 1);
                }
            }
        }
    }

    pub fn step(&mut self) -> Result<bool, BrokerError> {
        if self.registered.is_none() {
            self.register()?;
        }
        if self.pending.is_some() {
            self.finish()?;
            return Ok(true);
        }
        if self.needs_reconcile {
            let token = self.registration().token.as_str();
            let open = self
                .broker
                .get("/api/adapter/deliveries?state=dispatching,accepted", token)?;
            for delivery in open.as_array().into_iter().flatten() {
                let id = field(delivery, "id").map_err(BrokerError::Invalid)?;
                self.fail(
                    id,
                    "the proxy lost the hand-over; the call was not replayed",
                )?;
            }
        }
        // A claim whose response is lost can leave a dispatching delivery with no local input.
        self.needs_reconcile = true;
        let response = self
            .broker
            .post("/api/adapter/claim", None, &self.registration().token)?;
        let claim = Claim::parse(&response).map_err(BrokerError::Invalid)?;
        self.needs_reconcile = false;
        let Claim::Delivery(claimed) = claim else {
            return Ok(false);
        };
        self.pending = Some(Pending {
            claimed,
            outcome: None,
        });
        self.finish()?;
        Ok(true)
    }

    fn registration(&self) -> &Registered {
        self.registered.as_ref().expect("registered proxy")
    }

    fn register(&mut self) -> Result<(), BrokerError> {
        let path = self.token_dir.as_ref().map(|dir| {
            let digest = Sha256::digest(self.native_id.as_bytes());
            let key: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
            dir.join(format!("opencode-{key}.token"))
        });
        let current_token = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        let body = json!({
            "provider": self.endpoint.backend.provider(),
            "native_id": self.native_id,
            "title": self.endpoint.title,
            "workspace": self.endpoint.cwd,
            "endpoint_ref": ENDPOINT_REF,
            "capabilities": capabilities(),
            "current_token": current_token.trim(),
            "adapter": adapter_info(&HashMap::new()),
        });
        let response =
            self.broker
                .post("/api/adapter/register", Some(&body), &self.enrollment_token)?;
        let supports_proxy = response["proxy_only_supported"] == true;
        let registered: Registered = serde_json::from_value(response)
            .map_err(|_| BrokerError::Invalid("invalid proxy registration answer".into()))?;
        let saved = path
            .map(|path| save_token(&path, &registered.token))
            .transpose();
        if !supports_proxy || !registered.takes_requests() {
            return Err(BrokerError::Status {
                code: 426,
                detail: "upgrade the broker for proxy-only admission before using this adapter"
                    .into(),
            });
        }
        // Registration closes the old lease's in-flight delivery. Its call cannot be replayed.
        self.pending = None;
        self.needs_reconcile = true;
        self.registered = Some(registered);
        saved.map(|_| ()).map_err(|e| {
            BrokerError::Invalid(format!("could not keep the binding token: {}", e.kind()))
        })
    }

    fn finish(&mut self) -> Result<(), BrokerError> {
        let pending = self.pending.as_ref().expect("pending proxy delivery");
        if pending.outcome.is_none() {
            let id = &pending.claimed.delivery_id;
            let outcome = match prompt(self.registration(), &pending.claimed) {
                Ok(text) => {
                    match self.state(id, "accepted", None) {
                        Ok(_) => {}
                        Err(error)
                            if Refusal::of(error.detail()) == Some(Refusal::AlreadyAccepted) => {}
                        Err(error) if permanent(&error) => {
                            self.pending = None;
                            return Ok(());
                        }
                        Err(error) => return Err(error),
                    }
                    server::call(&self.endpoint, &text, self.timeout, &self.executable)
                }
                Err(reason) => Err(reason),
            };
            self.pending
                .as_mut()
                .expect("pending proxy delivery")
                .outcome = Some(outcome);
        }
        let pending = self.pending.as_ref().expect("pending proxy delivery");
        let claimed = &pending.claimed;
        match pending.outcome.as_ref().expect("proxy outcome") {
            Ok(text) => {
                let body = json!({
                    "conversation_id": claimed.conversation["id"],
                    "client_message_id": format!("reply-{}", claimed.delivery_id),
                    "text": text,
                    "parent_id": claimed.message["id"],
                });
                if let Err(error) = self.broker.post(
                    "/api/adapter/messages",
                    Some(&body),
                    &self.registration().token,
                ) {
                    if !permanent(&error) {
                        return Err(error);
                    }
                    self.fail(
                        &claimed.delivery_id,
                        &format!("the proxy reply was refused: {}", error.detail()),
                    )?;
                }
            }
            Err(reason) => self.fail(&claimed.delivery_id, reason)?,
        }
        self.pending = None;
        Ok(())
    }

    fn state(&self, id: &str, state: &str, reason: Option<&str>) -> Result<Value, BrokerError> {
        self.broker.post(
            &format!("/api/adapter/deliveries/{id}/state"),
            Some(&json!({"state": state, "reason": reason})),
            &self.registration().token,
        )
    }

    fn fail(&self, id: &str, reason: &str) -> Result<(), BrokerError> {
        let reason: String = crate::redact::redact(reason).chars().take(300).collect();
        match self.state(id, "failed", Some(&reason)) {
            Ok(_) => Ok(()),
            Err(error) if permanent(&error) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("the claim is missing {key}"))
}

fn prompt(registered: &Registered, claimed: &Claimed) -> Result<String, String> {
    let actor = &claimed.message["actor"];
    let sender = field(actor, "id")?;
    let text = field(&claimed.message, "text")?;
    field(&claimed.message, "id")?;
    field(&claimed.conversation, "id")?;
    let mode = field(&claimed.message, "mode")?;
    if !SEND_MODES.contains(&mode) {
        return Err(format!("this proxy supports {}", SEND_MODES.join(", ")));
    }
    let owner = registered.owner_name.as_deref().unwrap_or("the owner");
    match (field(&claimed.conversation, "kind")?, field(actor, "kind")?) {
        ("direct", "service") if claimed.conversation["service"] == sender => {
            Ok(framed_turn(sender, "service", owner, text))
        }
        ("group", "user") if registered.owner_id.as_deref() == Some(sender) => Ok(text.to_owned()),
        ("group", "binding") if sender != "broker" => {
            let title = claimed.message["from"]["title"].as_str().unwrap_or(sender);
            let provider = claimed.conversation["members"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|m| m["id"] == sender)
                .and_then(|m| m["provider"].as_str())
                .unwrap_or("session");
            Ok(framed_turn(title, provider, owner, text))
        }
        _ => Err("this proxy takes only group posts or authenticated service requests".into()),
    }
}

fn permanent(error: &BrokerError) -> bool {
    error
        .status()
        .is_some_and(|code| (400..500).contains(&code) && !matches!(code, 401 | 408 | 410 | 429))
}

fn save_token(path: &Path, token: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let staged = path.with_extension("token.next");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staged)?;
    file.write_all(token.as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(staged, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(mode: &str, kind: &str, service: Value, actor: Value) -> Claimed {
        Claimed {
            delivery_id: "delivery".into(),
            message: json!({"id": "input", "text": "question", "mode": mode, "actor": actor}),
            conversation: json!({"id": "conversation", "kind": kind, "service": service}),
        }
    }

    #[test]
    fn proxy_modes_and_sender_classes_are_checked_before_a_call() {
        let registered = serde_json::from_value(json!({
            "binding": {"id": "proxy"}, "token": "fixture", "owner_id": "owner",
            "owner_name": "Sam", "broker_version": "0.16.3",
        }))
        .unwrap();
        let owner = json!({"kind": "user", "id": "owner"});
        let stranger = json!({"kind": "user", "id": "stranger"});
        let service = json!({"kind": "service", "id": "sender"});
        assert_eq!(capabilities()["send_modes"], json!(["auto", "queue"]));
        assert_eq!(capabilities()["proxy_only"], true);
        assert!(capabilities().get("tasks").is_none());
        assert!(capabilities().get("turn_state").is_none());
        for mode in SEND_MODES {
            assert_eq!(
                prompt(
                    &registered,
                    &claim(mode, "group", Value::Null, owner.clone())
                )
                .unwrap(),
                "question"
            );
        }
        for mode in ["steer", "restart"] {
            assert!(
                prompt(
                    &registered,
                    &claim(mode, "group", Value::Null, owner.clone())
                )
                .is_err()
            );
        }
        assert!(prompt(&registered, &claim("auto", "direct", Value::Null, owner)).is_err());
        assert!(prompt(&registered, &claim("auto", "group", Value::Null, stranger)).is_err());
        assert_eq!(
            prompt(
                &registered,
                &claim("queue", "direct", json!("sender"), service.clone())
            )
            .unwrap(),
            "[from \"sender\" (service), not Sam]\nquestion"
        );
        assert!(
            prompt(
                &registered,
                &claim("auto", "direct", json!("other"), service)
            )
            .is_err()
        );
    }
}
