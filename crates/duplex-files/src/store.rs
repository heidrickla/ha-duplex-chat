//! What the sync keeps between runs, under `<root>/.duplex-files/`: `state.json` (each repository's
//! cursor and ETag, each item's last written form, notices not yet posted) and `ledger.jsonl` (each
//! write-back, appended once before it is sent and once when it is done). `<root>/.changes.jsonl`
//! lists what changed when. Files are replaced by a write to a temporary name and a rename, so a
//! reader never sees half a file.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const STATE_DIR: &str = ".duplex-files";
pub const CHANGES: &str = ".changes.jsonl";

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A Unix time as RFC 3339 in UTC.
pub fn rfc3339(secs: u64) -> String {
    i64::try_from(secs)
        .ok()
        .and_then(|s| jiff::Timestamp::from_second(s).ok())
        .map_or_else(|| secs.to_string(), |t| t.to_string())
}

/// An RFC 3339 time (any offset) as a Unix time.
pub fn unix_of(text: &str) -> Option<u64> {
    let at: jiff::Timestamp = text.parse().ok()?;
    u64::try_from(at.as_second()).ok()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Writes `path` whole: a temporary file beside it, then a rename over it.
pub fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(".duplex-tmp");
    let temp = PathBuf::from(temp);
    {
        let mut file = File::create(&temp)?;
        file.write_all(content)?;
        file.sync_all()?;
    }
    std::fs::rename(&temp, path)
}

fn append_line(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut line = serde_json::to_string(value).map_err(std::io::Error::other)?;
    line.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(line.as_bytes())?;
    file.sync_data()
}

/// An item's file as it was last written, to tell an agent's edit from the sync's own.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemRecord {
    pub updated_at: String,
    pub sha256: String,
    /// The hash of the file without its `state` and `labels` lines, to tell which parts were edited.
    #[serde(default)]
    pub core_sha256: String,
    pub title: String,
    pub state: String,
    pub labels: Vec<String>,
    pub comments: u64,
    /// The newest comment's author, for a notice that names who commented.
    #[serde(default)]
    pub last_commenter: String,
    #[serde(default)]
    pub merged: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RepoState {
    /// The newest `updated_at` of a listing read to its end.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The ETag of the listing's first page and the address it was for.
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub etag_url: Option<String>,
    /// Set once the first listing was read to its end; changes before it send no notices.
    #[serde(default)]
    pub imported: bool,
    /// By `issues/<n>` or `pulls/<n>`.
    #[serde(default)]
    pub items: BTreeMap<String, ItemRecord>,
}

/// A notice not yet accepted by the broker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingNotice {
    /// A broker binding id or a session title, as the config names it.
    pub to: String,
    pub client_message_id: String,
    pub text: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub repos: BTreeMap<String, RepoState>,
    #[serde(default)]
    pub outbox: Vec<PendingNotice>,
}

/// One write-back's entries in the ledger: `pending` before the request, then `done` or `failed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub op: String,
    pub state: String,
    pub at: String,
    pub repo: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One line of `.changes.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub at: String,
    pub provider: String,
    pub repo: String,
    pub kind: String,
    pub number: u64,
    pub path: String,
    /// `created`, `updated`, `restored`, `opened`, `commented` or `edited`.
    pub change: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}

pub struct Store {
    root: PathBuf,
    pub state: State,
    ledger: BTreeMap<String, LedgerEntry>,
    // Held for the store's life: a second sync on the same root is refused.
    _lock: File,
}

impl Store {
    /// Opens the tree at `root`, taking its lock.
    pub fn open(root: &Path) -> Result<Self, String> {
        let dir = root.join(STATE_DIR);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("cannot make {}: {}", dir.display(), e.kind()))?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))
            .map_err(|e| format!("cannot open the lock in {}: {}", dir.display(), e.kind()))?;
        lock.try_lock()
            .map_err(|_| format!("another duplex files sync holds {}", root.display()))?;
        let state = match std::fs::read_to_string(dir.join("state.json")) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|e| format!("{}: {e}", dir.join("state.json").display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(format!("cannot read the state: {}", e.kind())),
        };
        let mut ledger = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(dir.join("ledger.jsonl")) {
            // A line cut short by a crash is skipped; every entry before it stands.
            for entry in text
                .lines()
                .filter_map(|line| serde_json::from_str::<LedgerEntry>(line).ok())
            {
                ledger.insert(entry.op.clone(), entry);
            }
        }
        Ok(Self {
            root: root.to_owned(),
            state,
            ledger,
            _lock: lock,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn save(&self) -> Result<(), String> {
        let path = self.root.join(STATE_DIR).join("state.json");
        let text = serde_json::to_vec_pretty(&self.state).map_err(|e| e.to_string())?;
        write_atomic(&path, &text).map_err(|e| format!("cannot write the state: {}", e.kind()))
    }

    /// The last ledger entry of a write-back.
    pub fn ledger(&self, op: &str) -> Option<&LedgerEntry> {
        self.ledger.get(op)
    }

    /// Appends an entry; it is on disk before this returns.
    pub fn record(&mut self, entry: LedgerEntry) -> Result<(), String> {
        append_line(&self.root.join(STATE_DIR).join("ledger.jsonl"), &entry)
            .map_err(|e| format!("cannot write the ledger: {}", e.kind()))?;
        self.ledger.insert(entry.op.clone(), entry);
        Ok(())
    }

    pub fn change(&self, change: &Change) -> Result<(), String> {
        append_line(&self.root.join(CHANGES), change)
            .map_err(|e| format!("cannot write {CHANGES}: {}", e.kind()))
    }

    pub fn repo(&mut self, key: &str) -> &mut RepoState {
        self.state.repos.entry(key.to_owned()).or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("duplex-files-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_second_store_on_the_same_root_is_refused_while_the_first_is_open() {
        let dir = scratch("lock");
        let first = Store::open(&dir).unwrap();
        let Err(why) = Store::open(&dir) else {
            panic!("the lock is held");
        };
        assert!(why.contains("another duplex files sync"), "{why}");
        drop(first);
        assert!(Store::open(&dir).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_ledger_keeps_each_ops_last_entry_and_skips_a_cut_line() {
        let dir = scratch("ledger");
        {
            let mut store = Store::open(&dir).unwrap();
            for state in ["pending", "done"] {
                store
                    .record(LedgerEntry {
                        op: "op1".to_owned(),
                        state: state.to_owned(),
                        at: rfc3339(0),
                        repo: "a/b".to_owned(),
                        path: "issues/new/x.md".to_owned(),
                        number: Some(4),
                        comment: None,
                        error: None,
                    })
                    .unwrap();
            }
        }
        let path = dir.join(STATE_DIR).join("ledger.jsonl");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str("{\"op\": \"op2\", \"sta");
        std::fs::write(&path, text).unwrap();
        let store = Store::open(&dir).unwrap();
        assert_eq!(store.ledger("op1").unwrap().state, "done");
        assert!(store.ledger("op2").is_none());
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn times_go_both_ways_in_utc() {
        assert_eq!(rfc3339(1_796_000_000), "2026-11-30T00:53:20Z");
        assert_eq!(unix_of("2026-11-30T01:53:20+01:00"), Some(1_796_000_000));
        assert_eq!(unix_of("not a time"), None);
    }
}
