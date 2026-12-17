//! A fake forge on a local port: the GitHub (`/repos/...`) or Gitea (`/api/v1/repos/...`) routes
//! `duplex files` uses, over plain HTTP, with issues, pull requests, comments and labels in memory.
//! It pages with `Link`, answers `If-None-Match` with 304, can spend a rate limit, and can take a
//! POST and close the connection without answering, which is what a client sees when it dies
//! between the forge's answer and its own ledger.

#![allow(dead_code)]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// 2026-12-01T00:00:00Z: the fake's clock starts here and moves a second per change.
pub const BASE: u64 = 1_796_083_200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Github,
    Gitea,
}

#[derive(Clone, Debug)]
pub struct FakeComment {
    pub id: u64,
    pub user: String,
    pub body: String,
    pub created: u64,
}

#[derive(Clone, Debug)]
pub struct FakeItem {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: String,
    pub labels: Vec<String>,
    pub user: String,
    pub created: u64,
    pub updated: u64,
    pub pull: bool,
    pub comments: Vec<FakeComment>,
    pub files: Vec<(String, String, u64, u64)>,
}

/// One request the fake saw.
#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: String,
    pub auth: Option<String>,
    pub status: u16,
}

#[derive(Default)]
pub struct World {
    pub clock: u64,
    /// By `owner/name`.
    pub repos: BTreeMap<String, BTreeMap<u64, FakeItem>>,
    /// Gitea label ids, by `owner/name`.
    pub labels: BTreeMap<String, Vec<(u64, String)>>,
    pub seen: Vec<Seen>,
    /// Requests left before the rate limit is spent; None for no limit.
    pub remaining: Option<u64>,
    /// The reset time a spent limit names.
    pub reset_at: u64,
    /// The next POST is applied and its connection closed without an answer.
    pub drop_next_post: bool,
    next_comment: u64,
}

impl World {
    fn tick(&mut self) -> u64 {
        self.clock += 1;
        BASE + self.clock
    }

    pub fn add(&mut self, repo: &str, number: u64, title: &str, pull: bool) {
        let at = self.tick();
        self.repos.entry(repo.to_owned()).or_default().insert(
            number,
            FakeItem {
                number,
                title: title.to_owned(),
                body: format!("Body of {number}"),
                state: "open".to_owned(),
                labels: Vec::new(),
                user: "author".to_owned(),
                created: at,
                updated: at,
                pull,
                comments: Vec::new(),
                files: if pull {
                    vec![("src/lib.rs".to_owned(), "modified".to_owned(), 3, 1)]
                } else {
                    Vec::new()
                },
            },
        );
    }

    pub fn comment(&mut self, repo: &str, number: u64, user: &str, body: &str) -> u64 {
        let at = self.tick();
        self.next_comment += 1;
        let id = 1000 + self.next_comment;
        let item = self
            .repos
            .get_mut(repo)
            .and_then(|r| r.get_mut(&number))
            .expect("an item to comment on");
        item.comments.push(FakeComment {
            id,
            user: user.to_owned(),
            body: body.to_owned(),
            created: at,
        });
        item.updated = at;
        id
    }

    pub fn item(&self, repo: &str, number: u64) -> &FakeItem {
        &self.repos[repo][&number]
    }

    pub fn count(&self, method: &str, suffix: &str) -> usize {
        self.seen
            .iter()
            .filter(|s| s.method == method && s.path.ends_with(suffix))
            .count()
    }
}

pub fn time(at: u64) -> String {
    duplex_files::store::rfc3339(at)
}

fn item_json(flavor: Flavor, repo: &str, item: &FakeItem) -> Value {
    let mut value = json!({
        "number": item.number,
        "title": item.title,
        "body": item.body,
        "state": item.state,
        "labels": item.labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
        "user": {"login": item.user},
        "created_at": time(item.created),
        "updated_at": time(item.updated),
        "closed_at": if item.state == "closed" { json!(time(item.updated)) } else { Value::Null },
        "html_url": format!("https://forge.example/{repo}/issues/{}", item.number),
        "comments": item.comments.len(),
    });
    if item.pull {
        value["pull_request"] = json!({"url": "x"});
    } else if flavor == Flavor::Gitea {
        value["pull_request"] = Value::Null;
    }
    value
}

fn comment_json(comment: &FakeComment) -> Value {
    json!({
        "id": comment.id,
        "user": {"login": comment.user},
        "body": comment.body,
        "created_at": time(comment.created),
        "updated_at": time(comment.created),
    })
}

pub struct FakeForge {
    pub url: String,
    pub world: Arc<Mutex<World>>,
    stop: Arc<AtomicBool>,
    port: u16,
    handle: Option<JoinHandle<()>>,
}

impl FakeForge {
    pub fn start(flavor: Flavor) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let world = Arc::new(Mutex::new(World::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, stopping) = (Arc::clone(&world), Arc::clone(&stop));
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    serve(flavor, port, stream, &shared);
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            world,
            stop,
            port,
            handle: Some(handle),
        }
    }

    pub fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }
}

impl Drop for FakeForge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn answer(status: u16, body: Value) -> Answer {
    Answer {
        status,
        headers: Vec::new(),
        body: body.to_string(),
    }
}

fn serve(flavor: Flavor, port: u16, stream: TcpStream, world: &Mutex<World>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return;
    };
    let (method, target) = (method.to_owned(), target.to_owned());
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut world = world.lock().unwrap();
    let limited = match world.remaining {
        Some(0) => true,
        Some(n) => {
            world.remaining = Some(n - 1);
            false
        }
        None => false,
    };
    let mut reply = if limited {
        Answer {
            status: 403,
            headers: vec![
                ("x-ratelimit-remaining".to_owned(), "0".to_owned()),
                ("x-ratelimit-reset".to_owned(), world.reset_at.to_string()),
            ],
            body: json!({"message": "API rate limit exceeded"}).to_string(),
        }
    } else {
        route(
            flavor, port, &mut world, &method, path, query, &body, &headers,
        )
    };
    if let (Some(n), false) = (world.remaining, limited) {
        reply
            .headers
            .push(("x-ratelimit-remaining".to_owned(), n.to_string()));
        reply
            .headers
            .push(("x-ratelimit-reset".to_owned(), world.reset_at.to_string()));
    }
    world.seen.push(Seen {
        method: method.clone(),
        path: path.to_owned(),
        query: query.to_owned(),
        auth: headers.get("authorization").cloned(),
        status: reply.status,
    });
    if method == "POST" && world.drop_next_post && (200..300).contains(&reply.status) {
        world.drop_next_post = false;
        return; // the stream closes with no answer
    }
    drop(world);
    let mut out = format!(
        "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(&reply.body);
    let mut stream = stream;
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

fn param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
}

fn unquote(text: &str) -> String {
    text.replace("%3A", ":")
        .replace("%3a", ":")
        .replace("%2B", "+")
}

#[allow(clippy::too_many_arguments)]
fn route(
    flavor: Flavor,
    port: u16,
    world: &mut World,
    method: &str,
    path: &str,
    query: &str,
    body: &Value,
    headers: &BTreeMap<String, String>,
) -> Answer {
    let prefix = match flavor {
        Flavor::Github => "",
        Flavor::Gitea => "/api/v1",
    };
    let Some(rest) = path
        .strip_prefix(prefix)
        .and_then(|p| p.strip_prefix("/repos/"))
    else {
        return answer(404, json!({"message": "Not Found"}));
    };
    let segments: Vec<&str> = rest.split('/').collect();
    if segments.len() < 3 {
        return answer(404, json!({"message": "Not Found"}));
    }
    let repo = format!("{}/{}", segments[0], segments[1]);
    if !world.repos.contains_key(&repo) {
        return answer(404, json!({"message": "Not Found"}));
    }
    let number = segments.get(3).and_then(|n| n.parse::<u64>().ok());
    match (method, &segments[2..]) {
        ("GET", ["issues"]) => list(flavor, port, world, &repo, path, query, headers),
        ("POST", ["issues"]) => {
            let labels = match labels_in(flavor, world, &repo, &body["labels"]) {
                Ok(labels) => labels,
                Err(reply) => return reply,
            };
            let at = world.tick();
            let items = world.repos.get_mut(&repo).unwrap();
            let number = items.keys().max().copied().unwrap_or(0) + 1;
            let item = FakeItem {
                number,
                title: body["title"].as_str().unwrap_or("").to_owned(),
                body: body["body"].as_str().unwrap_or("").to_owned(),
                state: "open".to_owned(),
                labels,
                user: "writer".to_owned(),
                created: at,
                updated: at,
                pull: false,
                comments: Vec::new(),
                files: Vec::new(),
            };
            let value = item_json(flavor, &repo, &item);
            items.insert(number, item);
            answer(201, value)
        }
        ("GET", ["issues", _]) => match world.repos[&repo].get(&number.unwrap_or(0)) {
            Some(item) => answer(200, item_json(flavor, &repo, item)),
            None => answer(404, json!({"message": "Not Found"})),
        },
        ("PATCH", ["issues", _]) => {
            let labels = if flavor == Flavor::Github && body.get("labels").is_some() {
                match labels_in(flavor, world, &repo, &body["labels"]) {
                    Ok(labels) => Some(labels),
                    Err(reply) => return reply,
                }
            } else {
                None
            };
            let at = world.tick();
            let Some(item) = world
                .repos
                .get_mut(&repo)
                .unwrap()
                .get_mut(&number.unwrap_or(0))
            else {
                return answer(404, json!({"message": "Not Found"}));
            };
            if let Some(state) = body["state"].as_str() {
                item.state = state.to_owned();
            }
            if let Some(labels) = labels {
                item.labels = labels;
            }
            item.updated = at;
            let value = item_json(flavor, &repo, item);
            answer(201, value)
        }
        ("PUT", ["issues", _, "labels"]) => {
            let labels = match labels_in(flavor, world, &repo, &body["labels"]) {
                Ok(labels) => labels,
                Err(reply) => return reply,
            };
            let at = world.tick();
            let item = world
                .repos
                .get_mut(&repo)
                .unwrap()
                .get_mut(&number.unwrap_or(0))
                .unwrap();
            item.labels = labels;
            item.updated = at;
            answer(
                200,
                json!(
                    item.labels
                        .iter()
                        .map(|l| json!({"name": l}))
                        .collect::<Vec<_>>()
                ),
            )
        }
        ("GET", ["issues", _, "comments"]) => {
            let since = param(query, "since").map(unquote);
            let item = &world.repos[&repo][&number.unwrap_or(0)];
            let comments: Vec<Value> = item
                .comments
                .iter()
                .filter(|c| {
                    since
                        .as_deref()
                        .is_none_or(|s| time(c.created).as_str() >= s)
                })
                .map(comment_json)
                .collect();
            answer(200, json!(comments))
        }
        ("POST", ["issues", _, "comments"]) => {
            let text = body["body"].as_str().unwrap_or("").to_owned();
            let id = world.comment(&repo, number.unwrap_or(0), "writer", &text);
            let item = &world.repos[&repo][&number.unwrap_or(0)];
            let made = item.comments.iter().find(|c| c.id == id).unwrap();
            answer(201, comment_json(made))
        }
        ("GET", ["pulls", _]) => {
            let item = &world.repos[&repo][&number.unwrap_or(0)];
            let (additions, deletions) = item
                .files
                .iter()
                .fold((0, 0), |(a, d), f| (a + f.2, d + f.3));
            answer(
                200,
                json!({"number": item.number, "draft": false, "merged": item.state == "merged",
                       "head": {"ref": format!("feature/{}", item.number)}, "base": {"ref": "main"},
                       "additions": additions, "deletions": deletions, "changed_files": item.files.len()}),
            )
        }
        ("GET", ["pulls", _, "files"]) => {
            let item = &world.repos[&repo][&number.unwrap_or(0)];
            answer(
                200,
                json!(item.files.iter().map(|f| json!({"filename": f.0, "status": f.1, "additions": f.2, "deletions": f.3})).collect::<Vec<_>>()),
            )
        }
        ("GET", ["labels"]) if flavor == Flavor::Gitea => {
            let labels = world.labels.get(&repo).cloned().unwrap_or_default();
            answer(
                200,
                json!(
                    labels
                        .iter()
                        .map(|(id, name)| json!({"id": id, "name": name}))
                        .collect::<Vec<_>>()
                ),
            )
        }
        _ => answer(404, json!({"message": "Not Found"})),
    }
}

/// The label names a write names: GitHub sends names, Gitea sends ids it must know.
fn labels_in(
    flavor: Flavor,
    world: &World,
    repo: &str,
    value: &Value,
) -> Result<Vec<String>, Answer> {
    let Some(list) = value.as_array() else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry in list {
        match flavor {
            Flavor::Github => names.push(entry.as_str().unwrap_or("").to_owned()),
            Flavor::Gitea => {
                let id = entry
                    .as_u64()
                    .ok_or_else(|| answer(422, json!({"message": "labels are ids"})))?;
                let known = world
                    .labels
                    .get(repo)
                    .and_then(|all| all.iter().find(|(i, _)| *i == id));
                match known {
                    Some((_, name)) => names.push(name.clone()),
                    None => {
                        return Err(answer(
                            422,
                            json!({"message": format!("label {id} does not exist")}),
                        ));
                    }
                }
            }
        }
    }
    names.sort();
    Ok(names)
}

fn list(
    flavor: Flavor,
    port: u16,
    world: &World,
    repo: &str,
    path: &str,
    query: &str,
    headers: &BTreeMap<String, String>,
) -> Answer {
    let since = param(query, "since").map(unquote);
    let mut items: Vec<&FakeItem> = world.repos[repo]
        .values()
        .filter(|i| {
            since
                .as_deref()
                .is_none_or(|s| time(i.updated).as_str() >= s)
        })
        .collect();
    match flavor {
        // GitHub sorts as asked (updated, ascending); this Gitea lists newest number first.
        Flavor::Github => items.sort_by_key(|i| (i.updated, i.number)),
        Flavor::Gitea => items.sort_by_key(|i| std::cmp::Reverse(i.number)),
    }
    let size: usize = match flavor {
        Flavor::Github => param(query, "per_page"),
        Flavor::Gitea => param(query, "limit"),
    }
    .and_then(|n| n.parse().ok())
    .unwrap_or(30)
    // Small pages, so paging is exercised.
    .min(2);
    let page: usize = param(query, "page")
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let chunk: Vec<Value> = items
        .iter()
        .skip((page - 1) * size)
        .take(size)
        .map(|i| item_json(flavor, repo, i))
        .collect();
    let body = json!(chunk).to_string();
    let etag = format!(
        "\"{}\"",
        Sha256::digest(body.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    if headers.get("if-none-match") == Some(&etag) {
        return Answer {
            status: 304,
            headers: vec![("etag".to_owned(), etag)],
            body: String::new(),
        };
    }
    let mut reply = Answer {
        status: 200,
        headers: vec![("etag".to_owned(), etag)],
        body,
    };
    if page * size < items.len() {
        let rest: Vec<&str> = query
            .split('&')
            .filter(|p| !p.starts_with("page="))
            .collect();
        reply.headers.push((
            "link".to_owned(),
            format!(
                "<http://127.0.0.1:{port}{path}?{}&page={}>; rel=\"next\"",
                rest.join("&"),
                page + 1
            ),
        ));
    }
    reply
}
