//! Edits one MCP server entry in a program's JSON or TOML settings file and leaves the rest of
//! the file, byte for byte, as it was: unknown keys, order, layout and comments. A file that does
//! not parse, or is laid out in a way an edit cannot be proved on, is refused and left alone.

use serde::de::IgnoredAny;
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BOM: char = '\u{feff}';

// ---------------------------------------------------------------------------------------- files

/// The file's text, or None when there is no file.
pub fn read(path: &Path) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| format!("{} is not UTF-8 text", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{} cannot be read ({e})", path.display())),
    }
}

/// Replaces the file whole, through a file beside it, keeping its permissions; a new file, and
/// any file when `private`, is for its owner alone. A symbolic link stays one.
pub fn write(path: &Path, text: &str, private: bool) -> Result<(), String> {
    let put = || -> io::Result<()> {
        if let Some(dir) = path.parent() {
            create_dir(dir)?;
        }
        let target = target(path);
        let mut name = target.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{}.tmp", std::process::id()));
        let fresh = target.with_file_name(name);
        let _ = fs::remove_file(&fresh);
        let done = (|| {
            let mut file = owner_only(&fresh)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            drop(file);
            if !private && let Ok(meta) = fs::metadata(&target) {
                fs::set_permissions(&fresh, meta.permissions())?;
            }
            fs::rename(&fresh, &target)
        })();
        if done.is_err() {
            let _ = fs::remove_file(&fresh);
        }
        done
    };
    put().map_err(|e| format!("{} cannot be written ({e})", path.display()))
}

/// Deletes the file; a symbolic link to it stays.
pub fn remove(path: &Path) -> Result<(), String> {
    fs::remove_file(target(path)).map_err(|e| format!("{} cannot be deleted ({e})", path.display()))
}

/// The file itself where `path` is a symbolic link, also when that file is not there yet.
fn target(path: &Path) -> PathBuf {
    let mut at = path.to_path_buf();
    for _ in 0..8 {
        if let Ok(whole) = fs::canonicalize(&at) {
            return whole;
        }
        let Ok(next) = fs::read_link(&at) else {
            break;
        };
        at = at.parent().unwrap_or(Path::new("")).join(next);
    }
    at
}

/// Creates a folder and those above it; on Unix each new one is for its owner alone.
pub fn create_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// A new file only its owner reads. On Windows the profile folder it is in already sees to that.
fn owner_only(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// A copy beside the file, for its owner alone: settings hold keys.
pub fn back_up(path: &Path, text: &str) -> Result<(), String> {
    let now = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".before-duplex-{now}"));
    let copy = path.with_file_name(name);
    let _ = fs::remove_file(&copy); // one made in this same second
    owner_only(&copy)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|e| format!("{} cannot be copied ({e})", path.display()))
}

/// Claude Code's own lock on its settings file: a folder named after it, held while this lives.
/// One older than ten seconds is a leftover.
pub struct Lock(Option<PathBuf>);

impl Lock {
    pub fn hold(path: &Path) -> Result<Self, String> {
        const STALE: Duration = Duration::from_secs(10);
        let mut lock = target(path).into_os_string();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        for _ in 0..100 {
            match fs::create_dir(&lock) {
                Ok(()) => return Ok(Self(Some(lock))),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let old = fs::metadata(&lock)
                        .and_then(|m| m.modified())
                        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE));
                    if !(old && fs::remove_dir(&lock).is_ok()) {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                // No folder yet, so nothing else is writing there.
                Err(_) => return Ok(Self(None)),
            }
        }
        Err(format!(
            "{} is in use by a running Claude Code (delete {} if none is running)",
            path.display(),
            lock.display()
        ))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if let Some(lock) = &self.0 {
            let _ = fs::remove_dir(lock);
        }
    }
}

// ----------------------------------------------------------------------------------------- JSON

/// A JSON settings file: its text, and the same text with comments blanked out, so every
/// position in one is that position in the other.
struct Json<'a> {
    text: &'a str,
    plain: String,
}

/// One member of an object: its name, and where the name and the value stand.
struct Member {
    name: String,
    start: usize,
    value: usize,
    end: usize,
}

impl<'a> Json<'a> {
    /// `comments` is for a program that reads them (Gemini CLI): with one that does not, a file
    /// holding comments is broken, and is refused.
    fn parse(text: &'a str, comments: bool) -> Result<Self, String> {
        let mut plain = if comments {
            blank_comments(text)
        } else {
            text.to_owned()
        };
        if plain.starts_with(BOM) {
            plain.replace_range(..BOM.len_utf8(), "   ");
        }
        // IgnoredAny checks the grammar alone, so half a surrogate pair or a huge number is fine.
        serde_json::from_str::<IgnoredAny>(&plain)
            .map_err(|e| format!("is not valid JSON ({e})"))?;
        if !plain.trim_start().starts_with('{') {
            return Err("does not hold a JSON object".to_owned());
        }
        Ok(Self { text, plain })
    }

    fn space(&self, mut at: usize) -> usize {
        while matches!(self.plain.as_bytes()[at], b' ' | b'\t' | b'\r' | b'\n') {
            at += 1;
        }
        at
    }

    /// Past the value that starts at `at`.
    fn past(&self, mut at: usize) -> usize {
        let bytes = self.plain.as_bytes();
        let string = |mut at: usize| {
            at += 1;
            while bytes[at] != b'"' {
                at += if bytes[at] == b'\\' { 2 } else { 1 };
            }
            at + 1
        };
        match bytes[at] {
            b'"' => string(at),
            b'{' | b'[' => {
                let mut depth = 0;
                loop {
                    match bytes[at] {
                        b'"' => {
                            at = string(at);
                            continue;
                        }
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => depth -= 1,
                        _ => {}
                    }
                    at += 1;
                    if depth == 0 {
                        return at;
                    }
                }
            }
            _ => {
                while at < bytes.len()
                    && !matches!(bytes[at], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                {
                    at += 1;
                }
                at
            }
        }
    }

    /// The members of the object whose `{` is at `at`, and where its `}` is.
    fn members(&self, at: usize) -> (Vec<Member>, usize) {
        let bytes = self.plain.as_bytes();
        let mut found = Vec::new();
        let mut i = self.space(at + 1);
        while bytes[i] != b'}' {
            let stop = self.past(i);
            let raw = &self.plain[i..stop];
            let value = self.space(self.space(stop) + 1); // past the colon
            let end = self.past(value);
            found.push(Member {
                name: serde_json::from_str(raw).unwrap_or_else(|_| raw.to_owned()),
                start: i,
                value,
                end,
            });
            i = self.space(end);
            if bytes[i] == b',' {
                i = self.space(i + 1);
            }
        }
        (found, i)
    }

    /// Descends while the keys exist: the last object's `{`, and how many keys were found.
    fn find(&self, keys: &[&str]) -> Result<(usize, usize), String> {
        let mut at = self.space(0);
        for (depth, key) in keys.iter().enumerate() {
            let (members, _) = self.members(at);
            let mut same = members.iter().filter(|m| m.name == *key);
            let Some(member) = same.next() else {
                return Ok((at, depth));
            };
            if same.next().is_some() {
                return Err(format!("has \"{key}\" twice"));
            }
            if depth + 1 == keys.len() {
                return Ok((at, keys.len()));
            }
            if self.plain.as_bytes()[member.value] != b'{' {
                return Err(format!("has a \"{key}\" that is not an object"));
            }
            at = member.value;
        }
        Ok((at, 0))
    }

    /// The entry's own text, or None when it is not there.
    fn raw(&self, keys: &[&str]) -> Result<Option<&'a str>, String> {
        let (at, found) = self.find(keys)?;
        if found < keys.len() {
            return Ok(None);
        }
        Ok(self
            .members(at)
            .0
            .into_iter()
            .find(|m| m.name == keys[found - 1])
            .map(|m| &self.text[m.value..m.end]))
    }

    /// Where the text before `at` ends, white space left out.
    fn before(&self, at: usize) -> usize {
        self.text[..at].trim_end().len()
    }

    /// What everything but the entry at `keys` holds, for the check that an edit left it alone:
    /// each other member of each object on the way, as it is written. An object that holds
    /// nothing but the way to the entry counts as not there, since an edit adds or removes it.
    fn others(&self, keys: &[&str]) -> Vec<(usize, String, &'a str)> {
        let (mut at, mut all) = (self.space(0), Vec::new());
        for (depth, key) in keys.iter().enumerate() {
            let mut next = None;
            for m in self.members(at).0 {
                if m.name == *key {
                    next = Some(m.value);
                } else {
                    all.push((depth, m.name, &self.text[m.value..m.end]));
                }
            }
            match next {
                Some(value) if self.plain.as_bytes()[value] == b'{' => at = value,
                _ => break,
            }
        }
        all
    }
}

/// The text with each comment outside a string turned into as many spaces.
fn blank_comments(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], bytes.get(i + 1)) {
            (b'"', _) => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            (b'/', Some(b'/')) => {
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    bytes[i] = b' ';
                    i += 1;
                }
            }
            (b'/', Some(b'*')) => {
                let Some(length) = text.as_bytes()[i + 2..].windows(2).position(|w| w == b"*/")
                else {
                    break; // never closed: the slash stays and does not parse
                };
                for byte in &mut bytes[i..i + length + 4] {
                    if *byte != b'\n' && *byte != b'\r' {
                        *byte = b' ';
                    }
                }
                i += length + 4;
            }
            _ => i += 1,
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| text.to_owned())
}

fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The white space a line starts with when `at` is the first thing on it.
fn indent(text: &str, at: usize) -> Option<&str> {
    let line = text[..at].rfind('\n')? + 1;
    let lead = &text[line..at];
    lead.trim().is_empty().then_some(lead)
}

/// A JSON settings file named in errors, and whether its program reads comments in it.
#[derive(Clone, Copy)]
pub struct JsonFile<'a> {
    pub path: &'a Path,
    pub comments: bool,
}

impl JsonFile<'_> {
    fn say(&self, why: String) -> String {
        format!("{} {why}", self.path.display())
    }

    /// The entry's own text at `keys`, or None when it is not there.
    pub fn raw(&self, text: Option<&str>, keys: &[&str]) -> Result<Option<String>, String> {
        let Some(text) = text.filter(|t| !t.trim_start_matches(BOM).trim().is_empty()) else {
            return Ok(None);
        };
        Json::parse(text, self.comments)
            .and_then(|json| Ok(json.raw(keys)?.map(str::to_owned)))
            .map_err(|e| self.say(e))
    }

    /// The entry's value; an entry this cannot hold whole is an error, never a part of it.
    pub fn value(&self, text: Option<&str>, keys: &[&str]) -> Result<Option<Value>, String> {
        let raw = self.raw(text, keys)?;
        raw.map(|raw| {
            let plain = if self.comments {
                blank_comments(&raw)
            } else {
                raw
            };
            serde_json::from_str(&plain).map_err(|e| {
                self.say(format!(
                    "has a {} that cannot be read ({e})",
                    keys.join(".")
                ))
            })
        })
        .transpose()
    }

    /// The text with `value` at `keys`, in the file's own indentation.
    pub fn set(&self, text: Option<&str>, keys: &[&str], value: &Value) -> Result<String, String> {
        let text = text
            .filter(|t| !t.trim_start_matches(BOM).trim().is_empty())
            .unwrap_or("{}\n");
        let edit = || -> Result<String, String> {
            let json = Json::parse(text, self.comments)?;
            if let Some(raw) = json.raw(keys)?
                && serde_json::from_str::<Value>(raw).is_ok_and(|now| now == *value)
            {
                return Ok(text.to_owned());
            }
            let (at, found) = json.find(keys)?;
            let (members, close) = json.members(at);
            let eol = eol(text);
            let outer = indent(text, close).unwrap_or("");
            // None: the members stand on one line, and a new one joins them there.
            let lead = match members.first() {
                Some(first) => indent(text, first.start).map(str::to_owned),
                None => Some(format!("{outer}  ")),
            };
            let unit = lead
                .as_deref()
                .and_then(|l| l.strip_prefix(outer))
                .filter(|u| !u.is_empty())
                .unwrap_or("  ")
                .to_owned();
            let mut value = value.clone();
            for key in keys[(found + 1).min(keys.len())..].iter().rev() {
                value = Value::Object(Map::from_iter([((*key).to_owned(), value)]));
            }
            let written = match &lead {
                Some(lead) => pretty(&value, &unit)?.replace('\n', &format!("{eol}{lead}")),
                None => value.to_string(),
            };
            if found == keys.len() {
                let old = members
                    .iter()
                    .find(|m| m.name == keys[found - 1])
                    .ok_or("cannot be changed safely")?;
                return Ok(format!(
                    "{}{written}{}",
                    &text[..old.value],
                    &text[old.end..]
                ));
            }
            let member = format!("{}: {written}", Value::from(keys[found]));
            let lead = lead.map(|l| format!("{eol}{l}"));
            Ok(match members.last() {
                Some(last) => {
                    // After a comment that follows the last member, which stays with it.
                    let rest = last.end + text[last.end..close].trim_end().len();
                    format!(
                        "{},{}{}{member}{}",
                        &text[..last.end],
                        &text[last.end..rest],
                        lead.as_deref().unwrap_or(" "),
                        &text[rest..]
                    )
                }
                None => {
                    let kept = json.before(close); // a comment in the empty object
                    format!(
                        "{}{}{member}{eol}{outer}{}",
                        &text[..kept],
                        lead.as_deref().unwrap_or_default(),
                        &text[close..]
                    )
                }
            })
        };
        let after = edit().map_err(|e| self.say(e))?;
        let wrote = |now: &str| serde_json::from_str::<Value>(now).is_ok_and(|now| now == *value);
        self.proved(text, after, keys, |now| now.is_some_and(wrote))
    }

    /// The text without the entry at `keys`; `prune` also takes out the object that leaves empty.
    pub fn remove(&self, text: &str, keys: &[&str], prune: bool) -> Result<String, String> {
        let edit = |keys: &[&str]| -> Result<Option<String>, String> {
            let json = Json::parse(text, self.comments)?;
            let (at, found) = json.find(keys)?;
            if found < keys.len() {
                return Ok(None);
            }
            let (members, close) = json.members(at);
            let here = members
                .iter()
                .position(|m| m.name == keys[found - 1])
                .ok_or("cannot be changed safely")?;
            let comma = |from: usize| {
                json.plain[from..]
                    .find(',')
                    .map(|n| from + n)
                    .ok_or("cannot be changed safely")
            };
            let (start, end) = (json.before(members[here].start), members[here].end);
            Ok(Some(if members.len() == 1 {
                // A comment in the object ends its line before the brace.
                let gap = if start > at + 1 {
                    format!("{}{}", eol(text), indent(text, close).unwrap_or(""))
                } else {
                    String::new()
                };
                format!("{}{gap}{}", &text[..start], &text[close..])
            } else if here + 1 < members.len() {
                format!("{}{}", &text[..start], &text[comma(end)? + 1..])
            } else {
                let comma = comma(members[here - 1].end)?;
                format!(
                    "{}{}{}",
                    &text[..comma],
                    &text[(comma + 1).min(start)..start],
                    &text[end..]
                )
            }))
        };
        let alone = |keys: &[&str]| -> Result<bool, String> {
            let json = Json::parse(text, self.comments)?;
            let (at, found) = json.find(keys)?;
            Ok(found == keys.len() && json.members(at).0.len() == 1)
        };
        let whole = if prune && keys.len() > 1 && alone(keys).map_err(|e| self.say(e))? {
            &keys[..keys.len() - 1]
        } else {
            keys
        };
        match edit(whole).map_err(|e| self.say(e))? {
            Some(after) => self.proved(text, after, keys, |now| now.is_none()),
            None => Ok(text.to_owned()),
        }
    }

    /// The text with an earlier entry's text back in its place.
    pub fn restore(&self, text: &str, keys: &[&str], raw: &str) -> Result<String, String> {
        let after = Json::parse(text, self.comments)
            .and_then(|json| {
                let Some(now) = json.raw(keys)? else {
                    return Ok(text.to_owned());
                };
                let start = now.as_ptr() as usize - text.as_ptr() as usize;
                Ok(format!(
                    "{}{raw}{}",
                    &text[..start],
                    &text[start + now.len()..]
                ))
            })
            .map_err(|e| self.say(e))?;
        self.proved(text, after, keys, |now| now.is_none_or(|now| now == raw))
    }

    /// Whether the file holds nothing any more.
    pub fn is_empty(&self, text: &str) -> bool {
        Json::parse(text, false).is_ok_and(|json| json.members(json.space(0)).0.is_empty())
    }

    /// `after`, once it parses, holds the entry as wanted, and everything else as `text` had it.
    fn proved(
        &self,
        text: &str,
        after: String,
        keys: &[&str],
        entry: impl Fn(Option<&str>) -> bool,
    ) -> Result<String, String> {
        let safe = Json::parse(text, self.comments).is_ok_and(|was| {
            Json::parse(&after, self.comments).is_ok_and(|now| {
                was.others(keys) == now.others(keys) && now.raw(keys).is_ok_and(&entry)
            })
        });
        if safe {
            Ok(after)
        } else {
            Err(self.say("is laid out in a way this cannot change safely".to_owned()))
        }
    }
}

fn pretty(value: &Value, unit: &str) -> Result<String, String> {
    use serde::Serialize as _;
    let mut out = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(unit.as_bytes());
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut out, format,
        ))
        .map_err(|e| e.to_string())?;
    String::from_utf8(out).map_err(|e| e.to_string())
}

// ----------------------------------------------------------------------------------------- TOML

/// A TOML settings file, edited as text: the lines of one table are replaced and every other byte
/// stays. What each edit gives is parsed again and compared, so a file laid out in a way the edit
/// does not understand is refused.
#[derive(Clone, Copy)]
pub struct TomlFile<'a> {
    pub path: &'a Path,
}

/// A table header with the lines below it: the names after the wanted ones, and where it stands.
struct Span {
    below: Vec<String>,
    start: usize,
    end: usize,
}

fn toml_table(text: &str) -> Result<toml::Table, toml::de::Error> {
    text.trim_start_matches(BOM).parse()
}

/// The table at `keys` in the parsed settings.
fn at<'a>(doc: &'a toml::Table, keys: &[&str]) -> Option<&'a toml::Table> {
    keys.iter()
        .try_fold(doc, |table, key| table.get(*key)?.as_table())
}

/// The settings with `table` at `keys`, or with nothing there. Tables that hold nothing else than
/// the way to it count as not there.
fn with(mut doc: toml::Table, keys: &[&str], table: Option<toml::Table>) -> toml::Table {
    let Some((key, below)) = keys.split_first() else {
        return table.unwrap_or_default();
    };
    let inner = match doc.get(*key) {
        Some(toml::Value::Table(inner)) => inner.clone(),
        _ => toml::Table::new(),
    };
    let gone = table.is_none();
    let inner = with(inner, below, table);
    if gone && inner.is_empty() {
        doc.remove(*key);
    } else {
        doc.insert((*key).to_owned(), toml::Value::Table(inner));
    }
    doc
}

/// The names in a table header, or the names before the `=` of a setting.
fn names(statement: &str) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(mut table) = toml_table(statement.trim_start()) else {
        return found;
    };
    while let Some((name, value)) = table.into_iter().next() {
        found.push(name);
        table = match value {
            toml::Value::Table(inner) => inner,
            toml::Value::Array(mut list) => match list.pop() {
                Some(toml::Value::Table(inner)) => inner,
                _ => break,
            },
            _ => break,
        };
    }
    found
}

/// Where each line of `text` starts, and the end of the text.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    if starts.last() != Some(&text.len()) {
        starts.push(text.len());
    }
    starts
}

/// The table at `keys` and the ones inside it, wherever they stand. Blank lines and comments above
/// a table that is not one of them belong to that table.
fn spans(text: &str, keys: &[&str]) -> Vec<Span> {
    // What stands before a real header parses by itself; before a line inside a long string or a
    // list, it does not.
    let lines = line_starts(text);
    let headers: Vec<(usize, Vec<String>)> = lines
        .windows(2)
        .filter(|w| {
            text[w[0]..w[1]]
                .trim_start_matches([BOM, ' ', '\t'])
                .starts_with('[')
        })
        .filter(|w| toml_table(&text[..w[0]]).is_ok())
        .map(|w| (w[0], names(&text[w[0]..w[1]])))
        .collect();
    let ours =
        |names: &[String]| names.len() >= keys.len() && names.iter().zip(keys).all(|(a, b)| a == b);
    let mut found = Vec::new();
    for (i, (start, path)) in headers.iter().enumerate() {
        if !ours(path) {
            continue;
        }
        let next = headers.get(i + 1);
        let mut end = next.map_or(text.len(), |(at, _)| *at);
        if next.is_none_or(|(_, path)| !ours(path)) {
            let head = text[*start..end].find('\n').map_or(end, |n| start + n + 1);
            for line in text[head..end].split_inclusive('\n').rev() {
                if !line.trim().is_empty() && !line.trim_start().starts_with('#') {
                    break;
                }
                end -= line.len();
            }
        }
        found.push(Span {
            below: path[keys.len()..].to_vec(),
            start: *start,
            end,
        });
    }
    found
}

/// `text` without the spans `cut`, which are in order.
fn cut(text: &str, cut: &[(usize, usize)]) -> String {
    let (mut out, mut from) = (String::new(), 0);
    for (start, end) in cut {
        out.push_str(&text[from..*start]);
        from = *end;
    }
    out + &text[from..]
}

fn quoted(text: &str) -> String {
    // JSON's string is TOML's, but for the delete character.
    Value::from(text).to_string().replace('\u{7f}', "\\u007f")
}

impl TomlFile<'_> {
    fn load(&self, text: &str) -> Result<toml::Table, String> {
        toml_table(text).map_err(|e| {
            format!(
                "{} is not valid TOML ({})",
                self.path.display(),
                e.message()
            )
        })
    }

    fn refuse(&self, keys: &[&str]) -> String {
        let (path, name) = (self.path.display(), keys.join("."));
        format!(
            "{path} sets {name} in a way this cannot change safely; put it in a [{name}] table of its own or delete it, then run the command again"
        )
    }

    /// The words under `name` in the table at `keys`: a string is one.
    pub fn words(&self, text: &str, keys: &[&str], name: &str) -> Option<Vec<String>> {
        match at(&toml_table(text).ok()?, keys)?.get(name)? {
            toml::Value::String(word) => Some(vec![word.clone()]),
            toml::Value::Array(list) => {
                list.iter().map(|v| v.as_str().map(str::to_owned)).collect()
            }
            _ => None,
        }
    }

    /// The text of the table at `keys` and those inside it, or None when there is none.
    pub fn raw(&self, text: Option<&str>, keys: &[&str]) -> Result<Option<String>, String> {
        let text = text.unwrap_or_default();
        if at(&self.load(text)?, keys).is_none() {
            return Ok(None);
        }
        let raw: String = spans(text, keys)
            .iter()
            .map(|s| &text[s.start..s.end])
            .collect();
        if raw.is_empty() {
            return Err(self.refuse(keys));
        }
        Ok(Some(raw))
    }

    /// The text with `command` and `args` in the table at `keys` and the settings in `drop` out of
    /// it. The table's other settings stay; a table that is not there goes at the end.
    pub fn set(
        &self,
        text: Option<&str>,
        keys: &[&str],
        command: &str,
        args: &[&str],
        drop: &[&str],
    ) -> Result<String, String> {
        let text = text.unwrap_or_default();
        let before = self.load(text)?;
        let mut want = at(&before, keys).cloned().unwrap_or_default();
        want.retain(|name, _| drop.iter().all(|gone| name != *gone));
        want.insert("command".to_owned(), command.into());
        want.insert(
            "args".to_owned(),
            toml::Value::Array(args.iter().map(|a| (*a).into()).collect()),
        );
        if at(&before, keys) == Some(&want) {
            return Ok(text.to_owned());
        }
        let eol = eol(text);
        let list: Vec<String> = args.iter().map(|a| quoted(a)).collect();
        let lines = format!(
            "command = {}{eol}args = [{}]{eol}",
            quoted(command),
            list.join(", ")
        );
        let ours = |name: &str| name == "command" || name == "args" || drop.contains(&name);
        let tables = spans(text, keys);
        let after = if let Some(own) = tables.iter().find(|t| t.below.is_empty()) {
            let head = text[own.start..own.end]
                .find('\n')
                .map_or(own.end, |n| own.start + n + 1);
            let mut gone: Vec<(usize, usize)> = tables
                .iter()
                .filter(|t| t.below.first().is_some_and(|name| ours(name)))
                .map(|t| (t.start, t.end))
                .collect();
            // Each setting of the table: the lines up to where they parse by themselves.
            let mut from = head;
            for end in line_starts(&text[head..own.end]) {
                let statement = &text[from..head + end];
                if statement.is_empty() || toml_table(statement).is_err() {
                    continue;
                }
                if names(statement).first().is_some_and(|name| ours(name)) {
                    gone.push((from, head + end));
                }
                from = head + end;
            }
            gone.sort_unstable();
            let gap = if text[..head].ends_with('\n') {
                ""
            } else {
                eol
            };
            let above: Vec<_> = gone.iter().copied().filter(|g| g.1 <= head).collect();
            let below: Vec<_> = gone
                .iter()
                .filter(|g| g.0 >= head)
                .map(|g| (g.0 - head, g.1 - head))
                .collect();
            format!(
                "{}{gap}{lines}{}",
                cut(&text[..head], &above),
                cut(&text[head..], &below)
            )
        } else {
            format!("{text}{}[{}]{eol}{lines}", gap(text), keys.join("."))
        };
        self.proved(after, &with(before, keys, Some(want)), keys)
    }

    /// The text with the table's earlier text back in its place, or without the table and the gap
    /// `set` put above it when `raw` is None.
    pub fn undo(
        &self,
        text: &str,
        keys: &[&str],
        raw: Option<&str>,
        gap: &str,
    ) -> Result<String, String> {
        let before = self.load(text)?;
        let tables: Vec<(usize, usize)> =
            spans(text, keys).iter().map(|t| (t.start, t.end)).collect();
        let Some(&(start, end)) = tables.first() else {
            return if at(&before, keys).is_none() {
                Ok(text.to_owned())
            } else {
                Err(self.refuse(keys))
            };
        };
        let earlier = match raw {
            Some(raw) => at(&self.load(raw)?, keys).cloned(),
            None => None,
        };
        let after = if let Some(raw) = raw {
            let rest: Vec<_> = tables[1..].iter().map(|t| (t.0 - end, t.1 - end)).collect();
            format!("{}{raw}{}", &text[..start], cut(&text[end..], &rest))
        } else {
            let last = tables[tables.len() - 1].1 == text.len();
            // What follows still needs a line of its own.
            let gap = if last { gap } else { eol(text) };
            let above = match text[..start].strip_suffix(gap) {
                Some(above) if last || above.is_empty() || above.ends_with('\n') => above.len(),
                _ => start,
            };
            let mut all = vec![(above, end)];
            all.extend(&tables[1..]);
            cut(text, &all)
        };
        self.proved(after, &with(before, keys, earlier), keys)
    }

    fn proved(&self, after: String, want: &toml::Table, keys: &[&str]) -> Result<String, String> {
        // Tables left empty on the way to the entry are no difference.
        let plain = |doc: toml::Table| {
            let own = at(&doc, keys).cloned();
            with(doc, keys, own)
        };
        match toml_table(&after) {
            Ok(now) if plain(now.clone()) == plain(want.clone()) => Ok(after),
            _ => Err(self.refuse(keys)),
        }
    }
}

/// What `TomlFile::set` puts between the text and a new table: a blank line.
pub fn gap(text: &str) -> &'static str {
    let eol = eol(text);
    if text.trim_start_matches(BOM).trim().is_empty() {
        ""
    } else if text.ends_with('\n') {
        eol
    } else if eol == "\n" {
        "\n\n"
    } else {
        "\r\n\r\n"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEYS: [&str; 2] = ["mcpServers", "duplex"];

    fn strict() -> JsonFile<'static> {
        JsonFile {
            path: Path::new("s.json"),
            comments: false,
        }
    }

    fn entry() -> Value {
        json!({"command": "/opt/duplex", "args": ["mcp"]})
    }

    /// Adds the entry, takes it out again, and gives back the text with it.
    fn round(file: JsonFile, text: &str, prune: bool) -> String {
        let with = file.set(Some(text), &KEYS, &entry()).unwrap();
        assert_eq!(
            file.set(Some(&with), &KEYS, &entry()).unwrap(),
            with,
            "twice"
        );
        assert_eq!(file.remove(&with, &KEYS, prune).unwrap(), text);
        with
    }

    #[test]
    fn an_entry_goes_in_and_out_of_json_and_no_other_byte_moves() {
        let claude = "{\n\t\"numStartups\": 123456789012345678901234567890,\n\t\"tip\": \"half \\ud83d pair\",\n\t\"mcpServers\": {\n\t\t\"docs\": {\"type\":\"http\",  \"url\":\"https://x/{y}\"}\n\t},\n\t\"projects\": { \"/a\\\"b\": [ ] }\n}";
        let with = round(strict(), claude, false);
        assert!(
            with.contains("},\n\t\t\"duplex\": {\n\t\t\t\"command\": \"/opt/duplex\","),
            "{with}"
        );
        round(strict(), &claude.replace('\n', "\r\n"), false);
        let with = round(strict(), &format!("{BOM}{{\"a\": 1, \"b\": [1,2]}}"), true);
        assert!(
            with.ends_with(
                r#""b": [1,2], "mcpServers": {"duplex":{"command":"/opt/duplex","args":["mcp"]}}}"#
            ),
            "{with}"
        );
        round(strict(), "{}\n", true);
        round(strict(), "{\n  \"mcpServers\": {}\n}\n", false);
        assert_eq!(
            strict().set(None, &KEYS, &entry()).unwrap(),
            strict().set(Some(" \n"), &KEYS, &entry()).unwrap()
        );
    }

    #[test]
    fn comments_stay_where_the_program_reads_them_and_are_refused_where_it_does_not() {
        let gemini = JsonFile {
            path: Path::new("g.json"),
            comments: true,
        };
        let text = "// mine\n{\n  \"theme\": \"x\", // \"quoted\", {\n  \"mcpServers\": {\n    \"a\": {\"u\": \"http://h\"} /* last, one */ // é\n  } // end\n}\n";
        let with = round(gemini, text, false);
        assert!(
            with.contains("{\"u\": \"http://h\"}, /* last, one */ // é\n    \"duplex\": {"),
            "{with}"
        );
        round(gemini, "{\n  // nothing yet\n}\n", true);
        for (bad, why) in [
            (text, "is not valid JSON"),
            ("{\"a\": 1,}", "is not valid JSON"),
            ("{\"a\": ", "is not valid JSON"),
            ("[1]", "does not hold a JSON object"),
            ("{\"mcpServers\": [1]}", "not an object"),
            ("{\"mcpServers\": {}, \"mcpServers\": {}}", "twice"),
        ] {
            let err = strict().set(Some(bad), &KEYS, &entry()).unwrap_err();
            assert!(
                err.starts_with("s.json ") && err.contains(why),
                "{bad}: {err}"
            );
        }
        assert!(gemini.set(Some("{} /* open"), &KEYS, &entry()).is_err());
    }

    #[test]
    fn an_earlier_entry_comes_back_and_one_in_the_middle_leaves_its_neighbours() {
        let text = "{\"mcpServers\": {\n  \"a\": 1,\n  \"duplex\": { \"command\" : \"old\" },\n  \"b\": 2\n}}";
        let was = strict().raw(Some(text), &KEYS).unwrap().unwrap();
        let with = strict().set(Some(text), &KEYS, &entry()).unwrap();
        assert_eq!(strict().restore(&with, &KEYS, &was).unwrap(), text);
        assert_eq!(
            strict().remove(text, &KEYS, true).unwrap(),
            "{\"mcpServers\": {\n  \"a\": 1,\n  \"b\": 2\n}}"
        );
        assert_eq!(
            strict()
                .remove("{\"mcpServers\": {\"duplex\": 1, \"b\": 2}}", &KEYS, true)
                .unwrap(),
            "{\"mcpServers\": { \"b\": 2}}"
        );
    }

    const CODEX: &str = "# mine\nmodel = \"gpt-6\"   # the good one\n\n[mcp_servers.docs]\nurl = \"https://x\"\n\n# the screen\n[tui]\ntheme = \"\"\"\n[mcp_servers.duplex]\n\"\"\"\n\n[[hooks.Stop]]\nmatcher = \"x\"\n";
    const TABLE: [&str; 2] = ["mcp_servers", "duplex"];

    fn file() -> TomlFile<'static> {
        TomlFile {
            path: Path::new("c.toml"),
        }
    }

    fn set(text: &str) -> Result<String, String> {
        file().set(
            Some(text),
            &TABLE,
            "/opt/duplex",
            &["mcp"],
            &["url", "http_headers"],
        )
    }

    /// Adds the server, takes it out again, and gives back the text with it.
    fn toml_round(text: &str) -> String {
        let with = set(text).unwrap();
        assert_eq!(
            file().words(&with, &TABLE, "args").unwrap(),
            ["mcp"],
            "{with}"
        );
        assert_eq!(set(&with).unwrap(), with, "twice");
        let was = file().raw(Some(text), &TABLE).unwrap();
        assert_eq!(
            file()
                .undo(&with, &TABLE, was.as_deref(), gap(text))
                .unwrap(),
            text
        );
        with
    }

    #[test]
    fn a_toml_table_goes_in_and_out_and_no_other_byte_moves() {
        for text in [
            CODEX,
            &CODEX.replace('\n', "\r\n"),
            &CODEX.replacen('\n', "\r\n", 3),
            &format!("{BOM}{CODEX}"),
            "",
            "model = \"x\"",
            "model = \"x\"\r\n[tui]\r\na = 1",
            "tui.a = 1\nx = 2\ntui.b = 3\n",
            "[mcp_servers]\ndocs = { url = \"https://x\" }\n",
            "[mcp_servers]\n",
            "a = [\n[1],\n[2],\n]\n# end\n\n",
        ] {
            toml_round(text);
        }
    }

    #[test]
    fn an_earlier_toml_entry_keeps_its_other_settings_and_comes_back() {
        let with = toml_round(
            "[mcp_servers.duplex]\n# mine\ncommand = 'C:\\old\\duplex.exe' # old\nargs = [\n  \"mcp\", # one\n]\nstartup_timeout_sec = 30\n\n[mcp_servers.duplex.env]\nA = \"é\"\n\n[tui]\n",
        );
        assert!(
            with.contains("startup_timeout_sec = 30\n\n[mcp_servers.duplex.env]\nA"),
            "{with}"
        );
        assert!(with.contains("# mine") && !with.contains("old"), "{with}");
        let with = toml_round(
            "[mcp_servers.duplex.http_headers] # h\nA = \"b\"\n\n[mcp_servers.duplex]\nurl = \"https://x\" # u\nenabled = true",
        );
        assert!(
            !with.contains("http") && with.contains("enabled = true"),
            "{with}"
        );
        let with = toml_round("[mcp_servers.duplex]\nhttp_headers.A = \"b\"\nurl = \"u\"\n");
        assert!(!with.contains("http_headers"), "{with}");
        toml_round("[mcp_servers.duplex]");
    }

    #[test]
    fn what_was_added_to_a_toml_file_since_stays() {
        let text = "model = \"x\"";
        let with = set(text).unwrap() + "\n# mine\n[tui]\na = 1\n";
        assert_eq!(
            file().undo(&with, &TABLE, None, gap(text)).unwrap(),
            "model = \"x\"\n\n# mine\n[tui]\na = 1\n"
        );
        assert_eq!(file().undo(text, &TABLE, None, "").unwrap(), text);
    }

    #[test]
    fn a_toml_file_it_cannot_be_sure_of_is_refused() {
        for bad in [
            "a = ",
            "mcp_servers = 3\n",
            "mcp_servers = { duplex = { command = \"x\" } }\n",
            "[mcp_servers]\nduplex.command = \"x\"\n",
            "a = 1\na = 2\n",
        ] {
            let err = set(bad).unwrap_err();
            assert!(err.starts_with("c.toml "), "{err}");
        }
    }
}
