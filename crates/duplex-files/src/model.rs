//! Issues, pull requests and comments as both APIs give them. GitHub and Gitea name these fields the
//! same way, so one reading serves both.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Issue,
    Pull,
}

impl ItemKind {
    /// The item's folder in a repository's tree, and its kind in the change log.
    pub fn folder(self) -> &'static str {
        match self {
            Self::Issue => "issues",
            Self::Pull => "pulls",
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::Pull => "pull",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub number: u64,
    pub kind: ItemKind,
    pub title: String,
    pub body: String,
    pub state: String,
    pub labels: Vec<String>,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub url: String,
    pub comments: u64,
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").to_owned()
}

impl Item {
    /// An item from a list or an issue read; None for an answer without a number.
    pub fn from_json(value: &Value) -> Option<Self> {
        let number = value["number"].as_u64()?;
        let kind = if value["pull_request"].is_object() {
            ItemKind::Pull
        } else {
            ItemKind::Issue
        };
        let mut labels: Vec<String> = value["labels"]
            .as_array()
            .map(|all| {
                all.iter()
                    .filter_map(|l| l["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        labels.sort();
        Some(Self {
            number,
            kind,
            title: text(value, "title"),
            body: text(value, "body"),
            state: text(value, "state"),
            labels,
            author: value["user"]["login"].as_str().unwrap_or("").to_owned(),
            created_at: text(value, "created_at"),
            updated_at: text(value, "updated_at"),
            closed_at: value["closed_at"].as_str().map(str::to_owned),
            url: text(value, "html_url"),
            comments: value["comments"].as_u64().unwrap_or(0),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub id: u64,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub body: String,
}

impl Comment {
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            id: value["id"].as_u64()?,
            author: value["user"]["login"].as_str().unwrap_or("").to_owned(),
            created_at: text(value, "created_at"),
            updated_at: text(value, "updated_at"),
            body: text(value, "body"),
        })
    }
}

/// What a pull request adds to its issue: its branches, merge state and diff stat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PullInfo {
    pub draft: bool,
    pub merged: bool,
    pub head: String,
    pub base: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
}

impl PullInfo {
    pub fn from_json(value: &Value) -> Self {
        let num = |key: &str| value[key].as_u64().unwrap_or(0);
        Self {
            draft: value["draft"].as_bool().unwrap_or(false),
            merged: value["merged"].as_bool().unwrap_or(false),
            head: value["head"]["ref"].as_str().unwrap_or("").to_owned(),
            base: value["base"]["ref"].as_str().unwrap_or("").to_owned(),
            additions: num("additions"),
            deletions: num("deletions"),
            changed_files: num("changed_files"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    pub filename: String,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
}

impl FileChange {
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            filename: value["filename"].as_str()?.to_owned(),
            status: text(value, "status"),
            additions: value["additions"].as_u64().unwrap_or(0),
            deletions: value["deletions"].as_u64().unwrap_or(0),
        })
    }
}

/// An item with everything its file shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Full {
    pub item: Item,
    pub comments: Vec<Comment>,
    pub pull: Option<PullInfo>,
    pub files: Vec<FileChange>,
}
