//! An item as a Markdown file with YAML front matter, and the front matter read back from a file an
//! agent edited or wrote. Strings are written as JSON strings, which YAML reads as double-quoted
//! scalars, and lists as JSON arrays, which YAML reads as flow sequences. The reader takes that form
//! and the common hand-written ones (plain and single-quoted scalars, block lists) and refuses
//! anything else, so an edit is never guessed at.

use crate::model::{Full, ItemKind};
use std::collections::BTreeMap;

/// What a provider's tree says about an item beyond the API's fields.
pub struct Context<'a> {
    pub provider: &'a str,
    pub repo: &'a str,
    /// Whether the item's front matter changes are written back.
    pub write: bool,
}

fn quoted(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

/// The file for an item.
pub fn render(full: &Full, context: &Context<'_>) -> String {
    let item = &full.item;
    let mut out = String::from("---\n");
    let mut field = |key: &str, value: String| {
        out.push_str(key);
        out.push_str(": ");
        out.push_str(&value);
        out.push('\n');
    };
    field("provider", quoted(context.provider));
    field("repo", quoted(context.repo));
    field("kind", item.kind.word().to_owned());
    field("number", item.number.to_string());
    field("title", quoted(&item.title));
    field("state", quoted(&item.state));
    field("labels", serde_json::json!(item.labels).to_string());
    field("author", quoted(&item.author));
    field("created_at", quoted(&item.created_at));
    field("updated_at", quoted(&item.updated_at));
    field(
        "closed_at",
        item.closed_at.as_deref().map_or("null".to_owned(), quoted),
    );
    field("url", quoted(&item.url));
    field("comments", item.comments.to_string());
    if let Some(pull) = &full.pull {
        field("draft", pull.draft.to_string());
        field("merged", pull.merged.to_string());
        field("head", quoted(&pull.head));
        field("base", quoted(&pull.base));
        field("additions", pull.additions.to_string());
        field("deletions", pull.deletions.to_string());
        field("changed_files", pull.changed_files.to_string());
    }
    field("write", context.write.to_string());
    out.push_str("---\n\n# ");
    out.push_str(item.title.trim());
    out.push_str("\n\n");
    let body = item.body.replace("\r\n", "\n");
    if body.trim().is_empty() {
        out.push_str("_No description._\n");
    } else {
        out.push_str(body.trim_end());
        out.push('\n');
    }
    if let Some(pull) = &full.pull {
        out.push_str(&format!(
            "\n## Files changed\n\n{} {}, +{} -{}\n",
            pull.changed_files,
            if pull.changed_files == 1 {
                "file"
            } else {
                "files"
            },
            pull.additions,
            pull.deletions
        ));
        if !full.files.is_empty() {
            out.push_str("\n| File | Status | + | - |\n|---|---|---|---|\n");
            for file in &full.files {
                out.push_str(&format!(
                    "| `{}` | {} | {} | {} |\n",
                    file.filename.replace('|', "\\|").replace('`', "'"),
                    file.status,
                    file.additions,
                    file.deletions
                ));
            }
            if (full.files.len() as u64) < pull.changed_files {
                out.push_str(&format!(
                    "\nThe first {} of {} files are listed.\n",
                    full.files.len(),
                    pull.changed_files
                ));
            }
        }
    }
    if !full.comments.is_empty() {
        out.push_str("\n## Comments\n");
        for comment in &full.comments {
            out.push_str(&format!(
                "\n### {}, {} (comment {})\n\n",
                comment.author, comment.created_at, comment.id
            ));
            let body = comment.body.replace("\r\n", "\n");
            out.push_str(body.trim_end());
            out.push('\n');
        }
    }
    out
}

/// A front matter value as the reader takes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Text(String),
    List(Vec<String>),
}

impl Value {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }
}

/// A file split into its front matter (empty when it has none) and the text after it.
pub struct Document {
    pub fields: BTreeMap<String, Value>,
    pub body: String,
}

fn scalar(raw: &str, line: usize) -> Result<String, String> {
    let raw = raw.trim();
    if raw.starts_with('"') {
        return serde_json::from_str::<String>(raw)
            .map_err(|_| format!("line {line}: a double-quoted value this reader cannot take"));
    }
    if let Some(inner) = raw.strip_prefix('\'') {
        let inner = inner
            .strip_suffix('\'')
            .ok_or_else(|| format!("line {line}: an unclosed single-quoted value"))?;
        return Ok(inner.replace("''", "'"));
    }
    // A plain scalar: a comment after ` #` is not part of it.
    let plain = raw.split(" #").next().unwrap_or("").trim();
    if plain.starts_with(['[', '{', '&', '*', '!', '|', '>', '%', '@', '`']) {
        return Err(format!(
            "line {line}: a value form this reader does not take"
        ));
    }
    Ok(plain.to_owned())
}

fn flow_list(raw: &str, line: usize) -> Result<Vec<String>, String> {
    if let Ok(list) = serde_json::from_str::<Vec<String>>(raw) {
        return Ok(list);
    }
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .ok_or_else(|| format!("line {line}: an unclosed list"))?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    inner.split(',').map(|part| scalar(part, line)).collect()
}

/// Splits and reads a file. Line breaks may be `\r\n`.
pub fn parse(text: &str) -> Result<Document, String> {
    let text = text.replace("\r\n", "\n");
    let Some(rest) = text.strip_prefix("---\n") else {
        return Ok(Document {
            fields: BTreeMap::new(),
            body: text,
        });
    };
    let (head, body) = match rest.find("\n---\n") {
        Some(at) => (&rest[..at], &rest[at + 5..]),
        None if rest.ends_with("\n---") => (&rest[..rest.len() - 4], ""),
        None if rest.starts_with("---\n") => ("", &rest[4..]),
        None => return Err("the front matter has no closing ---".to_owned()),
    };
    let mut fields = BTreeMap::new();
    let mut open_list: Option<String> = None;
    for (index, raw) in head.lines().enumerate() {
        let line = index + 2;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(item) =
            trimmed
                .strip_prefix("- ")
                .or(if trimmed == "-" { Some("") } else { None })
        {
            let key = open_list
                .as_ref()
                .ok_or_else(|| format!("line {line}: a list entry under no key"))?;
            if let Some(Value::List(list)) = fields.get_mut(key) {
                list.push(scalar(item, line)?);
            }
            continue;
        }
        if raw.starts_with([' ', '\t']) {
            return Err(format!("line {line}: nested values are not read"));
        }
        let (key, value) = raw
            .split_once(':')
            .ok_or_else(|| format!("line {line}: not key: value"))?;
        let key = key.trim().to_owned();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!("line {line}: a key this reader does not take"));
        }
        let value = value.trim();
        open_list = None;
        let parsed = if value.is_empty() {
            open_list = Some(key.clone());
            Value::List(Vec::new())
        } else if value.starts_with('[') {
            Value::List(flow_list(value, line)?)
        } else if matches!(value, "null" | "~") {
            Value::Null
        } else {
            Value::Text(scalar(value, line)?)
        };
        if fields.insert(key.clone(), parsed).is_some() {
            return Err(format!("line {line}: {key} is given twice"));
        }
    }
    Ok(Document {
        fields,
        body: body.to_owned(),
    })
}

/// A new issue from a file under `issues/new/`: `title` from the front matter, else the first
/// line's `# heading`; `labels` from the front matter; the rest is the body.
pub struct NewIssue {
    pub title: String,
    pub labels: Vec<String>,
    pub body: String,
}

pub fn new_issue(text: &str) -> Result<NewIssue, String> {
    let document = parse(text)?;
    let mut body = document.body.trim_start_matches('\n').to_owned();
    let mut title = match document.fields.get("title") {
        Some(Value::Text(title)) => title.trim().to_owned(),
        Some(_) => return Err("title is a single line of text".to_owned()),
        None => String::new(),
    };
    if title.is_empty()
        && let Some(first) = body.lines().next()
        && let Some(heading) = first.strip_prefix("# ")
    {
        title = heading.trim().to_owned();
        body = body[first.len()..].trim_start_matches('\n').to_owned();
    }
    if title.is_empty() {
        return Err(
            "a new issue needs a title: a title field or a first line # heading".to_owned(),
        );
    }
    let labels = labels_of(&document)?.unwrap_or_default();
    for key in document.fields.keys() {
        if !matches!(key.as_str(), "title" | "labels") {
            return Err(format!("a new issue takes title and labels, not {key}"));
        }
    }
    Ok(NewIssue {
        title,
        labels,
        body: body.trim_end().to_owned(),
    })
}

/// A comment from a file under `<n>.comments/new/`: the text after any front matter.
pub fn new_comment(text: &str) -> Result<String, String> {
    let document = parse(text)?;
    let body = document.body.trim().to_owned();
    if body.is_empty() {
        return Err("the comment is empty".to_owned());
    }
    Ok(body)
}

/// `labels` as a sorted list without repeats; None when the field is absent.
pub fn labels_of(document: &Document) -> Result<Option<Vec<String>>, String> {
    match document.fields.get("labels") {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(Vec::new())),
        Some(Value::List(list)) => {
            let mut labels: Vec<String> = list
                .iter()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect();
            labels.sort();
            labels.dedup();
            Ok(Some(labels))
        }
        Some(Value::Text(_)) => Err("labels is a list, such as [\"bug\"]".to_owned()),
    }
}

/// The folder an item kind's files are in, for the changes log.
pub fn item_path(provider: &str, repo: &str, kind: ItemKind, number: u64) -> String {
    format!("{provider}/{repo}/{}/{number}.md", kind.folder())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Comment, FileChange, Item, PullInfo};

    fn full() -> Full {
        Full {
            item: Item {
                number: 7,
                kind: ItemKind::Pull,
                title: "Fix \"quotes\": and colons".to_owned(),
                body: "Body line\r\nsecond".to_owned(),
                state: "open".to_owned(),
                labels: vec!["bug".to_owned(), "needs: review".to_owned()],
                author: "dependabot[bot]".to_owned(),
                created_at: "2026-12-01T00:00:00Z".to_owned(),
                updated_at: "2026-12-02T00:00:00Z".to_owned(),
                closed_at: None,
                url: "https://example/a/b/pull/7".to_owned(),
                comments: 1,
            },
            comments: vec![Comment {
                id: 99,
                author: "lewis".to_owned(),
                created_at: "2026-12-01T01:00:00Z".to_owned(),
                updated_at: "2026-12-01T01:00:00Z".to_owned(),
                body: "Looks good".to_owned(),
            }],
            pull: Some(PullInfo {
                draft: false,
                merged: false,
                head: "fix/q".to_owned(),
                base: "main".to_owned(),
                additions: 3,
                deletions: 1,
                changed_files: 2,
            }),
            files: vec![FileChange {
                filename: "src/a|b.rs".to_owned(),
                status: "modified".to_owned(),
                additions: 3,
                deletions: 1,
            }],
        }
    }

    #[test]
    fn a_rendered_file_reads_back_its_own_front_matter() {
        let text = render(
            &full(),
            &Context {
                provider: "github",
                repo: "a/b",
                write: false,
            },
        );
        let document = parse(&text).unwrap();
        assert_eq!(
            document.fields["title"].text(),
            Some("Fix \"quotes\": and colons")
        );
        assert_eq!(document.fields["state"].text(), Some("open"));
        assert_eq!(
            labels_of(&document).unwrap(),
            Some(vec!["bug".to_owned(), "needs: review".to_owned()])
        );
        assert_eq!(document.fields["closed_at"], Value::Null);
        assert_eq!(document.fields["number"].text(), Some("7"));
        assert!(text.contains("\n# Fix \"quotes\": and colons\n\nBody line\nsecond\n"));
        assert!(text.contains("| `src/a\\|b.rs` | modified | 3 | 1 |"));
        assert!(text.contains("The first 1 of 2 files are listed."));
        assert!(text.contains("### lewis, 2026-12-01T01:00:00Z (comment 99)\n\nLooks good\n"));
    }

    #[test]
    fn hand_written_front_matter_forms_are_read_and_others_refused() {
        let document = parse(
            "---\r\nstate: closed # done\r\nlabels:\r\n  - bug\r\n  - 'won''t fix'\r\ntitle: 'x'\r\n---\r\nbody",
        )
        .unwrap();
        assert_eq!(document.fields["state"].text(), Some("closed"));
        assert_eq!(
            labels_of(&document).unwrap(),
            Some(vec!["bug".to_owned(), "won't fix".to_owned()])
        );
        assert_eq!(document.body, "body");
        let flow = parse("---\nlabels: [bug, \"ui\", 'x']\n---\n").unwrap();
        assert_eq!(
            labels_of(&flow).unwrap(),
            Some(vec!["bug".to_owned(), "ui".to_owned(), "x".to_owned()])
        );
        for bad in [
            "---\nstate: open\n",
            "---\nstate: |\n  open\n---\n",
            "---\nmeta:\n  nested: 1\n---\n",
            "---\nstate: open\nstate: closed\n---\n",
            "---\nlabels: [a\n---\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_new_issue_takes_its_title_from_front_matter_or_its_heading() {
        let issue =
            new_issue("---\ntitle: Broken build\nlabels: [ci]\n---\n\nIt fails.\n").unwrap();
        assert_eq!(issue.title, "Broken build");
        assert_eq!(issue.labels, ["ci"]);
        assert_eq!(issue.body, "It fails.");
        let issue = new_issue("# From the heading\n\nText\n").unwrap();
        assert_eq!(issue.title, "From the heading");
        assert_eq!(issue.body, "Text");
        assert!(new_issue("no title here").is_err());
        assert!(new_issue("---\ntitle: x\nstate: closed\n---\n").is_err());
        assert_eq!(new_comment("---\n---\n  Thanks  \n").unwrap(), "Thanks");
        assert!(new_comment("  \n").is_err());
    }
}
