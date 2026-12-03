//! The identity and model fields the Claude desktop app records for a CLI session.

use serde::Deserialize;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
pub struct Record {
    #[serde(rename = "sessionId")]
    pub desktop_id: Option<String>,
    #[serde(rename = "cliSessionId")]
    pub cli_id: Option<String>,
    pub model: Option<String>,
}

/// Ignore links so a session lookup stays within the desktop registry layout.
fn directories(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
}

/// The Claude Desktop package data directories on Windows.
pub fn windows_data_dirs(local_app_data: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<_> = directories(&local_app_data.join("Claude-Data"))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("claude_"))
        })
        .collect();
    dirs.sort();
    dirs
}

/// Read the desktop registry's account and organization directories. Missing or incomplete
/// files yield no identity information. No transcript content is opened by this reader.
pub fn records(data: &Path) -> impl Iterator<Item = Record> {
    let mut accounts: Vec<_> = directories(&data.join("claude-code-sessions")).collect();
    accounts.sort();
    accounts.into_iter().flat_map(|account| {
        let mut orgs: Vec<_> = directories(&account).collect();
        orgs.sort();
        orgs.into_iter().flat_map(|org| {
            fs::read_dir(org)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let name = entry.file_name();
                    let name = name.to_str()?;
                    if !name.starts_with("local_")
                        || !name.ends_with(".json")
                        || !entry.file_type().ok()?.is_file()
                    {
                        return None;
                    }
                    let file = File::open(entry.path()).ok()?;
                    let mut record: Record = serde_json::from_reader(BufReader::new(file)).ok()?;
                    if record.desktop_id.as_deref() != name.strip_suffix(".json") {
                        record.desktop_id = None;
                    }
                    Some(record)
                })
        })
    })
}
