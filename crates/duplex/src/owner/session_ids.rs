//! Read-only lookup by the IDs the broker and local provider records actually report.

use super::{Device, Done, Failure, rows, show};
use crate::config::profile_dir;
use crate::watch::sources::rollout;
use duplex_proto::claude_desktop::{self, Record};
use duplex_proto::ids::stored_id;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

pub(super) fn run(device: &Device, args: &[String], out: &mut dyn Write) -> Done {
    let (id, json) = match args {
        [id] => (id, false),
        [id, flag] if flag == "--json" => (id, true),
        _ => return Err(Failure::Usage),
    };
    if id.is_empty() || id.starts_with('-') {
        return Err(Failure::Usage);
    }
    let mut sessions = rows(device.get("/api/sessions")?);
    sessions.extend(rows(device.get("/api/sessions?idle=true")?));
    let home = profile_dir();
    let claude: Vec<_> = claude_data(&home)
        .iter()
        .flat_map(|data| claude_desktop::records(data))
        .collect();
    let codex = std::env::var_os("CODEX_HOME")
        .filter(|path| !path.is_empty())
        .map_or_else(|| home.join(".codex"), PathBuf::from);
    let result = lookup(&sessions, &claude, &codex, id)?;
    if json {
        show(out, &result);
    } else {
        for field in [
            "provider",
            "desktop_id",
            "transcript_id",
            "native_id",
            "binding_id",
        ] {
            let value = result[field].as_str().unwrap_or("unavailable");
            writeln!(out, "{field}\t{value}").map_err(|e| Failure::Said(e.to_string()))?;
        }
    }
    Ok(())
}

fn claude_data(home: &Path) -> Vec<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA")
            .map(|dir| claude_desktop::windows_data_dirs(Path::new(&dir)))
            .unwrap_or_default();
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    vec![config.join("Claude")]
}

fn lookup(
    sessions: &[Value],
    claude: &[Record],
    codex: &Path,
    query: &str,
) -> Result<Value, Failure> {
    let binding_query = stored_id(query);
    let mut found = BTreeSet::new();
    for row in sessions {
        let (Some(binding), Some(native), Some(provider)) = (
            row["id"].as_str(),
            row["native_id"].as_str(),
            row["provider"].as_str(),
        ) else {
            continue;
        };
        if row["active"] != true || !matches!(provider, "claude" | "codex") {
            continue;
        }
        let desktop_query = provider == "claude"
            && claude.iter().any(|record| {
                record.desktop_id.as_deref() == Some(query)
                    && record.cli_id.as_deref() == Some(native)
            });
        if binding == binding_query || native == query || desktop_query {
            found.insert((binding, native, provider));
        }
    }
    let (binding, native, provider) = match found.len() {
        0 => {
            return Err(Failure::Said(
                "no active Claude or Codex binding matches that ID".into(),
            ));
        }
        1 => found.pop_first().expect("one binding"),
        _ => {
            return Err(Failure::Said(
                "the ID matches more than one active binding".into(),
            ));
        }
    };
    let (desktop, transcript) = if provider == "claude" {
        let mut matches: BTreeSet<_> = claude
            .iter()
            .filter(|row| row.cli_id.as_deref() == Some(native))
            .filter_map(|row| row.desktop_id.as_deref())
            .collect();
        if matches.len() > 1 {
            return Err(Failure::Said(
                "more than one desktop record names this Claude transcript".into(),
            ));
        }
        let desktop = matches.pop_first();
        if desktop.is_some_and(|id| {
            claude.iter().any(|row| {
                row.desktop_id.as_deref() == Some(id)
                    && row.cli_id.as_deref().is_some_and(|cli| cli != native)
            })
        }) {
            return Err(Failure::Said(
                "the desktop ID links to more than one Claude transcript".into(),
            ));
        }
        // The Claude adapter registers its CLI session ID as native_id.
        (desktop, Some(native))
    } else {
        let desktop_origin = codex_desktop_origin(codex, native);
        (
            desktop_origin
                .filter(|is_desktop| *is_desktop)
                .map(|_| native),
            desktop_origin.map(|_| native),
        )
    };
    Ok(json!({
        "provider": provider,
        "desktop_id": desktop,
        "transcript_id": transcript,
        "native_id": native,
        "binding_id": binding,
    }))
}

/// Codex's rollout reader locates the thread. The first record, not the file name, verifies its
/// transcript ID and records whether the thread came from Codex Desktop.
fn codex_desktop_origin(codex: &Path, native: &str) -> Option<bool> {
    #[derive(Deserialize)]
    struct Meta {
        #[serde(rename = "type")]
        kind: String,
        payload: Metadata,
    }
    #[derive(Deserialize)]
    struct Metadata {
        id: String,
        originator: Option<String>,
    }
    let path = rollout(codex, native)?;
    if !path.symlink_metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut first = String::new();
    BufReader::new(File::open(path).ok()?)
        .take(2 * 1024 * 1024)
        .read_line(&mut first)
        .ok()?;
    let meta: Meta = serde_json::from_str(&first).ok()?;
    (meta.kind == "session_meta" && meta.payload.id == native)
        .then(|| meta.payload.originator.as_deref() == Some("Codex Desktop"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    const BINDING: &str = "00000000000000000000000000000001";
    const NATIVE: &str = "00000000-0000-0000-0000-000000000002";
    const LOCAL: &str = "local_00000000-0000-0000-0000-000000000003";

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let p = std::env::temp_dir().join(format!(
                "duplex-session-ids-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }

        fn write(&self, path: &str, value: Value) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("{value}\n")).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn binding(provider: &str) -> Value {
        json!({"id": BINDING, "native_id": NATIVE, "provider": provider, "active": true, "title": "Never an ID"})
    }

    #[test]
    fn the_claude_desktop_transcript_and_binding_resolve_the_same_identity() {
        let scratch = Scratch::new();
        scratch.write(
            &format!("claude-code-sessions/account/org/{LOCAL}.json"),
            json!({"sessionId": LOCAL, "cliSessionId": NATIVE, "model": "example"}),
        );
        let records: Vec<_> = claude_desktop::records(&scratch.0).collect();
        let expected = json!({
            "provider":"claude", "desktop_id": LOCAL, "transcript_id": NATIVE,
            "native_id": NATIVE, "binding_id": BINDING,
        });
        // Both broker listings can carry the same binding while it changes activity.
        let sessions = [binding("claude"), binding("claude")];
        for id in [
            BINDING,
            NATIVE,
            LOCAL,
            "00000000-0000-0000-0000-000000000001",
        ] {
            assert_eq!(
                lookup(&sessions, &records, &scratch.0, id).unwrap(),
                expected
            );
        }
        assert!(lookup(&sessions, &records, &scratch.0, "Never an ID").is_err());
        let unavailable = lookup(&sessions, &[], &scratch.0, NATIVE).unwrap();
        assert!(unavailable["desktop_id"].is_null());
        assert_eq!(unavailable["transcript_id"], NATIVE);
    }

    #[test]
    fn duplicate_desktop_links_and_duplicate_registered_ids_are_refused() {
        let scratch = Scratch::new();
        let desktop = |id: &str| Record {
            desktop_id: Some(id.to_owned()),
            cli_id: Some(NATIVE.to_owned()),
            model: None,
        };
        let records = [desktop(LOCAL), desktop("local_other")];
        let err = lookup(&[binding("claude")], &records, &scratch.0, NATIVE).unwrap_err();
        assert!(matches!(err, Failure::Said(e) if e.contains("more than one desktop record")));
        let mut another = desktop(LOCAL);
        another.cli_id = Some("00000000-0000-0000-0000-000000000006".into());
        let err = lookup(
            &[binding("claude")],
            &[desktop(LOCAL), another],
            &scratch.0,
            NATIVE,
        )
        .unwrap_err();
        assert!(matches!(err, Failure::Said(e) if e.contains("more than one Claude transcript")));
        let mut codex = binding("codex");
        codex["id"] = json!("00000000000000000000000000000004");
        let err = lookup(&[binding("claude"), codex], &[], &scratch.0, NATIVE).unwrap_err();
        assert!(matches!(err, Failure::Said(e) if e.contains("more than one active binding")));
        let mut retired = binding("claude");
        retired["active"] = json!(false);
        assert!(lookup(&[retired], &[], &scratch.0, BINDING).is_err());
    }

    #[test]
    fn a_codex_rollout_verifies_the_thread_and_desktop_origin() {
        let scratch = Scratch::new();
        let file = format!("sessions/2026/11/29/rollout-2026-11-29T01-00-00-{NATIVE}.jsonl");
        let metadata = |id: &str, originator: &str| json!({"type":"session_meta", "payload":{"id":id,"originator":originator}});
        let sessions = [binding("codex")];
        scratch.write(&file, metadata(NATIVE, "Codex Desktop"));
        let found = lookup(&sessions, &[], &scratch.0, BINDING).unwrap();
        assert_eq!(found["desktop_id"], NATIVE);
        assert_eq!(found["transcript_id"], NATIVE);
        assert_eq!(found["binding_id"], BINDING);
        scratch.write(&file, metadata(NATIVE, "codex_cli_rs"));
        let cli = lookup(&sessions, &[], &scratch.0, NATIVE).unwrap();
        assert!(cli["desktop_id"].is_null());
        assert_eq!(cli["transcript_id"], NATIVE);
        scratch.write(&file, metadata(BINDING, "Codex Desktop"));
        let mismatch = lookup(&sessions, &[], &scratch.0, NATIVE).unwrap();
        assert!(mismatch["desktop_id"].is_null());
        assert!(mismatch["transcript_id"].is_null());
        assert_eq!(mismatch["native_id"], NATIVE);
    }
}
