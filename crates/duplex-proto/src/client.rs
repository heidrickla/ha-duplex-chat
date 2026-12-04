//! A blocking HTTP client for the broker. It holds no token: each call names its bearer,
//! so one client serves a session adapter, the waker and the owner tool alike. A client may
//! declare who it serves (`declaring`), which every call then sends.

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fmt;
use std::time::Duration;

/// The most of a broker's error body a `detail` keeps.
const DETAIL_CHARS: usize = 300;

/// Why a broker call failed. No variant carries a header, so none carries a token.
#[derive(Debug, PartialEq)]
pub enum BrokerError {
    /// No answer: refused, timed out, DNS.
    Unreachable(String),
    /// An answer other than 2xx; `detail` is the broker's `detail` text.
    Status { code: u16, detail: String },
    /// An answer that is not the JSON the route promises.
    Invalid(String),
}

impl BrokerError {
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// The broker's reason for a refusal, empty for the other kinds.
    pub fn detail(&self) -> &str {
        match self {
            Self::Status { detail, .. } => detail,
            _ => "",
        }
    }
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable(why) => write!(f, "broker unreachable: {why}"),
            Self::Status { code, detail } if detail.is_empty() => {
                write!(f, "broker answered HTTP {code}")
            }
            Self::Status { code, detail } => write!(f, "broker answered HTTP {code}: {detail}"),
            Self::Invalid(why) => write!(f, "broker answer not understood: {why}"),
        }
    }
}

impl std::error::Error for BrokerError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// The most a declared value keeps, as the estate-id crate cuts it.
const DECLARED_CHARS: usize = 128;

#[derive(Clone)]
pub struct BrokerClient {
    base: String,
    agent: ureq::Agent,
    timeout: Duration,
    declared: Vec<(&'static str, String)>,
}

impl BrokerClient {
    pub fn new(broker_url: &str, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            base: broker_url.trim_end_matches('/').to_owned(),
            agent,
            timeout,
            declared: Vec::new(),
        }
    }

    /// This client with the declared identity every call sends as `Estate-Client` and
    /// `Estate-Orch` (ha-management docs/identity-checkout.md): the client (claude, codex,
    /// opencode, antigravity, host:<unit>) and the session it serves. The broker records it and
    /// checks nothing, so a value is only made header-safe, never refused.
    #[must_use]
    pub fn declaring(mut self, client: &str, orch: Option<&str>) -> Self {
        self.declared = [("Estate-Client", Some(client)), ("Estate-Orch", orch)]
            .into_iter()
            .filter_map(|(name, value)| Some((name, header_safe(value?)?)))
            .collect();
        self
    }

    /// The identity headers each call sends.
    pub fn declared(&self) -> &[(&'static str, String)] {
        &self.declared
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// The `ws://` address of a broker route, for the adapter stream.
    pub fn ws_url(&self, path: &str) -> String {
        format!(
            "ws{}{path}",
            self.base.strip_prefix("http").unwrap_or(&self.base)
        )
    }

    /// One call. The answer's JSON, or `Null` for an empty body (a 204).
    pub fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        bearer: &str,
    ) -> Result<Value, BrokerError> {
        let url = format!("{}{path}", self.base);
        let answered = match method {
            Method::Get => self.headed(self.agent.get(&url), bearer).call(),
            Method::Delete => self.headed(self.agent.delete(&url), bearer).call(),
            Method::Post => {
                let request = self.headed(self.agent.post(&url), bearer);
                match body {
                    Some(body) => request.send_json(body),
                    None => request.send_empty(),
                }
            }
        };
        let mut response = answered.map_err(unreachable)?;
        let code = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| BrokerError::Invalid(short(&e.to_string())))?;
        if !(200..300).contains(&code) {
            return Err(BrokerError::Status {
                code,
                detail: detail_of(&text),
            });
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| BrokerError::Invalid(short(&e.to_string())))
    }

    /// A request with the bearer, when there is one, and the declared identity.
    fn headed<B>(
        &self,
        mut request: ureq::RequestBuilder<B>,
        bearer: &str,
    ) -> ureq::RequestBuilder<B> {
        if !bearer.is_empty() {
            request = request.header("Authorization", format!("Bearer {bearer}"));
        }
        for (name, value) in &self.declared {
            request = request.header(*name, value);
        }
        request
    }

    pub fn get(&self, path: &str, bearer: &str) -> Result<Value, BrokerError> {
        self.call(Method::Get, path, None, bearer)
    }

    pub fn post(
        &self,
        path: &str,
        body: Option<&Value>,
        bearer: &str,
    ) -> Result<Value, BrokerError> {
        self.call(Method::Post, path, body, bearer)
    }

    /// `call`, with the answer read as a `T`.
    pub fn call_as<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        bearer: &str,
    ) -> Result<T, BrokerError> {
        let value = self.call(method, path, body, bearer)?;
        serde_json::from_value(value).map_err(|e| BrokerError::Invalid(short(&e.to_string())))
    }
}

/// A declared value as a header carries it: trimmed, at most 128 characters, anything outside
/// `[A-Za-z0-9:._-]` replaced; None when nothing is left. The estate-id crate's rule.
fn header_safe(value: &str) -> Option<String> {
    let safe: String = value
        .trim()
        .chars()
        .take(DECLARED_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || ":._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    (!safe.is_empty()).then_some(safe)
}

fn short(text: &str) -> String {
    text.chars().take(200).collect()
}

// The transport error's text names the cause (refused, timed out, DNS), never a header.
fn unreachable(err: ureq::Error) -> BrokerError {
    BrokerError::Unreachable(short(&err.to_string()))
}

/// The `detail` of a FastAPI error body, else the start of the body.
fn detail_of(body: &str) -> String {
    let text = match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(map)) => match map.get("detail") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Null) | None => body.to_owned(),
            Some(Value::String(_)) => body.to_owned(),
            Some(other) => other.to_string(),
        },
        _ => body.to_owned(),
    };
    text.chars().take(DETAIL_CHARS).collect()
}

/// Percent-encodes `text` for a URL path or query, leaving letters, digits, `_.-~` and
/// the characters in `safe` as they are.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'.' | b'-' | b'~')
            || safe.as_bytes().contains(&byte)
        {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_detail_is_the_brokers_reason() {
        assert_eq!(
            detail_of(r#"{"detail": "cannot go from failed to consumed"}"#),
            "cannot go from failed to consumed"
        );
        assert_eq!(detail_of("plain text"), "plain text");
        assert_eq!(detail_of(r#"{"detail": [1]}"#), "[1]");
        assert_eq!(detail_of(r#"{"other": 1}"#), r#"{"other": 1}"#);
        assert_eq!(detail_of(&"x".repeat(900)).len(), DETAIL_CHARS);
    }

    #[test]
    fn quoting_keeps_the_safe_set() {
        assert_eq!(quote("a b/c:d", ""), "a%20b%2Fc%3Ad");
        assert_eq!(quote("a:b", ":"), "a:b");
        assert_eq!(quote("é", ""), "%C3%A9");
    }

    /// The `estate-*` header lines of one request `call` makes, read by a one-shot listener.
    fn estate_headers_sent(client_of: impl FnOnce(&str) -> BrokerClient) -> Vec<String> {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let reader = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap());
            let mut seen = Vec::new();
            loop {
                let mut line = String::new();
                if lines.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let line = line.trim_end().to_ascii_lowercase();
                if line.starts_with("estate-") {
                    seen.push(line);
                }
            }
            let _ = (&stream).write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n");
            seen
        });
        client_of(&url).get("/x", "").unwrap();
        reader.join().unwrap()
    }

    #[test]
    fn a_declaring_client_sends_its_identity_header_safe_on_every_call() {
        let declared = estate_headers_sent(|url| {
            BrokerClient::new(url, Duration::from_secs(5)).declaring("claude", Some(" s 1;\n"))
        });
        assert_eq!(declared, ["estate-client: claude", "estate-orch: s_1_"]);
        let client_only = estate_headers_sent(|url| {
            BrokerClient::new(url, Duration::from_secs(5)).declaring("host:waker", None)
        });
        assert_eq!(client_only, ["estate-client: host:waker"]);
        let plain = estate_headers_sent(|url| BrokerClient::new(url, Duration::from_secs(5)));
        assert!(plain.is_empty());
    }

    #[test]
    fn the_stream_address_follows_the_scheme() {
        let plain = BrokerClient::new("http://broker.test:8790/", Duration::from_secs(1));
        assert_eq!(
            plain.ws_url("/api/adapter/stream"),
            "ws://broker.test:8790/api/adapter/stream"
        );
        let secure = BrokerClient::new("https://broker.test", Duration::from_secs(1));
        assert_eq!(secure.ws_url("/x"), "wss://broker.test/x");
    }
}
