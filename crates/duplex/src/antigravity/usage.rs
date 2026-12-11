//! Collect and publish native Antigravity quota metadata.
use super::native::Spec;
use jiff::Timestamp;
use process_wrap::tokio::{CommandWrap, KillOnDrop};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io;
use std::process::Stdio;
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};

const POLL_INTERVAL: Duration = Duration::from_secs(300);
const HELP_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(40);
const MAX_METADATA_BYTES: u64 = 1024 * 1024;
const UNAVAILABLE: &str = "Native quota is unavailable; no API fallback was attempted";

#[derive(Debug, Serialize, PartialEq)]
pub struct Window {
    pub model_group: String,
    pub window: &'static str,
    pub remaining_pct: f64,
    pub used_pct: f64,
    pub resets_at: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Usage {
    pub v: u8,
    pub at: String,
    pub provider: &'static str,
    pub source: &'static str,
    pub windows: Vec<Window>,
}

struct Snapshot {
    at: Timestamp,
    seen: HashSet<(String, &'static str)>,
    windows: Vec<Window>,
}

impl Snapshot {
    fn new(at: Timestamp) -> Self {
        Self {
            at,
            seen: HashSet::new(),
            windows: Vec::new(),
        }
    }

    fn add(
        &mut self,
        group: &str,
        window: &'static str,
        remaining: Option<f64>,
        reset_time: Option<&str>,
    ) -> Result<(), String> {
        if group.trim().is_empty() {
            return Err("native usage model group is empty".into());
        }
        if !self.seen.insert((group.to_owned(), window)) {
            return Err("duplicate native usage window".into());
        }
        // A disabled bucket has no usable observation.
        let Some(remaining_pct) = remaining else {
            return Ok(());
        };
        if !(0.0..=100.0).contains(&remaining_pct) {
            return Err("native usage remaining percent is invalid".into());
        }
        let reset = reset_time
            .map(str::parse::<Timestamp>)
            .transpose()
            .map_err(|_| "native usage reset is invalid")?;
        self.windows.push(Window {
            model_group: group.to_owned(),
            window,
            remaining_pct,
            used_pct: 100.0 - remaining_pct,
            resets_at: reset
                .filter(|reset| *reset > self.at)
                .map(|reset| reset.to_string()),
        });
        Ok(())
    }

    fn finish(self) -> Result<Usage, String> {
        if self.windows.is_empty() {
            return Err("native usage returned no windows".into());
        }
        Ok(Usage {
            v: 1,
            at: self.at.to_string(),
            provider: "antigravity",
            source: "native-cli",
            windows: self.windows,
        })
    }
}

pub fn parse(text: &str, at: Timestamp) -> Result<Usage, String> {
    let mut snapshot = Snapshot::new(at);
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<_> = line.split('\t').collect();
        let [group, kind, remaining, reset] = fields.as_slice() else {
            return Err("native usage row has an unsupported shape".into());
        };
        let window = match *kind {
            "Weekly Limit Remaining" => "week",
            "Five Hour Limit Remaining" => "5h",
            _ => return Err("native usage window is unsupported".into()),
        };
        let remaining = if *remaining == "disabled" {
            None
        } else {
            Some(
                remaining
                    .strip_suffix('%')
                    .and_then(|n| n.parse().ok())
                    .ok_or("native usage remaining percent is invalid")?,
            )
        };
        snapshot.add(group, window, remaining, Some(reset))?;
    }
    snapshot.finish()
}

#[derive(Deserialize)]
struct NativeGroup {
    name: String,
    buckets: Vec<NativeBucket>,
}

#[derive(Deserialize)]
struct NativeBucket {
    id: String,
    window: String,
    #[serde(default)]
    disabled: bool,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

pub(super) fn parse_json(bytes: &[u8], at: Timestamp) -> Result<Usage, String> {
    let envelope: Value =
        serde_json::from_slice(bytes).map_err(|_| "native structured usage is not JSON")?;
    if envelope["status"] != "SUCCESS" || envelope["command"]["name"] != "usage" {
        return Err("native command did not report successful usage metadata".into());
    }
    let groups = envelope
        .pointer("/command/data/groups")
        .ok_or("native structured usage groups are missing")?;
    let groups = Vec::<NativeGroup>::deserialize(groups)
        .map_err(|_| "native structured usage groups or buckets are invalid")?;
    let mut snapshot = Snapshot::new(at);
    let mut ids = HashSet::new();
    for group in groups {
        for bucket in group.buckets {
            let window = match bucket.window.as_str() {
                "weekly" => "week",
                "5h" => "5h",
                _ => return Err("native usage window is unsupported".into()),
            };
            if bucket.id.trim().is_empty() || !ids.insert(bucket.id) {
                return Err("native usage bucket ID is empty or duplicated".into());
            }
            let remaining = if bucket.disabled {
                None
            } else {
                let fraction = bucket
                    .remaining_fraction
                    .filter(|n| (0.0..=1.0).contains(n))
                    .ok_or("native structured usage remaining fraction is invalid")?;
                Some(fraction * 100.0)
            };
            snapshot.add(&group.name, window, remaining, bucket.reset_time.as_deref())?;
        }
    }
    snapshot.finish()
}

pub(super) fn invoke(
    spec: &Spec,
    args: &[&str],
    timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut command = spec.command();
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut command = CommandWrap::from(tokio::process::Command::from(command));
    command.wrap(KillOnDrop);
    #[cfg(unix)]
    command.wrap(process_wrap::tokio::ProcessGroup::leader());
    #[cfg(windows)]
    command.wrap(process_wrap::tokio::JobObject);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("native usage failed: {}", e.kind()))?;
    runtime.block_on(async {
        let mut child = command
            .spawn()
            .map_err(|e| format!("native usage failed: {}", e.kind()))?;
        let out = child.stdout().take().expect("piped stdout");
        let err = child.stderr().take().expect("piped stderr");
        // Include pipe draining in the deadline. A child can exit while a descendant holds a pipe.
        let result = tokio::time::timeout(timeout, async {
            tokio::try_join!(read_metadata(out), read_metadata(err), child.wait())
        })
        .await;
        if !matches!(result, Ok(Ok(_))) {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
        }
        match result {
            Ok(Ok((out, err, status))) if status.success() => Ok((out, err)),
            Ok(Ok(_)) => Err(UNAVAILABLE.into()),
            Ok(Err(e)) => Err(format!("native usage failed: {}", e.kind())),
            Err(_) => Err("native usage process timed out".into()),
        }
    })
}

async fn read_metadata(reader: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(bytes)
}

fn help(spec: &Spec, args: &[&str]) -> Result<String, String> {
    let (out, err) = invoke(spec, args, HELP_TIMEOUT)?;
    String::from_utf8([out, err].concat())
        .map_err(|_| "native usage capability help is not UTF-8".into())
}

fn lists(help: &str, entry: &str) -> bool {
    help.lines()
        .any(|line| line.split_ascii_whitespace().next() == Some(entry))
}

fn supports_json(spec: &Spec) -> Result<bool, String> {
    let root = help(spec, &["--help"])?;
    if !lists(&root, "--print") || !lists(&root, "--settings") {
        return Err("native usage could not identify the CLI help".into());
    }
    if !lists(&root, "usage") {
        return Ok(false);
    }
    let usage = help(spec, &["usage", "--help"])?;
    if !usage
        .lines()
        .any(|line| line.trim().starts_with("Usage: agy usage "))
    {
        return Err("native usage could not identify usage command help".into());
    }
    Ok(lists(&usage, "--json"))
}

pub fn collect(spec: &Spec) -> Result<Usage, String> {
    // A supported JSON command's failure is unavailable quota.
    if supports_json(spec)? {
        let (out, _) = invoke(spec, &["usage", "--json"], READ_TIMEOUT)?;
        return parse_json(&out, Timestamp::now());
    }
    let (out, _) = invoke(
        spec,
        &["--print-timeout", "30s", "--print", "/usage"],
        READ_TIMEOUT,
    )?;
    let text = std::str::from_utf8(&out).map_err(|_| "native usage is not UTF-8")?;
    parse(text, Timestamp::now())
}

#[derive(Default)]
pub(super) struct Publisher {
    last_started: Option<Instant>,
    task: Option<JoinHandle<()>>,
}

impl Publisher {
    pub(super) fn schedule(&mut self, spec: &Spec) {
        let Some(url) = spec.quota_url.as_ref() else {
            return;
        };
        if let Some(task) = &self.task {
            if !task.is_finished() {
                return;
            }
            self.join();
        }
        if self
            .last_started
            .is_some_and(|at| at.elapsed() < POLL_INTERVAL)
        {
            return;
        }
        self.last_started = Some(Instant::now());
        let spec = spec.clone();
        let url = url.clone();
        match Builder::new()
            .name("antigravity-quota".into())
            .spawn(move || publish(&spec, &url))
        {
            Ok(task) => self.task = Some(task),
            Err(_) => eprintln!("duplex antigravity: could not start quota publisher"),
        }
    }

    fn join(&mut self) {
        if let Some(task) = self.task.take()
            && task.join().is_err()
        {
            eprintln!("duplex antigravity: quota publisher stopped unexpectedly");
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        // The controller lock stays held until its last publication ends.
        self.join();
    }
}

fn publish(spec: &Spec, url: &str) {
    let body = collect(spec)
        .and_then(|usage| {
            serde_json::to_value(usage).map_err(|_| "cannot encode native usage".into())
        })
        .unwrap_or_else(|_| {
            json!({"v":1,"at":Timestamp::now().to_string(),"provider":"antigravity","source":"native-cli","windows":[],"error":UNAVAILABLE})
        });
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .new_agent();
    if agent.post(url).send_json(body).is_err() {
        eprintln!("duplex antigravity: quota publication failed");
    }
}
