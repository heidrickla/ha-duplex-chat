//! Notices to sessions through the broker's named-service API (`duplex_broker/DOCS.md`, Services):
//! `POST /api/service/<name>/notices` to each subscribed session. A notice wakes nobody; the session
//! reads it with `bridge_notices`. Each has a `client_message_id` made from the change itself, so a
//! notice posted again after a lost answer is recorded once by the broker. A notice the broker has not
//! accepted stays in the outbox (`state.json`) and goes again on the next pass.

use crate::config::Secret;
use crate::store::{PendingNotice, sha256_hex};
use duplex_proto::{BrokerClient, BrokerError};
use serde_json::json;
use std::time::Duration;

/// The broker's limit on a notice's text.
pub const TEXT_CHARS: usize = 500;
/// The most notices kept waiting; past it the oldest are dropped.
pub const OUTBOX_LIMIT: usize = 500;

pub struct Notifier {
    client: BrokerClient,
    service: String,
    token: Secret,
}

/// A broker binding id: 32 hex digits, hyphenated or not.
fn is_binding_id(text: &str) -> bool {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit())
}

/// The key a notice is posted under: the change and the session, hashed to fit the broker's 200.
pub fn notice_key(change: &str, to: &str) -> String {
    format!(
        "files-{}",
        &sha256_hex(format!("{change}\n{to}").as_bytes())[..40]
    )
}

/// `text` cut to the broker's limit on a character boundary.
pub fn fit(text: &str) -> String {
    if text.chars().count() <= TEXT_CHARS {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(TEXT_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// What came of one pass over the outbox.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Flushed {
    pub posted: usize,
    pub dropped: Vec<String>,
    pub kept: usize,
}

impl Notifier {
    pub fn new(broker_url: &str, service: &str, token: Secret) -> Self {
        Self {
            client: BrokerClient::new(broker_url, Duration::from_secs(15))
                .declaring("host:duplex-files", None),
            service: service.to_owned(),
            token,
        }
    }

    /// Each live session's id by its title, from `GET /api/service/<name>/sessions`.
    fn sessions(&self) -> Result<Vec<(String, String)>, BrokerError> {
        let listed = self.client.get(
            &format!("/api/service/{}/sessions", self.service),
            self.token.expose(),
        )?;
        Ok(listed
            .as_array()
            .map(|all| {
                all.iter()
                    .filter(|s| s["active"].as_bool().unwrap_or(true))
                    .filter_map(|s| {
                        Some((
                            s["title"].as_str()?.to_owned(),
                            s["id"].as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Posts what the outbox holds. Accepted notices leave it; a notice the broker refuses for its
    /// recipient (a 4xx other than 401 and 429) is dropped and named; the rest stay for the next pass.
    pub fn flush(&self, outbox: &mut Vec<PendingNotice>) -> Flushed {
        let mut flushed = Flushed::default();
        if outbox.is_empty() {
            return flushed;
        }
        let needs_titles = outbox.iter().any(|n| !is_binding_id(&n.to));
        let sessions = if needs_titles {
            self.sessions().ok()
        } else {
            Some(Vec::new())
        };
        let mut kept = Vec::new();
        for notice in outbox.drain(..) {
            let binding = if is_binding_id(&notice.to) {
                Some(notice.to.clone())
            } else {
                sessions.as_ref().and_then(|all| {
                    let matching: Vec<&String> = all
                        .iter()
                        .filter(|(title, _)| *title == notice.to)
                        .map(|(_, id)| id)
                        .collect();
                    (matching.len() == 1).then(|| matching[0].clone())
                })
            };
            let Some(binding) = binding else {
                // No one live has the title now (or two have it): kept until one does.
                kept.push(notice);
                continue;
            };
            let posted = self.client.post(
                &format!("/api/service/{}/notices", self.service),
                Some(&json!({
                    "binding_id": binding,
                    "client_message_id": notice.client_message_id,
                    "text": fit(&notice.text),
                })),
                self.token.expose(),
            );
            match posted {
                Ok(_) => flushed.posted += 1,
                Err(BrokerError::Status { code, detail })
                    if (400..500).contains(&code) && code != 401 && code != 429 =>
                {
                    flushed.dropped.push(format!(
                        "a notice to {:?}: HTTP {code}: {detail}",
                        notice.to
                    ));
                }
                Err(_) => kept.push(notice),
            }
        }
        flushed.kept = kept.len();
        *outbox = kept;
        flushed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_key_is_stable_and_fits_the_broker() {
        let a = notice_key("github/a/b/issues/1@2026-12-01T00:00:00Z", "builder");
        assert_eq!(
            a,
            notice_key("github/a/b/issues/1@2026-12-01T00:00:00Z", "builder")
        );
        assert_ne!(
            a,
            notice_key("github/a/b/issues/1@2026-12-01T00:00:01Z", "builder")
        );
        assert!(a.len() <= 200);
        assert!(is_binding_id("0123456789abcdef0123456789ABCDEF"));
        assert!(is_binding_id("01234567-89ab-cdef-0123-456789abcdef"));
        assert!(!is_binding_id("builder"));
        let long = "é".repeat(600);
        assert_eq!(fit(&long).chars().count(), TEXT_CHARS);
    }
}
