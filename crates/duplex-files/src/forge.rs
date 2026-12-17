//! The REST calls the tree needs, on GitHub (`api.github.com`) and on Gitea or Forgejo (`/api/v1`).
//! Both list issues and pull requests together at `/repos/{owner}/{repo}/issues`, page with a `Link`
//! header, and name their fields alike; they differ in the auth scheme, the page-size parameter, the
//! sort they offer, and in how labels are set (GitHub takes names, Gitea takes ids).
//!
//! Every call goes through one place, which honours the rate limit: an answer that says the limit is
//! spent blocks the provider until its reset, and later calls fail at once without a request.

use crate::config::{Kind, Secret};
use crate::http::{Method, Request, Response, Transport};
use crate::model::{Comment, FileChange, Full, Item, ItemKind, PullInfo};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;

/// Pull request files listed in an item's file; past this the file says how many there are.
pub const MAX_FILES: usize = 300;
/// How long a rate-limit answer without a reset time blocks the provider.
const DEFAULT_BACKOFF_SECS: u64 = 60;
const DETAIL_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    /// The provider's rate limit is spent until this Unix time.
    RateLimited { until: u64 },
    /// An answer other than 2xx (or 304 where none was asked for).
    Status { code: u16, detail: String },
    /// No answer.
    Unreachable(String),
    /// An answer that is not the JSON the route gives.
    Invalid(String),
}

impl ApiError {
    /// Worth trying again later unchanged: a spent rate limit, no answer, or a server error.
    pub fn transient(&self) -> bool {
        match self {
            Self::RateLimited { .. } | Self::Unreachable(_) => true,
            Self::Status { code, .. } => *code >= 500 || *code == 408,
            Self::Invalid(_) => false,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited { until } => {
                write!(f, "rate limited until {}", crate::store::rfc3339(*until))
            }
            Self::Status { code, detail } if detail.is_empty() => write!(f, "HTTP {code}"),
            Self::Status { code, detail } => write!(f, "HTTP {code}: {detail}"),
            Self::Unreachable(why) => write!(f, "no answer: {why}"),
            Self::Invalid(why) => write!(f, "answer not understood: {why}"),
        }
    }
}

/// A list's entries and its first page's ETag.
type Pages = (Vec<Value>, Option<String>);

/// A list read with `If-None-Match`.
pub enum Listing {
    /// 304: nothing changed since the ETag was taken.
    Unchanged,
    /// Every page, and the first page's ETag (to send next time) when it had one.
    Items {
        items: Vec<Item>,
        etag: Option<String>,
    },
}

pub struct Forge {
    kind: Kind,
    api: String,
    origin: String,
    auth: Option<Secret>,
    transport: Box<dyn Transport>,
    clock: fn() -> u64,
    blocked_until: Cell<u64>,
    requests: Cell<u64>,
}

/// `scheme://host[:port]` of an address.
fn origin_of(url: &str) -> String {
    let after = url.find("://").map_or(0, |at| at + 3);
    let end = url[after..].find('/').map_or(url.len(), |at| after + at);
    url[..end].to_owned()
}

/// The `rel="next"` address of a `Link` header.
fn next_link(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params
            .split(';')
            .any(|p| p.trim().replace(' ', "") == "rel=\"next\"")
            .then(|| {
                url.trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_owned()
            })
    })
}

fn detail_of(body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| body.trim().to_owned());
    message.chars().take(DETAIL_CHARS).collect()
}

impl Forge {
    /// `api` is the API root (`ProviderConfig::api_root`); `token` the bare token.
    pub fn new(
        kind: Kind,
        api: &str,
        token: Option<&Secret>,
        transport: Box<dyn Transport>,
        clock: fn() -> u64,
    ) -> Self {
        let auth = token.map(|t| {
            Secret::new(match kind {
                Kind::Github => format!("Bearer {}", t.expose()),
                Kind::Gitea => format!("token {}", t.expose()),
            })
        });
        Self {
            kind,
            api: api.trim_end_matches('/').to_owned(),
            origin: origin_of(api),
            auth,
            transport,
            clock,
            blocked_until: Cell::new(0),
            requests: Cell::new(0),
        }
    }

    /// Requests sent so far.
    pub fn requests(&self) -> u64 {
        self.requests.get()
    }

    /// The Unix time the rate limit blocks calls until, when it does now.
    pub fn blocked_until(&self) -> Option<u64> {
        let until = self.blocked_until.get();
        (until > (self.clock)()).then_some(until)
    }

    fn page_param(&self) -> &'static str {
        match self.kind {
            Kind::Github => "per_page=100",
            Kind::Gitea => "limit=50",
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.api, path)
    }

    fn request(
        &self,
        method: Method,
        url: &str,
        etag: Option<&str>,
        body: Option<Value>,
    ) -> Request {
        let accept = match self.kind {
            Kind::Github => "application/vnd.github+json",
            Kind::Gitea => "application/json",
        };
        let mut headers = vec![
            ("accept".to_owned(), accept.to_owned()),
            ("user-agent".to_owned(), "duplex-files".to_owned()),
        ];
        if self.kind == Kind::Github {
            headers.push(("x-github-api-version".to_owned(), "2022-11-28".to_owned()));
        }
        if let Some(etag) = etag {
            headers.push(("if-none-match".to_owned(), etag.to_owned()));
        }
        Request {
            method,
            url: url.to_owned(),
            headers,
            auth: self.auth.clone(),
            body: body.map(|b| b.to_string()),
        }
    }

    /// Sends one request, keeping the rate limit: a spent limit blocks until its reset.
    fn send(&self, request: &Request) -> Result<Response, ApiError> {
        if let Some(until) = self.blocked_until() {
            return Err(ApiError::RateLimited { until });
        }
        // An address outside the API's origin (a `Link` to elsewhere) never gets the token.
        if origin_of(&request.url) != self.origin {
            return Err(ApiError::Invalid(format!(
                "an address outside {}",
                self.origin
            )));
        }
        self.requests.set(self.requests.get() + 1);
        let answer = self
            .transport
            .send(request)
            .map_err(ApiError::Unreachable)?;
        let now = (self.clock)();
        let reset = answer
            .header("x-ratelimit-reset")
            .and_then(|r| r.trim().parse::<u64>().ok());
        let spent = answer.header("x-ratelimit-remaining").map(str::trim) == Some("0");
        if spent {
            self.blocked_until
                .set(reset.unwrap_or(now + DEFAULT_BACKOFF_SECS).max(now + 1));
        }
        if matches!(answer.status, 403 | 429) {
            let retry = answer
                .header("retry-after")
                .and_then(|r| r.trim().parse::<u64>().ok());
            let limited = spent
                || retry.is_some()
                || answer.status == 429
                || answer.body.to_ascii_lowercase().contains("rate limit");
            if limited {
                let until = match (spent, retry) {
                    (true, _) => self.blocked_until.get(),
                    (false, Some(secs)) => now + secs.max(1),
                    (false, None) => now + DEFAULT_BACKOFF_SECS,
                };
                self.blocked_until.set(until.max(self.blocked_until.get()));
                return Err(ApiError::RateLimited { until });
            }
        }
        Ok(answer)
    }

    fn json_of(answer: &Response) -> Result<Value, ApiError> {
        if !(200..300).contains(&answer.status) {
            return Err(ApiError::Status {
                code: answer.status,
                detail: detail_of(&answer.body),
            });
        }
        if answer.body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&answer.body).map_err(|e| ApiError::Invalid(e.to_string()))
    }

    fn get(&self, path: &str) -> Result<Value, ApiError> {
        let answer = self.send(&self.request(Method::Get, &self.url(path), None, None))?;
        Self::json_of(&answer)
    }

    fn write(&self, method: Method, path: &str, body: Value) -> Result<Value, ApiError> {
        let answer = self.send(&self.request(method, &self.url(path), None, Some(body)))?;
        Self::json_of(&answer)
    }

    /// Every page of a list from `first`, up to `cap` entries; with an ETag, a 304 is `None`.
    fn pages(
        &self,
        first: &str,
        etag: Option<&str>,
        cap: usize,
    ) -> Result<Option<Pages>, ApiError> {
        let mut url = first.to_owned();
        let mut all = Vec::new();
        let mut first_etag = None;
        let mut first_page = true;
        loop {
            let sent = if first_page { etag } else { None };
            let answer = self.send(&self.request(Method::Get, &url, sent, None))?;
            if answer.status == 304 && first_page && etag.is_some() {
                return Ok(None);
            }
            if first_page {
                first_etag = answer.header("etag").map(str::to_owned);
            }
            let page = Self::json_of(&answer)?;
            let entries = page
                .as_array()
                .ok_or_else(|| ApiError::Invalid("a list answer that is not a list".to_owned()))?;
            all.extend(entries.iter().cloned());
            first_page = false;
            match answer.header("link").and_then(next_link) {
                Some(next) if all.len() < cap && !entries.is_empty() => url = next,
                _ => break,
            }
        }
        all.truncate(cap);
        Ok(Some((all, first_etag)))
    }

    /// The address of the change list: every issue and pull request updated at or after `since`.
    pub fn list_url(&self, repo: &str, since: Option<&str>) -> String {
        let mut url = format!(
            "{}/repos/{repo}/issues?state=all&{}",
            self.api,
            self.page_param()
        );
        if self.kind == Kind::Github {
            url.push_str("&sort=updated&direction=asc");
        }
        if let Some(since) = since {
            url.push_str("&since=");
            url.push_str(&duplex_proto::client::quote(since, ""));
        }
        url
    }

    /// Issues and pull requests updated since `since`, all pages; `Unchanged` when the first page
    /// answers 304 to `etag`.
    pub fn list_changed(
        &self,
        repo: &str,
        since: Option<&str>,
        etag: Option<&str>,
    ) -> Result<Listing, ApiError> {
        let url = self.list_url(repo, since);
        match self.pages(&url, etag, usize::MAX)? {
            None => Ok(Listing::Unchanged),
            Some((values, etag)) => Ok(Listing::Items {
                items: values.iter().filter_map(Item::from_json).collect(),
                etag,
            }),
        }
    }

    pub fn issue(&self, repo: &str, number: u64) -> Result<Item, ApiError> {
        let value = self.get(&format!("/repos/{repo}/issues/{number}"))?;
        Item::from_json(&value)
            .ok_or_else(|| ApiError::Invalid("an issue without a number".to_owned()))
    }

    pub fn comments(
        &self,
        repo: &str,
        number: u64,
        since: Option<&str>,
    ) -> Result<Vec<Comment>, ApiError> {
        let mut url = format!(
            "{}/repos/{repo}/issues/{number}/comments?{}",
            self.api,
            self.page_param()
        );
        if let Some(since) = since {
            url.push_str("&since=");
            url.push_str(&duplex_proto::client::quote(since, ""));
        }
        let (values, _) = self.pages(&url, None, usize::MAX)?.unwrap_or_default();
        Ok(values.iter().filter_map(Comment::from_json).collect())
    }

    pub fn pull(&self, repo: &str, number: u64) -> Result<PullInfo, ApiError> {
        Ok(PullInfo::from_json(
            &self.get(&format!("/repos/{repo}/pulls/{number}"))?,
        ))
    }

    pub fn pull_files(&self, repo: &str, number: u64) -> Result<Vec<FileChange>, ApiError> {
        let url = format!(
            "{}/repos/{repo}/pulls/{number}/files?{}",
            self.api,
            self.page_param()
        );
        let (values, _) = self.pages(&url, None, MAX_FILES)?.unwrap_or_default();
        Ok(values.iter().filter_map(FileChange::from_json).collect())
    }

    /// An item with its comments and, for a pull request, its branches, diff stat and files.
    pub fn full(&self, repo: &str, item: Item) -> Result<Full, ApiError> {
        let comments = if item.comments > 0 {
            self.comments(repo, item.number, None)?
        } else {
            Vec::new()
        };
        let (pull, files) = if item.kind == ItemKind::Pull {
            (
                Some(self.pull(repo, item.number)?),
                self.pull_files(repo, item.number)?,
            )
        } else {
            (None, Vec::new())
        };
        Ok(Full {
            item,
            comments,
            pull,
            files,
        })
    }

    /// Gitea's label ids by name, for the label names a write names.
    fn label_ids(&self, repo: &str, names: &[String]) -> Result<Vec<u64>, ApiError> {
        let url = format!("{}/repos/{repo}/labels?{}", self.api, self.page_param());
        let (values, _) = self.pages(&url, None, usize::MAX)?.unwrap_or_default();
        let ids: HashMap<&str, u64> = values
            .iter()
            .filter_map(|l| Some((l["name"].as_str()?, l["id"].as_u64()?)))
            .collect();
        names
            .iter()
            .map(|name| {
                ids.get(name.as_str())
                    .copied()
                    .ok_or_else(|| ApiError::Status {
                        code: 422,
                        detail: format!("{repo} has no label {name:?}"),
                    })
            })
            .collect()
    }

    fn labels_value(&self, repo: &str, labels: &[String]) -> Result<Value, ApiError> {
        Ok(match self.kind {
            Kind::Github => json!(labels),
            Kind::Gitea => json!(self.label_ids(repo, labels)?),
        })
    }

    /// Opens an issue; its number.
    pub fn create_issue(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<u64, ApiError> {
        let mut payload = json!({"title": title, "body": body});
        if !labels.is_empty() {
            payload["labels"] = self.labels_value(repo, labels)?;
        }
        let made = self.write(Method::Post, &format!("/repos/{repo}/issues"), payload)?;
        made["number"]
            .as_u64()
            .ok_or_else(|| ApiError::Invalid("a new issue without a number".to_owned()))
    }

    /// Posts a comment; its id.
    pub fn create_comment(&self, repo: &str, number: u64, body: &str) -> Result<u64, ApiError> {
        let made = self.write(
            Method::Post,
            &format!("/repos/{repo}/issues/{number}/comments"),
            json!({"body": body}),
        )?;
        made["id"]
            .as_u64()
            .ok_or_else(|| ApiError::Invalid("a new comment without an id".to_owned()))
    }

    /// Sets an item's state and its whole label set; each is left alone when None.
    pub fn edit(
        &self,
        repo: &str,
        number: u64,
        state: Option<&str>,
        labels: Option<&[String]>,
    ) -> Result<(), ApiError> {
        let path = format!("/repos/{repo}/issues/{number}");
        match self.kind {
            Kind::Github => {
                let mut payload = json!({});
                if let Some(state) = state {
                    payload["state"] = json!(state);
                }
                if let Some(labels) = labels {
                    payload["labels"] = json!(labels);
                }
                self.write(Method::Patch, &path, payload)?;
            }
            Kind::Gitea => {
                if let Some(state) = state {
                    self.write(Method::Patch, &path, json!({"state": state}))?;
                }
                if let Some(labels) = labels {
                    let ids = self.labels_value(repo, labels)?;
                    self.write(
                        Method::Put,
                        &format!("{path}/labels"),
                        json!({"labels": ids}),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// The issue opened since `since` whose body holds `marker`, if any.
    pub fn find_issue_with(
        &self,
        repo: &str,
        marker: &str,
        since: &str,
    ) -> Result<Option<u64>, ApiError> {
        let url = self.list_url(repo, Some(since));
        let (values, _) = self.pages(&url, None, usize::MAX)?.unwrap_or_default();
        Ok(values
            .iter()
            .filter(|v| v["body"].as_str().is_some_and(|b| b.contains(marker)))
            .find_map(|v| v["number"].as_u64()))
    }

    /// The comment on `number` posted since `since` whose body holds `marker`, if any.
    pub fn find_comment_with(
        &self,
        repo: &str,
        number: u64,
        marker: &str,
        since: &str,
    ) -> Result<Option<u64>, ApiError> {
        Ok(self
            .comments(repo, number, Some(since))?
            .into_iter()
            .find(|c| c.body.contains(marker))
            .map(|c| c.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Canned {
        answers: RefCell<Vec<Response>>,
        seen: Rc<RefCell<Vec<String>>>,
    }

    impl Transport for Canned {
        fn send(&self, request: &Request) -> Result<Response, String> {
            self.seen.borrow_mut().push(request.url.clone());
            Ok(self.answers.borrow_mut().remove(0))
        }
    }

    fn answer(status: u16, headers: &[(&str, &str)], body: &str) -> Response {
        Response {
            status,
            headers: headers
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            body: body.to_owned(),
        }
    }

    fn canned(answers: Vec<Response>) -> (Forge, Rc<RefCell<Vec<String>>>) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let transport = Canned {
            answers: RefCell::new(answers),
            seen: Rc::clone(&seen),
        };
        (
            Forge::new(
                Kind::Github,
                "https://api.example",
                None,
                Box::new(transport),
                || 1000,
            ),
            seen,
        )
    }

    #[test]
    fn a_spent_rate_limit_blocks_until_its_reset_without_another_request() {
        let (forge, seen) = canned(vec![answer(
            403,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", "4600"),
            ],
            r#"{"message": "API rate limit exceeded"}"#,
        )]);
        assert_eq!(
            forge.issue("a/b", 1).unwrap_err(),
            ApiError::RateLimited { until: 4600 }
        );
        assert_eq!(
            forge.issue("a/b", 1).unwrap_err(),
            ApiError::RateLimited { until: 4600 }
        );
        assert_eq!(seen.borrow().len(), 1, "the second call sent nothing");
        assert_eq!(forge.blocked_until(), Some(4600));
    }

    #[test]
    fn a_retry_after_or_a_secondary_limit_backs_off_and_a_plain_403_does_not() {
        let (forge, _) = canned(vec![answer(429, &[("retry-after", "30")], "")]);
        assert_eq!(
            forge.issue("a/b", 1).unwrap_err(),
            ApiError::RateLimited { until: 1030 }
        );
        let (forge, _) = canned(vec![answer(
            403,
            &[],
            r#"{"message": "You have exceeded a secondary rate limit"}"#,
        )]);
        assert_eq!(
            forge.issue("a/b", 1).unwrap_err(),
            ApiError::RateLimited { until: 1060 }
        );
        let (forge, _) = canned(vec![answer(
            403,
            &[],
            r#"{"message": "Resource not accessible"}"#,
        )]);
        assert_eq!(
            forge.issue("a/b", 1).unwrap_err(),
            ApiError::Status {
                code: 403,
                detail: "Resource not accessible".to_owned()
            }
        );
    }

    #[test]
    fn pages_follow_next_links_on_the_api_origin_only() {
        let (forge, seen) = canned(vec![
            answer(
                200,
                &[
                    ("etag", "\"e1\""),
                    (
                        "link",
                        "<https://api.example/repos/a/b/issues?page=2>; rel=\"next\", <https://api.example/x?page=9>; rel=\"last\"",
                    ),
                ],
                r#"[{"number": 1, "title": "one", "updated_at": "t1"}]"#,
            ),
            answer(
                200,
                &[(
                    "link",
                    "<https://elsewhere.example/steal?page=3>; rel=\"next\"",
                )],
                r#"[{"number": 2, "title": "two", "pull_request": {}, "updated_at": "t2"}]"#,
            ),
        ]);
        let Err(why) = forge.list_changed("a/b", Some("2026-12-01T00:00:00Z"), None) else {
            panic!("a link off the API origin is refused");
        };
        assert!(
            why.to_string().contains("outside https://api.example"),
            "{why}"
        );
        assert_eq!(seen.borrow().len(), 2);
        assert!(
            seen.borrow()[0].contains("since=2026-12-01T00%3A00%3A00Z"),
            "{:?}",
            seen.borrow()
        );
    }

    #[test]
    fn a_304_to_the_etag_is_unchanged() {
        let (forge, _) = canned(vec![answer(304, &[("etag", "\"e1\"")], "")]);
        assert!(matches!(
            forge.list_changed("a/b", None, Some("\"e1\"")).unwrap(),
            Listing::Unchanged
        ));
    }

    #[test]
    fn the_next_link_is_read_from_any_position() {
        assert_eq!(
            next_link("<https://h/a?page=1>; rel=\"prev\", <https://h/a?page=3>; rel=\"next\""),
            Some("https://h/a?page=3".to_owned())
        );
        assert_eq!(next_link("<https://h/a?page=1>; rel=\"last\""), None);
        assert_eq!(origin_of("http://forge:3000/api/v1"), "http://forge:3000");
    }
}
