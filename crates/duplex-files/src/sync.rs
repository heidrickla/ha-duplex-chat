//! One pass over every configured repository: first what agents wrote in the tree (new issues, new
//! comments, front matter edits), then what changed at the forge since the last pass.
//!
//! The tree for a repository is `<root>/<provider>/<owner>/<repo>/`, with `issues/<n>.md` and
//! `pulls/<n>.md`. Write-back, where the provider and the repository both turn it on, reads
//! `issues/new/*.md` (a new issue), `issues/<n>.comments/new/*.md` and `pulls/<n>.comments/new/*.md`
//! (a new comment) and a changed `state` or `labels` in an item's front matter. Each write is in the
//! ledger as `pending` before it is sent, and carries a marker (`<!-- duplex-files:<op> -->`) in what
//! it posts, so a pass that finds it still pending (the process died between the forge's answer and
//! the ledger) looks for the marker before it posts again. A failure leaves `<file>.error` beside the
//! file. Nothing outside the configured repositories is read or written.

use crate::config::{Config, ProviderConfig, RepoConfig};
use crate::forge::{ApiError, Forge, Listing};
use crate::http::ByScheme;
use crate::markdown::{self, Context};
use crate::model::{Full, Item, ItemKind};
use crate::notify::{self, Notifier};
use crate::store::{self, Change, ItemRecord, LedgerEntry, PendingNotice, Store};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Items written between saves of the state during a long listing.
const SAVE_EVERY: usize = 25;
/// How far before a pending write's time its marker is looked for, against clock skew.
const MARKER_SLACK_SECS: u64 = 600;
/// The longest a provider is skipped after failed passes.
const MAX_BACKOFF_SECS: u64 = 30 * 60;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// What one pass did.
#[derive(Debug, Default)]
pub struct Report {
    /// Item files written from the forge.
    pub written: usize,
    /// Repositories whose listing answered 304 or listed nothing new.
    pub unchanged: usize,
    /// Write-backs done.
    pub sent: usize,
    pub notices: usize,
    /// Providers skipped for a spent rate limit, with the time they are free.
    pub rate_limited: Vec<(String, u64)>,
    pub errors: Vec<String>,
    /// Errors a later try may not repeat (no answer, a server error): the provider backs off.
    pub transient: usize,
}

/// Why an item's file is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    /// The listing showed it changed; notices go out when the repository is past its first import.
    Pulled { notify: bool },
    /// Its file was missing or had an edit that is not written back.
    Restored,
    /// A write-back changed it; the change log has the write-back's own line.
    WroteBack,
}

struct Target<'a> {
    provider: &'a ProviderConfig,
    repo: &'a RepoConfig,
    forge: &'a Forge,
}

impl Target<'_> {
    fn key(&self) -> String {
        format!("{}/{}", self.provider.name, self.repo.repo)
    }

    fn writes(&self) -> bool {
        self.provider.writes(self.repo)
    }

    fn mirrors(&self, kind: ItemKind) -> bool {
        match kind {
            ItemKind::Issue => self.repo.issues,
            ItemKind::Pull => self.repo.pulls,
        }
    }
}

pub struct Engine {
    config: Config,
    store: Store,
    forges: Vec<Forge>,
    notifier: Option<Notifier>,
    log: Box<dyn Fn(&str)>,
    clock: fn() -> u64,
    /// Per provider: failed passes in a row, and the time before which it is skipped.
    backoff: Vec<(u32, u64)>,
}

/// The ledger key of a write-back: the repository, the file and what it asks for.
fn op_id(target: &str, rel: &str, payload: &str) -> String {
    store::sha256_hex(format!("{target}\n{rel}\n{payload}").as_bytes())[..24].to_owned()
}

fn marker(op: &str) -> String {
    format!("<!-- duplex-files:{op} -->")
}

/// A file's text with `\r\n` as `\n`.
fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.replace("\r\n", "\n"))
}

fn error_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".error");
    PathBuf::from(name)
}

/// The Markdown files an agent dropped in `dir`: `*.md`, not hidden, not a temporary.
/// A link is never followed, to a file or a folder, so nothing outside the tree is read and sent.
fn dropped(dir: &Path) -> Vec<PathBuf> {
    let real = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !real(dir) || !dir.parent().is_some_and(real) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".md") && !n.starts_with('.'))
        })
        .collect();
    files.sort();
    files
}

/// An item file's text without its `state` and `labels` lines, which are what an edit may change.
fn core_of(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_head = false;
    let mut in_list = false;
    for (index, line) in text.lines().enumerate() {
        if index == 0 && line == "---" {
            in_head = true;
            out.push(line);
            continue;
        }
        if in_head && line == "---" {
            in_head = false;
            in_list = false;
            out.push(line);
            continue;
        }
        if in_head {
            let trimmed = line.trim_start();
            if in_list && (line.starts_with([' ', '\t']) || trimmed.starts_with('-')) {
                continue;
            }
            in_list = false;
            if line.starts_with("state:") {
                continue;
            }
            if let Some(rest) = line.strip_prefix("labels:") {
                in_list = rest.trim().is_empty();
                continue;
            }
        }
        out.push(line);
    }
    out.join("\n")
}

fn record_of(full: &Full, sha256: String, core: &str) -> ItemRecord {
    let item = &full.item;
    ItemRecord {
        updated_at: item.updated_at.clone(),
        sha256,
        core_sha256: store::sha256_hex(core.as_bytes()),
        title: item.title.clone(),
        state: item.state.clone(),
        labels: item.labels.clone(),
        comments: item.comments,
        last_commenter: full
            .comments
            .last()
            .map(|c| c.author.clone())
            .unwrap_or_default(),
        merged: full.pull.as_ref().is_some_and(|p| p.merged),
    }
}

/// The fields that differ between an item's last record and its new one, as the change log names them.
fn changed_fields(old: &ItemRecord, new: &ItemRecord) -> Vec<String> {
    let mut fields = Vec::new();
    if old.title != new.title {
        fields.push("title".to_owned());
    }
    if old.state != new.state {
        fields.push("state".to_owned());
    }
    if old.labels != new.labels {
        fields.push("labels".to_owned());
    }
    if old.comments != new.comments {
        fields.push("comments".to_owned());
    }
    if old.merged != new.merged {
        fields.push("merged".to_owned());
    }
    if fields.is_empty() {
        fields.push("body".to_owned());
    }
    fields
}

/// A notice's text: what changed, the item's title, and its file.
fn notice_text(
    target: &str,
    kind: ItemKind,
    number: u64,
    old: Option<&ItemRecord>,
    new: &ItemRecord,
    path: &str,
) -> String {
    let mut what = Vec::new();
    match old {
        None => what.push("new".to_owned()),
        Some(old) => {
            if new.comments > old.comments {
                let n = new.comments - old.comments;
                let by = if new.last_commenter.is_empty() {
                    String::new()
                } else {
                    format!(", the latest by {}", new.last_commenter)
                };
                what.push(format!(
                    "{n} new {}{by}",
                    if n == 1 { "comment" } else { "comments" }
                ));
            }
            if old.state != new.state {
                what.push(format!("{} to {}", old.state, new.state));
            }
            if !old.merged && new.merged {
                what.push("merged".to_owned());
            }
            if old.labels != new.labels {
                what.push(format!("labels {}", new.labels.join(", ")));
            }
            if old.title != new.title {
                what.push("retitled".to_owned());
            }
            if what.is_empty() {
                what.push("edited".to_owned());
            }
        }
    }
    let title: String = new.title.chars().take(120).collect();
    notify::fit(&format!(
        "{target} {} {number}: {}. \"{title}\". File {path}",
        kind.word(),
        what.join("; ")
    ))
}

impl Engine {
    /// The engine for a loaded config: each provider's token read now, and the tree's lock taken.
    pub fn new(config: Config, log: Box<dyn Fn(&str)>, clock: fn() -> u64) -> Result<Self, String> {
        let mut forges = Vec::new();
        for provider in &config.providers {
            let token = provider
                .token()
                .read(&format!("provider {:?}", provider.name))?;
            forges.push(Forge::new(
                provider.kind,
                &provider.api_root(),
                token.as_ref(),
                Box::new(ByScheme::new(HTTP_TIMEOUT)),
                clock,
            ));
        }
        let notifier = match &config.notices {
            Some(notices) => {
                let token = notices
                    .token()
                    .read("notices")?
                    .ok_or("notices: no token")?;
                Some(Notifier::new(&notices.broker_url, &notices.service, token))
            }
            None => None,
        };
        let store = Store::open(&config.root)?;
        let backoff = vec![(0, 0); config.providers.len()];
        Ok(Self {
            config,
            store,
            forges,
            notifier,
            log,
            clock,
            backoff,
        })
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs(self.config.interval_secs)
    }

    pub fn root(&self) -> &Path {
        self.store.root()
    }

    /// Requests sent to each provider so far, by name.
    pub fn requests(&self) -> Vec<(String, u64)> {
        self.config
            .providers
            .iter()
            .zip(&self.forges)
            .map(|(p, f)| (p.name.clone(), f.requests()))
            .collect()
    }

    fn say(&self, text: &str) {
        (self.log)(text);
    }

    /// One pass over every repository, then the notices.
    pub fn pass(&mut self) -> Report {
        let mut report = Report::default();
        let now = (self.clock)();
        let config = std::mem::replace(&mut self.config, empty_config());
        let forges = std::mem::take(&mut self.forges);
        for (index, provider) in config.providers.iter().enumerate() {
            let forge = &forges[index];
            if let Some(until) = forge.blocked_until() {
                report.rate_limited.push((provider.name.clone(), until));
                continue;
            }
            if self.backoff[index].1 > now {
                continue;
            }
            let mut failed = false;
            for repo in &provider.repos {
                let target = Target {
                    provider,
                    repo,
                    forge,
                };
                let transient = report.transient;
                self.write_back(&target, &mut report);
                self.pull(&target, &mut report);
                if let Err(why) = self.store.save() {
                    report.errors.push(why);
                }
                failed |= report.transient > transient;
                if let Some(until) = forge.blocked_until() {
                    report.rate_limited.push((provider.name.clone(), until));
                    self.say(&format!(
                        "{}: rate limited until {}; the rest waits for it",
                        provider.name,
                        store::rfc3339(until)
                    ));
                    break;
                }
            }
            let (fails, _) = self.backoff[index];
            self.backoff[index] = if failed {
                let delay = config
                    .interval_secs
                    .saturating_mul(1 << fails.min(10))
                    .min(MAX_BACKOFF_SECS);
                (fails + 1, now + delay)
            } else {
                (0, 0)
            };
        }
        self.config = config;
        self.forges = forges;
        if let Some(notifier) = &self.notifier {
            let flushed = notifier.flush(&mut self.store.state.outbox);
            report.notices += flushed.posted;
            for why in flushed.dropped {
                self.say(&format!("notice dropped: {why}"));
            }
            let excess = self
                .store
                .state
                .outbox
                .len()
                .saturating_sub(notify::OUTBOX_LIMIT);
            self.store.state.outbox.drain(..excess);
            if let Err(why) = self.store.save() {
                report.errors.push(why);
            }
        }
        report
    }

    fn repo_dir(&self, target: &Target<'_>) -> PathBuf {
        self.store
            .root()
            .join(&target.provider.name)
            .join(target.repo.owner())
            .join(target.repo.name())
    }

    fn item_path(&self, target: &Target<'_>, kind: ItemKind, number: u64) -> PathBuf {
        self.repo_dir(target)
            .join(kind.folder())
            .join(format!("{number}.md"))
    }

    fn rel(&self, path: &Path) -> String {
        path.strip_prefix(self.store.root())
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn fail(&self, report: &mut Report, target: &Target<'_>, what: &str, why: &ApiError) {
        let text = format!("{}: {what}: {why}", target.key());
        self.say(&text);
        report.errors.push(text);
        if why.transient() && !matches!(why, ApiError::RateLimited { .. }) {
            report.transient += 1;
        }
    }

    /// Writes an item's file from the forge and records it.
    fn refresh(
        &mut self,
        target: &Target<'_>,
        item: Item,
        why: Why,
        report: &mut Report,
    ) -> Result<(), ApiError> {
        let (kind, number) = (item.kind, item.number);
        let full = target.forge.full(&target.repo.repo, item)?;
        let path = self.item_path(target, kind, number);
        let text = markdown::render(
            &full,
            &Context {
                provider: &target.provider.name,
                repo: &target.repo.repo,
                write: target.writes(),
            },
        );
        store::write_atomic(&path, text.as_bytes()).map_err(|e| {
            ApiError::Invalid(format!("cannot write {}: {}", path.display(), e.kind()))
        })?;
        report.written += 1;
        let record = record_of(&full, store::sha256_hex(text.as_bytes()), &core_of(&text));
        let key = target.key();
        let record_key = format!("{}/{number}", kind.folder());
        let state = self.store.repo(&key);
        let old = state.items.insert(record_key, record.clone());
        let rel = self.rel(&path);
        if why == Why::WroteBack {
            return Ok(());
        }
        let change = match (&old, why) {
            (_, Why::Restored) => "restored",
            (None, _) => "created",
            (Some(_), _) => "updated",
        };
        let fields = old
            .as_ref()
            .filter(|_| change == "updated")
            .map(|old| changed_fields(old, &record))
            .unwrap_or_default();
        let logged = self.store.change(&Change {
            at: store::rfc3339((self.clock)()),
            provider: target.provider.name.clone(),
            repo: target.repo.repo.clone(),
            kind: kind.word().to_owned(),
            number,
            path: rel.clone(),
            change: change.to_owned(),
            fields,
            updated_at: record.updated_at.clone(),
        });
        if let Err(why) = logged {
            report.errors.push(why);
        }
        if why == (Why::Pulled { notify: true }) && !target.repo.notify.is_empty() {
            let text = notice_text(&key, kind, number, old.as_ref(), &record, &rel);
            let change_key = format!("{rel}@{}", record.updated_at);
            for to in &target.repo.notify {
                self.store.state.outbox.push(PendingNotice {
                    to: to.clone(),
                    client_message_id: notify::notice_key(&change_key, to),
                    text: text.clone(),
                });
            }
        }
        Ok(())
    }

    /// Reads an item by number and writes its file.
    fn refresh_number(
        &mut self,
        target: &Target<'_>,
        number: u64,
        why: Why,
        report: &mut Report,
    ) -> Result<(), ApiError> {
        let item = target.forge.issue(&target.repo.repo, number)?;
        self.refresh(target, item, why, report)
    }

    /// Everything the forge changed since the repository's cursor.
    fn pull(&mut self, target: &Target<'_>, report: &mut Report) {
        let key = target.key();
        let state = self.store.repo(&key).clone();
        // One second back: a forge whose `since` is "after" still lists an item changed in the
        // cursor's own second. What was already written is skipped by its `updated_at`.
        let since = state
            .cursor
            .as_deref()
            .and_then(store::unix_of)
            .map(|at| store::rfc3339(at.saturating_sub(1)));
        let url = target.forge.list_url(&target.repo.repo, since.as_deref());
        let etag = state
            .etag
            .as_deref()
            .filter(|_| state.etag_url.as_deref() == Some(url.as_str()));
        let (items, etag) =
            match target
                .forge
                .list_changed(&target.repo.repo, since.as_deref(), etag)
            {
                Ok(Listing::Unchanged) => {
                    report.unchanged += 1;
                    return;
                }
                Ok(Listing::Items { items, etag }) => (items, etag),
                Err(why) => {
                    self.fail(report, target, "listing", &why);
                    return;
                }
            };
        let notify = state.imported;
        let mut newest = state.cursor.clone();
        let mut complete = true;
        let mut written = 0;
        for item in items {
            let newer = match newest.as_deref() {
                None => true,
                Some(top) => store::unix_of(&item.updated_at) > store::unix_of(top),
            };
            if newer {
                newest = Some(item.updated_at.clone());
            }
            if !target.mirrors(item.kind) {
                continue;
            }
            let path = self.item_path(target, item.kind, item.number);
            let record_key = format!("{}/{}", item.kind.folder(), item.number);
            let current = state
                .items
                .get(&record_key)
                .is_some_and(|r| r.updated_at == item.updated_at);
            if current && path.is_file() {
                continue;
            }
            let number = item.number;
            match self.refresh(target, item, Why::Pulled { notify }, report) {
                Ok(()) => {
                    written += 1;
                    if written % SAVE_EVERY == 0
                        && let Err(why) = self.store.save()
                    {
                        report.errors.push(why);
                    }
                }
                Err(why) => {
                    complete = false;
                    self.fail(report, target, &format!("item {number}"), &why);
                    if matches!(why, ApiError::RateLimited { .. }) {
                        break;
                    }
                }
            }
        }
        if written == 0 && complete {
            report.unchanged += 1;
        }
        // The cursor and ETag move only past a listing read to its end, so an item a failure skipped
        // is listed again next time.
        if complete {
            let state = self.store.repo(&key);
            state.cursor = newest;
            state.etag = etag;
            state.etag_url = Some(
                target.forge.list_url(
                    &target.repo.repo,
                    state
                        .cursor
                        .as_deref()
                        .and_then(store::unix_of)
                        .map(|at| store::rfc3339(at.saturating_sub(1)))
                        .as_deref(),
                ),
            );
            // The ETag belongs to the address it was read from; a moved cursor makes a new address.
            if state.etag_url.as_deref() != Some(url.as_str()) {
                state.etag = None;
                state.etag_url = None;
            }
            state.imported = true;
        }
    }

    /// Writes `<file>.error` with what went wrong.
    fn leave_error(&self, path: &Path, text: &str) {
        let body = format!("{}\n{text}\n", store::rfc3339((self.clock)()));
        if let Err(e) = store::write_atomic(&error_path(path), body.as_bytes()) {
            self.say(&format!(
                "cannot write {}.error: {}",
                path.display(),
                e.kind()
            ));
        }
    }

    fn clear_error(path: &Path) {
        let _ = std::fs::remove_file(error_path(path));
    }

    /// What agents wrote in the tree, sent where write-back is on and refused with an `.error` where
    /// it is off; and mirrored files that are missing or edited, written again from the forge.
    fn write_back(&mut self, target: &Target<'_>, report: &mut Report) {
        let dir = self.repo_dir(target);
        let key = target.key();
        let records: Vec<(String, ItemRecord)> = self
            .store
            .repo(&key)
            .items
            .iter()
            .map(|(k, r)| (k.clone(), r.clone()))
            .collect();
        for (record_key, record) in &records {
            let path = dir.join(format!("{record_key}.md"));
            let Some((folder, number)) = record_key.split_once('/') else {
                continue;
            };
            let Ok(number) = number.parse::<u64>() else {
                continue;
            };
            let Some(text) = read_text(&path) else {
                if let Err(why) = self.refresh_number(target, number, Why::Restored, report) {
                    self.fail(
                        report,
                        target,
                        &format!("restoring {folder}/{number}"),
                        &why,
                    );
                }
                continue;
            };
            if store::sha256_hex(text.as_bytes()) != record.sha256 {
                self.edited(target, &path, number, &text, record, report);
            }
        }
        let new_issues = dropped(&dir.join("issues").join("new"));
        let mut comment_dirs = BTreeSet::new();
        for folder in ["issues", "pulls"] {
            let Ok(entries) = std::fs::read_dir(dir.join(folder)) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(number) = name.strip_suffix(".comments")
                    && let Ok(number) = number.parse::<u64>()
                {
                    comment_dirs.insert((folder, number));
                }
            }
        }
        for path in new_issues {
            self.new_issue(target, &path, report);
        }
        for (folder, number) in comment_dirs {
            let new_dir = dir
                .join(folder)
                .join(format!("{number}.comments"))
                .join("new");
            for path in dropped(&new_dir) {
                self.new_comment(target, folder, number, &path, report);
            }
        }
    }

    fn refuse_when_off(&self, target: &Target<'_>, path: &Path) -> bool {
        if target.writes() {
            return false;
        }
        if !error_path(path).exists() {
            self.leave_error(
                path,
                &format!(
                    "Not sent: write-back is off for {}. It needs \"write\": true on the provider and on the repository.",
                    target.key()
                ),
            );
        }
        true
    }

    /// A write-back's ledger entry.
    fn entry(&self, op: &str, state: &str, target: &Target<'_>, path: &Path) -> LedgerEntry {
        LedgerEntry {
            op: op.to_owned(),
            state: state.to_owned(),
            at: store::rfc3339((self.clock)()),
            repo: target.key(),
            path: self.rel(path),
            number: None,
            comment: None,
            error: None,
        }
    }

    /// Records a failed write: in the ledger when retrying cannot help, and in `<file>.error`.
    fn write_failed(
        &mut self,
        target: &Target<'_>,
        op: &str,
        path: &Path,
        why: &ApiError,
        report: &mut Report,
    ) {
        let retry = why.transient();
        if !retry {
            let mut entry = self.entry(op, "failed", target, path);
            entry.error = Some(why.to_string());
            if let Err(e) = self.store.record(entry) {
                report.errors.push(e);
            }
        }
        self.leave_error(
            path,
            &format!(
                "Not sent: {why}.\n{}",
                if retry {
                    "It is tried again on the next pass."
                } else {
                    "It is not tried again until the file changes."
                }
            ),
        );
        self.fail(report, target, &format!("writing {}", self.rel(path)), why);
    }

    /// Logs a write-back in the change log.
    fn log_write(
        &self,
        target: &Target<'_>,
        kind: ItemKind,
        number: u64,
        change: &str,
        fields: Vec<String>,
        report: &mut Report,
    ) {
        let path = markdown::item_path(&target.provider.name, &target.repo.repo, kind, number);
        let logged = self.store.change(&Change {
            at: store::rfc3339((self.clock)()),
            provider: target.provider.name.clone(),
            repo: target.repo.repo.clone(),
            kind: kind.word().to_owned(),
            number,
            path,
            change: change.to_owned(),
            fields,
            updated_at: String::new(),
        });
        if let Err(why) = logged {
            report.errors.push(why);
        }
    }

    /// A file under `issues/new/`: opens the issue once, then replaces the file by the issue's own.
    fn new_issue(&mut self, target: &Target<'_>, path: &Path, report: &mut Report) {
        if self.refuse_when_off(target, path) {
            return;
        }
        let Some(text) = read_text(path) else {
            return;
        };
        let op = op_id(&target.key(), &self.rel(path), &text);
        let done = match self.store.ledger(&op).cloned() {
            Some(entry) if entry.state == "failed" && error_path(path).exists() => return,
            Some(entry) if entry.state == "done" => entry.number,
            Some(entry) if entry.state == "failed" => None,
            Some(pending) => {
                let since = store::rfc3339(
                    store::unix_of(&pending.at)
                        .unwrap_or(0)
                        .saturating_sub(MARKER_SLACK_SECS),
                );
                match target
                    .forge
                    .find_issue_with(&target.repo.repo, &marker(&op), &since)
                {
                    Ok(found) => found,
                    Err(why) => {
                        self.write_failed(target, &op, path, &why, report);
                        return;
                    }
                }
            }
            None => None,
        };
        let number = match done {
            Some(number) => number,
            None => {
                let issue = match markdown::new_issue(&text) {
                    Ok(issue) => issue,
                    Err(why) => {
                        self.write_failed(target, &op, path, &ApiError::Invalid(why), report);
                        return;
                    }
                };
                if self.store.ledger(&op).is_none_or(|e| e.state == "failed")
                    && let Err(why) = self.store.record(self.entry(&op, "pending", target, path))
                {
                    report.errors.push(why);
                    return;
                }
                let body = format!("{}\n\n{}", issue.body, marker(&op));
                match target.forge.create_issue(
                    &target.repo.repo,
                    &issue.title,
                    body.trim_start(),
                    &issue.labels,
                ) {
                    Ok(number) => number,
                    Err(why) => {
                        self.write_failed(target, &op, path, &why, report);
                        return;
                    }
                }
            }
        };
        if self.store.ledger(&op).is_none_or(|e| e.state != "done") {
            let mut entry = self.entry(&op, "done", target, path);
            entry.number = Some(number);
            if let Err(why) = self.store.record(entry) {
                report.errors.push(why);
                return;
            }
            report.sent += 1;
            self.log_write(
                target,
                ItemKind::Issue,
                number,
                "opened",
                Vec::new(),
                report,
            );
            self.say(&format!(
                "{}: opened issue {number} from {}",
                target.key(),
                self.rel(path)
            ));
        }
        match self.refresh_number(target, number, Why::WroteBack, report) {
            Ok(()) => {
                let _ = std::fs::remove_file(path);
                Self::clear_error(path);
            }
            Err(why) => self.fail(report, target, &format!("reading issue {number}"), &why),
        }
    }

    /// A file under `<folder>/<n>.comments/new/`: posts the comment once, then rewrites the item.
    fn new_comment(
        &mut self,
        target: &Target<'_>,
        folder: &str,
        number: u64,
        path: &Path,
        report: &mut Report,
    ) {
        if self.refuse_when_off(target, path) {
            return;
        }
        let Some(text) = read_text(path) else {
            return;
        };
        let known = self
            .store
            .repo(&target.key())
            .items
            .contains_key(&format!("{folder}/{number}"));
        let op = op_id(&target.key(), &self.rel(path), &text);
        if !known {
            if !error_path(path).exists() {
                self.leave_error(
                    path,
                    &format!("Not sent: {folder}/{number} is not in the mirror."),
                );
            }
            return;
        }
        let done = match self.store.ledger(&op).cloned() {
            Some(entry) if entry.state == "failed" && error_path(path).exists() => return,
            Some(entry) if entry.state == "done" => entry.comment,
            Some(entry) if entry.state == "failed" => None,
            Some(pending) => {
                let since = store::rfc3339(
                    store::unix_of(&pending.at)
                        .unwrap_or(0)
                        .saturating_sub(MARKER_SLACK_SECS),
                );
                match target.forge.find_comment_with(
                    &target.repo.repo,
                    number,
                    &marker(&op),
                    &since,
                ) {
                    Ok(found) => found,
                    Err(why) => {
                        self.write_failed(target, &op, path, &why, report);
                        return;
                    }
                }
            }
            None => None,
        };
        let comment = match done {
            Some(id) => id,
            None => {
                let body = match markdown::new_comment(&text) {
                    Ok(body) => body,
                    Err(why) => {
                        self.write_failed(target, &op, path, &ApiError::Invalid(why), report);
                        return;
                    }
                };
                if self.store.ledger(&op).is_none_or(|e| e.state == "failed")
                    && let Err(why) = self.store.record(self.entry(&op, "pending", target, path))
                {
                    report.errors.push(why);
                    return;
                }
                let body = format!("{body}\n\n{}", marker(&op));
                match target
                    .forge
                    .create_comment(&target.repo.repo, number, &body)
                {
                    Ok(id) => id,
                    Err(why) => {
                        self.write_failed(target, &op, path, &why, report);
                        return;
                    }
                }
            }
        };
        let kind = if folder == "pulls" {
            ItemKind::Pull
        } else {
            ItemKind::Issue
        };
        if self.store.ledger(&op).is_none_or(|e| e.state != "done") {
            let mut entry = self.entry(&op, "done", target, path);
            entry.number = Some(number);
            entry.comment = Some(comment);
            if let Err(why) = self.store.record(entry) {
                report.errors.push(why);
                return;
            }
            report.sent += 1;
            self.log_write(
                target,
                kind,
                number,
                "commented",
                vec![format!("comment {comment}")],
                report,
            );
            self.say(&format!(
                "{}: commented on {folder}/{number} from {}",
                target.key(),
                self.rel(path)
            ));
        }
        match self.refresh_number(target, number, Why::WroteBack, report) {
            Ok(()) => {
                let _ = std::fs::remove_file(path);
                Self::clear_error(path);
            }
            Err(why) => self.fail(report, target, &format!("reading {folder}/{number}"), &why),
        }
    }

    /// An item file that differs from what the sync wrote: its `state` and `labels` are sent where
    /// write-back is on; anything else is not written back, and the file is written again.
    fn edited(
        &mut self,
        target: &Target<'_>,
        path: &Path,
        number: u64,
        text: &str,
        record: &ItemRecord,
        report: &mut Report,
    ) {
        let other_edits = store::sha256_hex(core_of(text).as_bytes()) != record.core_sha256;
        if !target.writes() {
            self.leave_error(
                path,
                &format!(
                    "Not sent: write-back is off for {}. The file was written again from the forge.",
                    target.key()
                ),
            );
            if let Err(why) = self.refresh_number(target, number, Why::Restored, report) {
                self.fail(
                    report,
                    target,
                    &format!("restoring {}", self.rel(path)),
                    &why,
                );
            }
            return;
        }
        let document = match markdown::parse(text) {
            Ok(document) => document,
            Err(why) => {
                self.leave_error(path, &format!("Not sent: the front matter is not read: {why}. Fix it, or delete the file to have it written again."));
                return;
            }
        };
        let state = document
            .fields
            .get("state")
            .and_then(|v| v.text())
            .map(|s| s.trim().to_ascii_lowercase());
        let labels = match markdown::labels_of(&document) {
            Ok(labels) => labels,
            Err(why) => {
                self.leave_error(path, &format!("Not sent: {why}."));
                return;
            }
        };
        let state = state.filter(|s| *s != record.state);
        if let Some(s) = &state
            && s != "open"
            && s != "closed"
        {
            self.leave_error(
                path,
                &format!("Not sent: state is open or closed, not {s:?}."),
            );
            return;
        }
        let labels = labels.filter(|l| *l != record.labels);
        if state.is_none() && labels.is_none() {
            if other_edits {
                self.leave_error(
                    path,
                    "Not sent: only state and labels are written back from an item's file. The file was written again from the forge; post a comment under <n>.comments/new/ instead.",
                );
            }
            if let Err(why) = self.refresh_number(target, number, Why::Restored, report) {
                self.fail(
                    report,
                    target,
                    &format!("restoring {}", self.rel(path)),
                    &why,
                );
            }
            return;
        }
        let payload = format!(
            "state={};labels={}",
            state.as_deref().unwrap_or("-"),
            labels.as_ref().map_or("-".to_owned(), |l| l.join("\u{1f}"))
        );
        let op = op_id(&target.key(), &self.rel(path), &payload);
        let failed = self.store.ledger(&op).is_some_and(|e| e.state == "failed");
        if failed && error_path(path).exists() {
            return;
        }
        if (failed || self.store.ledger(&op).is_none())
            && let Err(why) = self.store.record(self.entry(&op, "pending", target, path))
        {
            report.errors.push(why);
            return;
        }
        // Setting a state or a label set is the same however often it is sent, so a pending edit is
        // simply sent again.
        if let Err(why) = target.forge.edit(
            &target.repo.repo,
            number,
            state.as_deref(),
            labels.as_deref(),
        ) {
            self.write_failed(target, &op, path, &why, report);
            return;
        }
        let mut entry = self.entry(&op, "done", target, path);
        entry.number = Some(number);
        if let Err(why) = self.store.record(entry) {
            report.errors.push(why);
            return;
        }
        report.sent += 1;
        let mut fields = Vec::new();
        if state.is_some() {
            fields.push("state".to_owned());
        }
        if labels.is_some() {
            fields.push("labels".to_owned());
        }
        let kind = if self.rel(path).contains("/pulls/") {
            ItemKind::Pull
        } else {
            ItemKind::Issue
        };
        self.log_write(target, kind, number, "edited", fields.clone(), report);
        self.say(&format!(
            "{}: set {} on {}",
            target.key(),
            fields.join(" and "),
            self.rel(path)
        ));
        match self.refresh_number(target, number, Why::WroteBack, report) {
            Ok(()) => {
                if other_edits {
                    self.leave_error(path, "Sent state and labels only: other edits to an item's file are not written back, and the file was written again from the forge.");
                } else {
                    Self::clear_error(path);
                }
            }
            Err(why) => self.fail(report, target, &format!("reading {}", self.rel(path)), &why),
        }
    }
}

fn empty_config() -> Config {
    Config {
        root: PathBuf::new(),
        interval_secs: 0,
        providers: Vec::new(),
        notices: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_core_of_a_file_leaves_out_state_and_labels_in_either_list_form() {
        let flow = "---\nnumber: 1\nstate: \"open\"\nlabels: [\"a\"]\ntitle: \"t\"\n---\n\nbody\n";
        let block =
            "---\nnumber: 1\nstate: closed\nlabels:\n  - a\n  - b\ntitle: \"t\"\n---\n\nbody\n";
        assert_eq!(core_of(flow), core_of(block));
        let retitled = flow.replace("title: \"t\"", "title: \"u\"");
        assert_ne!(core_of(flow), core_of(&retitled));
        let body = flow.replace("body", "other body");
        assert_ne!(core_of(flow), core_of(&body));
        // A body line that starts like a key is body, not front matter.
        assert_ne!(core_of(&flow.replace("body", "state: x")), core_of(flow));
    }

    #[test]
    fn a_notice_names_the_new_comment_its_author_and_the_file() {
        let old = ItemRecord {
            updated_at: "a".to_owned(),
            title: "Crash on start".to_owned(),
            state: "open".to_owned(),
            comments: 1,
            ..ItemRecord::default()
        };
        let new = ItemRecord {
            comments: 2,
            last_commenter: "lewis".to_owned(),
            state: "closed".to_owned(),
            ..old.clone()
        };
        let text = notice_text(
            "forge/a/b",
            ItemKind::Issue,
            4,
            Some(&old),
            &new,
            "forge/a/b/issues/4.md",
        );
        assert_eq!(
            text,
            "forge/a/b issue 4: 1 new comment, the latest by lewis; open to closed. \"Crash on start\". File forge/a/b/issues/4.md"
        );
    }
}
