//! HTTP to the forges. A plain `http://` address (a forge on the LAN, a test server) goes through
//! ureq, as the broker does; an `https://` address (GitHub) goes through `curl`, as `duplex compat
//! check` does, so the `duplex` binary still carries no TLS stack. The token reaches curl on its
//! standard input, never its command line, and no request is ever printed with it.

use crate::config::Secret;
use std::fmt;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Patch,
    Put,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Patch => "PATCH",
            Self::Put => "PUT",
        }
    }
}

pub struct Request {
    pub method: Method,
    pub url: String,
    /// Header names in lower case. Never an `authorization` header: that is `auth`.
    pub headers: Vec<(String, String)>,
    /// The whole `Authorization` value (`token ...` or `Bearer ...`).
    pub auth: Option<Secret>,
    /// A JSON body.
    pub body: Option<String>,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.method.name(), self.url)
    }
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    /// Header names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// One request, one answer. An error is a request that got no HTTP answer; any status is an answer.
pub trait Transport {
    fn send(&self, request: &Request) -> Result<Response, String>;
}

/// The most of an answer's body that is read.
const BODY_LIMIT: u64 = 32 * 1024 * 1024;

/// ureq, for `http://` addresses.
pub struct Plain {
    agent: ureq::Agent,
}

impl Plain {
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self { agent }
    }
}

fn header_pairs(map: &ureq::http::HeaderMap) -> Vec<(String, String)> {
    map.iter()
        .filter_map(|(name, value)| {
            Some((
                name.as_str().to_ascii_lowercase(),
                value.to_str().ok()?.to_owned(),
            ))
        })
        .collect()
}

impl Transport for Plain {
    fn send(&self, request: &Request) -> Result<Response, String> {
        let url = request.url.as_str();
        let mut headers = request.headers.clone();
        if let Some(auth) = &request.auth {
            headers.push(("authorization".to_owned(), auth.expose().to_owned()));
        }
        let answer = match (request.method, &request.body) {
            (Method::Get, _) => {
                let mut call = self.agent.get(url);
                for (name, value) in &headers {
                    call = call.header(name, value);
                }
                call.call()
            }
            (method, body) => {
                let mut call = match method {
                    Method::Post => self.agent.post(url),
                    Method::Patch => self.agent.patch(url),
                    _ => self.agent.put(url),
                };
                for (name, value) in &headers {
                    call = call.header(name, value);
                }
                call.header("content-type", "application/json")
                    .send(body.as_deref().unwrap_or("{}"))
            }
        };
        // ureq's error names the address and the failure, never a header.
        let mut answer = answer.map_err(|e| e.to_string())?;
        let status = answer.status().as_u16();
        let headers = header_pairs(answer.headers());
        let body = answer
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_string()
            .map_err(|e| format!("reading the answer: {e}"))?;
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

/// `curl`, for `https://` addresses. Every option, the token's header included, goes in a config on
/// its standard input (`-K -`), so no other process sees the token on a command line; `-q` keeps a
/// `.curlrc` out.
pub struct Curl {
    program: String,
    timeout: Duration,
}

impl Curl {
    pub fn new(timeout: Duration) -> Self {
        Self {
            program: "curl".to_owned(),
            timeout,
        }
    }

    /// The config text curl reads on its standard input.
    fn config(&self, request: &Request) -> String {
        let mut lines = vec![
            format!("url = {}", quoted(&request.url)),
            format!("request = {}", quoted(request.method.name())),
        ];
        for (name, value) in &request.headers {
            lines.push(format!("header = {}", quoted(&format!("{name}: {value}"))));
        }
        if let Some(auth) = &request.auth {
            lines.push(format!(
                "header = {}",
                quoted(&format!("authorization: {}", auth.expose()))
            ));
        }
        if let Some(body) = &request.body {
            lines.push(format!(
                "header = {}",
                quoted("content-type: application/json")
            ));
            // `data-raw` takes the text as it is; `data` would read a file for a leading `@`.
            lines.push(format!("data-raw = {}", quoted(body)));
        }
        lines.join("\n") + "\n"
    }
}

/// A curl config string: double-quoted, with its backslashes, quotes and line breaks escaped.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// curl's `--include` output: one header block per answer (an interim `100 Continue` or a proxy's
/// `200 Connection established` first), then the body. The last block is the answer's.
fn parse_included(raw: &[u8]) -> Result<Response, String> {
    let mut rest = raw;
    let mut last = None;
    while rest.starts_with(b"HTTP/") {
        let end = find(rest, b"\r\n\r\n")
            .map(|at| (at, 4))
            .or_else(|| find(rest, b"\n\n").map(|at| (at, 2)))
            .ok_or("an answer whose headers never end")?;
        let block = String::from_utf8_lossy(&rest[..end.0]).into_owned();
        rest = &rest[end.0 + end.1..];
        last = Some(block);
    }
    let block = last.ok_or("no HTTP answer")?;
    let mut lines = block.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("an answer without a status")?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    Ok(Response {
        status,
        headers,
        body: String::from_utf8_lossy(rest).into_owned(),
    })
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

impl Transport for Curl {
    fn send(&self, request: &Request) -> Result<Response, String> {
        let mut child = Command::new(&self.program)
            .args(["-q", "--silent", "--show-error", "--include", "--max-time"])
            .arg(self.timeout.as_secs().max(1).to_string())
            .args(["-K", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run curl: {}", e.kind()))?;
        let config = self.config(request);
        let mut stdin = child.stdin.take().ok_or("curl has no standard input")?;
        let wrote = stdin.write_all(config.as_bytes());
        drop(stdin);
        let mut raw = Vec::new();
        if let Some(stdout) = child.stdout.as_mut() {
            stdout
                .take(BODY_LIMIT)
                .read_to_end(&mut raw)
                .map_err(|e| format!("reading curl: {}", e.kind()))?;
        }
        let done = child
            .wait_with_output()
            .map_err(|e| format!("waiting for curl: {}", e.kind()))?;
        wrote.map_err(|e| format!("writing to curl: {}", e.kind()))?;
        if !done.status.success() {
            let why = String::from_utf8_lossy(&done.stderr);
            return Err(format!(
                "curl {}: {}",
                done.status.code().unwrap_or(-1),
                why.trim().chars().take(300).collect::<String>()
            ));
        }
        parse_included(&raw)
    }
}

/// ureq for `http://`, curl for `https://`.
pub struct ByScheme {
    plain: Plain,
    curl: Curl,
}

impl ByScheme {
    pub fn new(timeout: Duration) -> Self {
        Self {
            plain: Plain::new(timeout),
            curl: Curl::new(timeout),
        }
    }
}

impl Transport for ByScheme {
    fn send(&self, request: &Request) -> Result<Response, String> {
        if request.url.starts_with("https://") {
            self.curl.send(request)
        } else if request.url.starts_with("http://") {
            self.plain.send(request)
        } else {
            Err("only http:// and https:// addresses are fetched".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curl_config_carries_the_token_and_body_escaped_and_nothing_on_the_command_line() {
        let curl = Curl::new(Duration::from_secs(5));
        let request = Request {
            method: Method::Post,
            url: "https://api.example/repos/a/b/issues".to_owned(),
            headers: vec![("accept".to_owned(), "application/json".to_owned())],
            auth: Some(Secret::new("Bearer t0k\"en".to_owned())),
            body: Some(r#"{"body":"line\none \\ \"q\""}"#.to_owned()),
        };
        let config = curl.config(&request);
        assert!(config.contains(r#"header = "authorization: Bearer t0k\"en""#));
        assert!(config.contains(r#"data-raw = "{\"body\":\"line\\none \\\\ \\\"q\\\"\"}""#));
        assert!(config.contains(r#"request = "POST""#));
        assert_eq!(
            format!("{request:?}"),
            "POST https://api.example/repos/a/b/issues"
        );
    }

    #[test]
    fn the_last_header_block_of_an_included_answer_is_the_answer() {
        let raw = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 201 \r\nETag: W/\"x\"\r\nX-RateLimit-Remaining: 4\r\n\r\n{\"number\": 3}";
        let answer = parse_included(raw).unwrap();
        assert_eq!(answer.status, 201);
        assert_eq!(answer.header("etag"), Some("W/\"x\""));
        assert_eq!(answer.header("x-ratelimit-remaining"), Some("4"));
        assert_eq!(answer.body, "{\"number\": 3}");
        let empty = parse_included(b"HTTP/1.1 304 Not Modified\r\nETag: \"y\"\r\n\r\n").unwrap();
        assert_eq!(empty.status, 304);
        assert!(empty.body.is_empty());
        assert!(parse_included(b"").is_err());
    }
}
