//! The broker's spawn routes for a waker: poll for its host's requests, claim or fail one,
//! report a worker's start and its end (contract: Spawned workers).

use crate::client::{BrokerClient, BrokerError, Method};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt;

/// One spawn as the waker sees it.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Spawn {
    pub id: String,
    pub runtime: String,
    pub workspace: String,
    #[serde(default)]
    pub model: Option<String>,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub binding_id: Option<String>,
}

/// A spawn that may have a worker on this host, and whether its release was asked for.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Running {
    #[serde(flatten)]
    pub spawn: Spawn,
    pub release: bool,
}

/// `POST /api/waker/spawns/poll`: the requests to judge, oldest first, and the spawns that
/// may have a worker here.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Poll {
    pub requests: Vec<Spawn>,
    pub running: Vec<Running>,
}

/// A claimed spawn with its worker's one-time registration token.
#[derive(Clone, Deserialize, PartialEq)]
pub struct Claimed {
    #[serde(flatten)]
    pub spawn: Spawn,
    pub token: String,
}

// The token never reaches a log line, even through a debug print.
impl fmt::Debug for Claimed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Claimed")
            .field("spawn", &self.spawn)
            .field("token", &format_args!("<{} characters>", self.token.len()))
            .finish()
    }
}

/// How a worker ended, as the waker reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Stopped because its release was asked for.
    Released,
    /// Stopped at the policy's idle limit.
    Idle,
    /// Stopped at the policy's lifetime limit.
    Lifetime,
    /// Exited by itself.
    Exited,
    /// The broker lists it running here and this waker holds no such process.
    Lost,
}

impl End {
    pub fn name(self) -> &'static str {
        match self {
            Self::Released => "released",
            Self::Idle => "idle",
            Self::Lifetime => "lifetime",
            Self::Exited => "exited",
            Self::Lost => "lost",
        }
    }
}

fn path(id: &str, action: &str) -> String {
    format!("/api/waker/spawns/{id}/{action}")
}

/// `POST /api/waker/spawns/poll` for `host`, with what its policy allows (shown to the owner).
pub fn poll(
    client: &BrokerClient,
    token: &str,
    host: &str,
    policy: &Value,
) -> Result<Poll, BrokerError> {
    let body = json!({"host": host, "policy": policy});
    client.call_as(Method::Post, "/api/waker/spawns/poll", Some(&body), token)
}

pub fn claim(
    client: &BrokerClient,
    token: &str,
    host: &str,
    id: &str,
) -> Result<Claimed, BrokerError> {
    let body = json!({"host": host});
    client.call_as(Method::Post, &path(id, "claim"), Some(&body), token)
}

pub fn failed(
    client: &BrokerClient,
    token: &str,
    host: &str,
    id: &str,
    reason: &str,
) -> Result<(), BrokerError> {
    let reason: String = reason.chars().take(500).collect();
    let body = json!({"host": host, "reason": reason});
    client.post(&path(id, "failed"), Some(&body), token)?;
    Ok(())
}

pub fn started(
    client: &BrokerClient,
    token: &str,
    host: &str,
    id: &str,
    pid: u32,
) -> Result<(), BrokerError> {
    let body = json!({"host": host, "pid": pid});
    client.post(&path(id, "started"), Some(&body), token)?;
    Ok(())
}

pub fn ended(
    client: &BrokerClient,
    token: &str,
    host: &str,
    id: &str,
    how: End,
    detail: &str,
) -> Result<(), BrokerError> {
    let detail: String = detail.chars().take(300).collect();
    let body = json!({"host": host, "how": how.name(), "detail": detail});
    client.post(&path(id, "ended"), Some(&body), token)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_reads_its_spawn_and_hides_its_token() {
        let claimed: Claimed = serde_json::from_value(json!({
            "id": "s1", "runtime": "claude", "workspace": "/w", "model": null, "title": "t",
            "state": "claimed", "binding_id": null, "token": "dsp_secret"
        }))
        .unwrap();
        assert_eq!(claimed.spawn.runtime, "claude");
        let shown = format!("{claimed:?}");
        assert!(!shown.contains("dsp_secret") && shown.contains("<10 characters>"));
        let poll: Poll = serde_json::from_value(json!({"requests": [], "running": [{
            "id": "s1", "runtime": "codex", "workspace": "/w", "title": "t", "state": "registered",
            "binding_id": "b", "release": true
        }]}))
        .unwrap();
        assert!(
            poll.running[0].release && poll.running[0].spawn.binding_id.as_deref() == Some("b")
        );
        assert_eq!(End::Lifetime.name(), "lifetime");
    }
}
