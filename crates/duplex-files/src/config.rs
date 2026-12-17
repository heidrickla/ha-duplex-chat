//! The `duplex files` configuration: where the tree is, which providers and repositories it mirrors,
//! whether each may be written back to, who hears of changes, and where each token is read from.
//! A token is never in the file itself: a provider names a file or an environment variable.

use serde::Deserialize;
use std::fmt;
use std::path::{Path, PathBuf};

/// The shortest polling interval, so a misconfigured loop cannot hammer a forge.
pub const MIN_INTERVAL_SECS: u64 = 10;
const DEFAULT_INTERVAL_SECS: u64 = 60;
pub const GITHUB_API: &str = "https://api.github.com";

/// A credential. Its value is only read through `expose`, and a debug print shows its length.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<secret, {} characters>", self.0.chars().count())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Github,
    /// Gitea and Forgejo share the `/api/v1` API this uses.
    #[serde(alias = "forgejo")]
    Gitea,
}

/// Where a token is read from: a file (its first line, trimmed) or an environment variable.
#[derive(Clone, Debug, Default)]
pub struct TokenSource {
    pub token_file: Option<PathBuf>,
    pub token_env: Option<String>,
}

impl TokenSource {
    fn is_set(&self) -> bool {
        self.token_file.is_some() || self.token_env.is_some()
    }

    fn check(&self, owner: &str) -> Result<(), String> {
        if self.token_file.is_some() && self.token_env.is_some() {
            return Err(format!("{owner}: name token_file or token_env, not both"));
        }
        if let Some(name) = &self.token_env
            && !is_env_name(name)
        {
            // The value is not repeated: a token pasted here would otherwise reach the log.
            return Err(format!(
                "{owner}: token_env must be an upper-case variable name ([A-Z_][A-Z0-9_]*, at most 64 characters)"
            ));
        }
        Ok(())
    }

    /// The token, or None when no source is named. The error names the source, never a value.
    pub fn read(&self, owner: &str) -> Result<Option<Secret>, String> {
        let value = if let Some(path) = &self.token_file {
            let text = std::fs::read_to_string(path).map_err(|e| {
                format!(
                    "{owner}: cannot read token_file {}: {}",
                    path.display(),
                    e.kind()
                )
            })?;
            text.lines().next().unwrap_or("").trim().to_owned()
        } else if let Some(name) = &self.token_env {
            std::env::var(name)
                .map_err(|_| format!("{owner}: the variable {name} (token_env) is not set"))?
                .trim()
                .to_owned()
        } else {
            return Ok(None);
        };
        if value.is_empty() {
            return Err(format!("{owner}: the token is empty"));
        }
        if value.chars().any(|c| c.is_control() || c == ' ') {
            return Err(format!(
                "{owner}: the token holds a space or control character"
            ));
        }
        Ok(Some(Secret::new(value)))
    }
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    /// `owner/name`.
    pub repo: String,
    /// Write-back for this repository; it also needs the provider's `write`.
    #[serde(default)]
    pub write: bool,
    #[serde(default = "yes")]
    pub issues: bool,
    #[serde(default = "yes")]
    pub pulls: bool,
    /// Sessions (a broker binding id or a session title) that get a notice when an item changes.
    #[serde(default)]
    pub notify: Vec<String>,
}

fn yes() -> bool {
    true
}

impl RepoConfig {
    pub fn owner(&self) -> &str {
        self.repo.split_once('/').map_or("", |(owner, _)| owner)
    }

    pub fn name(&self) -> &str {
        self.repo.split_once('/').map_or("", |(_, name)| name)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// The provider's folder under the root, and its name in notices and the change log.
    pub name: String,
    pub kind: Kind,
    /// GitHub's API root (default `https://api.github.com`), or a forge's own origin, such as
    /// `http://forge.lan:3000`, to which `/api/v1` is added.
    #[serde(default)]
    pub api_url: Option<String>,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub token_env: Option<String>,
    /// Write-back for this provider; each repository also needs its own `write`.
    #[serde(default)]
    pub write: bool,
    pub repos: Vec<RepoConfig>,
}

impl ProviderConfig {
    /// The API root requests are made under, without a trailing slash.
    pub fn api_root(&self) -> String {
        let url = self
            .api_url
            .as_deref()
            .unwrap_or(GITHUB_API)
            .trim_end_matches('/');
        match self.kind {
            Kind::Github => url.to_owned(),
            Kind::Gitea if url.ends_with("/api/v1") => url.to_owned(),
            Kind::Gitea => format!("{url}/api/v1"),
        }
    }

    pub fn writes(&self, repo: &RepoConfig) -> bool {
        self.write && repo.write
    }

    pub fn token(&self) -> TokenSource {
        TokenSource {
            token_file: self.token_file.clone(),
            token_env: self.token_env.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoticesConfig {
    pub broker_url: String,
    /// The service's name in the broker's `services` option.
    pub service: String,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub token_env: Option<String>,
}

impl NoticesConfig {
    pub fn token(&self) -> TokenSource {
        TokenSource {
            token_file: self.token_file.clone(),
            token_env: self.token_env.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The tree's root; a relative path is taken from the config file's folder.
    pub root: PathBuf,
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub notices: Option<NoticesConfig>,
}

fn default_interval() -> u64 {
    DEFAULT_INTERVAL_SECS
}

/// A name that is one plain path segment: no separator, no `.` or `..`, nothing Windows refuses.
fn is_segment(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text != "."
        && text != ".."
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !text.ends_with('.')
}

fn is_provider_name(text: &str) -> bool {
    let mut chars = text.chars();
    text.len() <= 40
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl Config {
    /// Reads and checks the file. An error names the problem and where, never a value from the file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e.kind()))?;
        let mut config: Self = serde_json::from_str(&text).map_err(|e| {
            let what = e.to_string();
            // Only the field-name errors are repeated: a type error would quote the value.
            let why = if what.starts_with("unknown field") || what.starts_with("missing field") {
                what.split(" at line ").next().unwrap_or("").to_owned()
            } else {
                "a value is not of the expected kind".to_owned()
            };
            format!(
                "{}: line {}, column {}: {why}",
                path.display(),
                e.line(),
                e.column()
            )
        })?;
        if config.root.is_relative() {
            let base = path.parent().unwrap_or(Path::new("."));
            config.root = base.join(&config.root);
        }
        config
            .check()
            .map_err(|why| format!("{}: {why}", path.display()))?;
        Ok(config)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.interval_secs < MIN_INTERVAL_SECS {
            return Err(format!("interval_secs is at least {MIN_INTERVAL_SECS}"));
        }
        if self.providers.is_empty() {
            return Err("providers lists none".to_owned());
        }
        let mut names = Vec::new();
        for provider in &self.providers {
            let who = format!("provider {:?}", provider.name);
            if !is_provider_name(&provider.name) {
                return Err(format!(
                    "{who}: a name is lower-case letters, digits and hyphens, at most 40"
                ));
            }
            if names.contains(&provider.name.as_str()) {
                return Err(format!("{who} is listed twice"));
            }
            names.push(&provider.name);
            provider.token().check(&who)?;
            match (&provider.kind, &provider.api_url) {
                (Kind::Gitea, None) => {
                    return Err(format!("{who}: a gitea provider needs api_url"));
                }
                (_, Some(url)) if !(url.starts_with("http://") || url.starts_with("https://")) => {
                    return Err(format!("{who}: api_url is an http:// or https:// address"));
                }
                _ => {}
            }
            if provider.repos.is_empty() {
                return Err(format!("{who}: repos lists none"));
            }
            let mut repos = Vec::new();
            for repo in &provider.repos {
                let ok = repo.repo.split('/').count() == 2
                    && is_segment(repo.owner())
                    && is_segment(repo.name());
                if !ok {
                    return Err(format!("{who}: repo {:?} is not owner/name", repo.repo));
                }
                let key = repo.repo.to_ascii_lowercase();
                if repos.contains(&key) {
                    return Err(format!("{who}: repo {:?} is listed twice", repo.repo));
                }
                repos.push(key);
                if provider.writes(repo) && !provider.token().is_set() {
                    return Err(format!(
                        "{who}: repo {:?} is written back to, which needs token_file or token_env",
                        repo.repo
                    ));
                }
                if !repo.issues && !repo.pulls {
                    return Err(format!(
                        "{who}: repo {:?} mirrors neither issues nor pulls",
                        repo.repo
                    ));
                }
                if repo
                    .notify
                    .iter()
                    .any(|s| s.trim().is_empty() || s.len() > 200)
                {
                    return Err(format!(
                        "{who}: repo {:?}: a notify entry is a session id or title, 1 to 200 characters",
                        repo.repo
                    ));
                }
                if !repo.notify.is_empty() && self.notices.is_none() {
                    return Err(format!(
                        "{who}: repo {:?} names sessions to notify, which needs the notices section",
                        repo.repo
                    ));
                }
            }
        }
        if let Some(notices) = &self.notices {
            if !notices.broker_url.starts_with("http://") {
                return Err("notices: broker_url is an http:// address".to_owned());
            }
            if !is_provider_name(&notices.service) {
                return Err(
                    "notices: service is the broker's service name (lower-case letters, digits, hyphens)"
                        .to_owned(),
                );
            }
            notices.token().check("notices")?;
            if !notices.token().is_set() {
                return Err("notices: name token_file or token_env".to_owned());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Config, String> {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("duplex-files-config-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("files.json");
        std::fs::write(&path, text).unwrap();
        let loaded = Config::load(&path);
        std::fs::remove_dir_all(&dir).unwrap();
        loaded
    }

    #[test]
    fn a_token_in_the_config_is_refused_and_never_repeated() {
        // Built at run time so no token-shaped literal sits in the source.
        let fake = format!("ghp_{}", "x".repeat(36));
        let why = parse(&format!(
            r#"{{"root": "t", "providers": [{{"name": "github", "kind": "github", "token": "{fake}", "repos": [{{"repo": "a/b"}}]}}]}}"#
        ))
        .unwrap_err();
        assert!(why.contains("unknown field `token`"), "{why}");
        assert!(!why.contains("ghp_"), "{why}");
        let why = parse(&format!(
            r#"{{"root": "t", "providers": [{{"name": "github", "kind": "github", "token_env": "{fake}", "repos": [{{"repo": "a/b"}}]}}]}}"#
        ))
        .unwrap_err();
        assert!(why.contains("token_env must be"), "{why}");
        assert!(!why.contains("ghp_"), "{why}");
        let why = parse(&format!(
            r#"{{"root": "t", "interval_secs": "{fake}", "providers": []}}"#
        ))
        .unwrap_err();
        assert!(!why.contains("ghp_"), "{why}");
    }

    #[test]
    fn write_back_is_off_unless_the_provider_and_the_repo_both_turn_it_on() {
        let config = parse(
            r#"{"root": "t", "providers": [{"name": "forge", "kind": "forgejo", "api_url": "http://forge:3000/", "token_env": "FORGE_TOKEN", "write": true,
                "repos": [{"repo": "a/b", "write": true}, {"repo": "a/c"}]},
               {"name": "github", "kind": "github", "repos": [{"repo": "a/b", "write": true}]}]}"#,
        )
        .unwrap();
        let forge = &config.providers[0];
        assert!(forge.writes(&forge.repos[0]));
        assert!(!forge.writes(&forge.repos[1]));
        let github = &config.providers[1];
        assert!(!github.writes(&github.repos[0]));
        assert_eq!(forge.api_root(), "http://forge:3000/api/v1");
        assert_eq!(github.api_root(), "https://api.github.com");
        assert!(config.root.is_absolute());
    }

    #[test]
    fn a_repo_that_is_not_one_owner_and_one_name_is_refused() {
        for repo in ["a", "a/b/c", "../b", "a/..", "a/b c", "a\\\\b/c", "a/."] {
            let text = format!(
                r#"{{"root": "t", "providers": [{{"name": "github", "kind": "github", "repos": [{{"repo": "{repo}"}}]}}]}}"#
            );
            let why = parse(&text).unwrap_err();
            assert!(why.contains("is not owner/name"), "{repo}: {why}");
        }
    }

    #[test]
    fn writing_back_needs_a_token_source_and_notify_needs_the_notices_section() {
        let why = parse(
            r#"{"root": "t", "providers": [{"name": "github", "kind": "github", "write": true, "repos": [{"repo": "a/b", "write": true}]}]}"#,
        )
        .unwrap_err();
        assert!(why.contains("needs token_file or token_env"), "{why}");
        let why = parse(
            r#"{"root": "t", "providers": [{"name": "github", "kind": "github", "repos": [{"repo": "a/b", "notify": ["builder"]}]}]}"#,
        )
        .unwrap_err();
        assert!(why.contains("needs the notices section"), "{why}");
    }

    #[test]
    fn a_secret_prints_only_its_length() {
        let secret = Secret::new("abcdef".to_owned());
        assert_eq!(format!("{secret:?}"), "<secret, 6 characters>");
    }
}
