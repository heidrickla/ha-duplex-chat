//! `spawn.json`: what the machine's owner lets a waker start here. Without the file the waker
//! takes no spawn request at all.

use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const RUNTIMES: &[&str] = &["claude", "codex"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    runtimes: Vec<String>,
    workspace_roots: Vec<PathBuf>,
    #[serde(default = "one")]
    max_concurrent: u32,
    #[serde(default = "ten")]
    max_per_day: u32,
    #[serde(default = "thirty")]
    idle_minutes: u64,
    #[serde(default = "four_hours")]
    lifetime_minutes: u64,
    #[serde(default)]
    claude_permission_mode: Option<String>,
    #[serde(default)]
    codex_sandbox: Option<String>,
    #[serde(default)]
    duplex: Option<PathBuf>,
}

fn one() -> u32 {
    1
}
fn ten() -> u32 {
    10
}
fn thirty() -> u64 {
    30
}
fn four_hours() -> u64 {
    240
}

/// The checked policy. Each workspace root is canonical: symlinks resolved, no `..`.
#[derive(Clone, Debug, PartialEq)]
pub struct Policy {
    pub runtimes: Vec<String>,
    pub roots: Vec<PathBuf>,
    pub max_concurrent: u32,
    pub max_per_day: u32,
    pub idle: Duration,
    pub lifetime: Duration,
    pub claude_permission_mode: Option<String>,
    pub codex_sandbox: String,
    pub duplex: Option<PathBuf>,
}

const PERMISSION_MODES: &[&str] = &["manual", "acceptEdits", "plan", "dontAsk", "auto"];
const SANDBOXES: &[&str] = &["read-only", "workspace-write"];

impl Policy {
    /// None when there is no file; an error names the problem, never a value it refused.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("cannot read {}: {}", path.display(), e.kind())),
        };
        let raw: Raw = serde_json::from_str(&text)
            .map_err(|e| format!("{} is not a spawn policy: {e}", path.display()))?;
        Self::from_raw(raw)
            .map(Some)
            .map_err(|why| format!("{}: {why}", path.display()))
    }

    fn from_raw(raw: Raw) -> Result<Self, String> {
        if let Some(bad) = raw
            .runtimes
            .iter()
            .find(|r| !RUNTIMES.contains(&r.as_str()))
        {
            return Err(format!("runtime {bad:?} is not claude or codex"));
        }
        if raw.max_concurrent == 0 || raw.max_concurrent > 16 {
            return Err("max_concurrent must be 1 to 16".to_owned());
        }
        if raw.idle_minutes == 0 || raw.lifetime_minutes == 0 {
            return Err("idle_minutes and lifetime_minutes must be at least 1".to_owned());
        }
        if let Some(mode) = &raw.claude_permission_mode
            && !PERMISSION_MODES.contains(&mode.as_str())
        {
            return Err(format!(
                "claude_permission_mode must be one of {}",
                PERMISSION_MODES.join(", ")
            ));
        }
        let codex_sandbox = raw
            .codex_sandbox
            .unwrap_or_else(|| "workspace-write".to_owned());
        if !SANDBOXES.contains(&codex_sandbox.as_str()) {
            return Err(format!(
                "codex_sandbox must be one of {}",
                SANDBOXES.join(", ")
            ));
        }
        if raw.duplex.as_ref().is_some_and(|p| !p.is_absolute()) {
            return Err("duplex must be an absolute path".to_owned());
        }
        let mut roots = Vec::new();
        for root in &raw.workspace_roots {
            if !root.is_absolute() {
                return Err(format!("workspace root {} is not absolute", root.display()));
            }
            let canonical = std::fs::canonicalize(root).map_err(|e| {
                format!(
                    "workspace root {} cannot be read: {}",
                    root.display(),
                    e.kind()
                )
            })?;
            roots.push(canonical);
        }
        Ok(Self {
            runtimes: raw.runtimes,
            roots,
            max_concurrent: raw.max_concurrent,
            max_per_day: raw.max_per_day,
            idle: Duration::from_secs(raw.idle_minutes * 60),
            lifetime: Duration::from_secs(raw.lifetime_minutes * 60),
            claude_permission_mode: raw.claude_permission_mode,
            codex_sandbox,
            duplex: raw.duplex,
        })
    }

    /// What the owner's panel shows of this policy.
    pub fn summary(&self) -> Value {
        json!({
            "runtimes": self.runtimes,
            "workspace_roots": self.roots.iter().map(|r| r.display().to_string()).collect::<Vec<_>>(),
            "max_concurrent": self.max_concurrent,
            "max_per_day": self.max_per_day,
            "idle_minutes": self.idle.as_secs() / 60,
            "lifetime_minutes": self.lifetime.as_secs() / 60,
        })
    }

    pub fn allows_runtime(&self, runtime: &str) -> Result<(), String> {
        if self.runtimes.iter().any(|r| r == runtime) {
            Ok(())
        } else {
            Err(format!(
                "this host's spawn policy does not allow {runtime} workers (allowed: {})",
                if self.runtimes.is_empty() {
                    "none".to_owned()
                } else {
                    self.runtimes.join(", ")
                }
            ))
        }
    }

    /// The workspace as an existing folder inside a root: canonicalized, so neither a
    /// symlink nor `..` reaches outside. The reason names the requested path only.
    pub fn workspace(&self, requested: &str) -> Result<PathBuf, String> {
        let path = Path::new(requested);
        if !path.is_absolute() {
            return Err(format!("workspace {requested} is not an absolute path"));
        }
        let canonical = std::fs::canonicalize(path)
            .map_err(|e| format!("workspace {requested} cannot be opened: {}", e.kind()))?;
        if !canonical.is_dir() {
            return Err(format!("workspace {requested} is not a folder"));
        }
        if self.roots.iter().any(|root| canonical.starts_with(root)) {
            Ok(canonical)
        } else {
            Err(format!(
                "workspace {requested} is outside this host's spawn policy's workspace roots"
            ))
        }
    }
}

/// The starts in the last day, kept in `spawn-starts.json` (UTC seconds), so the daily cap
/// holds across waker restarts.
pub struct DailyStarts {
    path: PathBuf,
}

const DAY: u64 = 24 * 3600;

impl DailyStarts {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
        }
    }

    fn read(&self, now: u64) -> Vec<u64> {
        let text = std::fs::read_to_string(&self.path).unwrap_or_default();
        let all: Vec<u64> = serde_json::from_str(&text).unwrap_or_default();
        all.into_iter()
            .filter(|t| *t + DAY > now && *t <= now)
            .collect()
    }

    pub fn count(&self, now: u64) -> usize {
        self.read(now).len()
    }

    pub fn record(&self, now: u64) -> Result<(), String> {
        let mut all = self.read(now);
        all.push(now);
        let text = serde_json::to_string(&all).map_err(|e| e.to_string())?;
        std::fs::write(&self.path, text)
            .map_err(|e| format!("cannot write {}: {}", self.path.display(), e.kind()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("duplex-policy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_policy_reads_its_defaults_and_refuses_what_it_cannot_honour() {
        let dir = temp("load");
        let file = dir.join("spawn.json");
        assert_eq!(Policy::load(&file).unwrap(), None);
        std::fs::write(
            &file,
            serde_json::to_string(&json!({"runtimes": ["claude"], "workspace_roots": [dir]}))
                .unwrap(),
        )
        .unwrap();
        let policy = Policy::load(&file).unwrap().unwrap();
        assert_eq!((policy.max_concurrent, policy.max_per_day), (1, 10));
        assert_eq!(policy.idle, Duration::from_secs(1800));
        assert_eq!(policy.codex_sandbox, "workspace-write");
        assert!(
            policy
                .allows_runtime("codex")
                .unwrap_err()
                .contains("allowed: claude")
        );
        for bad in [
            json!({"runtimes": ["opencode"], "workspace_roots": []}),
            json!({"runtimes": [], "workspace_roots": ["relative"]}),
            json!({"runtimes": [], "workspace_roots": [], "max_concurrent": 0}),
            json!({"runtimes": [], "workspace_roots": [], "claude_permission_mode": "bypassPermissions"}),
            json!({"runtimes": [], "workspace_roots": [], "surprise": 1}),
        ] {
            std::fs::write(&file, bad.to_string()).unwrap();
            assert!(Policy::load(&file).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_workspace_outside_the_roots_by_dotdot_or_symlink_is_refused() {
        let dir = temp("roots");
        let root = dir.join("root");
        let outside = dir.join("outside");
        std::fs::create_dir_all(root.join("project")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        let policy = Policy::from_raw(Raw {
            runtimes: vec!["claude".into()],
            workspace_roots: vec![root.clone()],
            max_concurrent: 1,
            max_per_day: 1,
            idle_minutes: 1,
            lifetime_minutes: 1,
            claude_permission_mode: None,
            codex_sandbox: None,
            duplex: None,
        })
        .unwrap();
        let inside = policy
            .workspace(root.join("project").to_str().unwrap())
            .unwrap();
        assert!(inside.ends_with("root/project"));
        for refused in [
            root.join("project/../../outside"),
            root.join("escape"),
            outside.clone(),
        ] {
            let why = policy.workspace(refused.to_str().unwrap()).unwrap_err();
            assert!(why.contains("outside"), "{why}");
        }
        assert!(
            policy
                .workspace("relative/path")
                .unwrap_err()
                .contains("not an absolute")
        );
        assert!(
            policy
                .workspace(root.join("missing").to_str().unwrap())
                .unwrap_err()
                .contains("cannot be opened")
        );
        let starts = DailyStarts::new(&dir.join("starts.json"));
        assert_eq!(starts.count(1_000_000), 0);
        starts.record(1_000_000).unwrap();
        starts.record(1_000_100).unwrap();
        assert_eq!(starts.count(1_000_200), 2);
        assert_eq!(starts.count(1_000_000 + DAY + 50), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
