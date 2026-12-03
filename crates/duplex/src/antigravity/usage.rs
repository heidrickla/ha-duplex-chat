//! Native `/usage` metadata; percentages are remaining, and epoch sentinels are not reset times.
use super::native::Spec;
use jiff::Timestamp;
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Serialize, PartialEq)]
pub struct Window {
    pub model_group: String,
    pub window: String,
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

pub fn parse(text: &str, at: Timestamp) -> Result<Usage, String> {
    let mut windows = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<_> = line.split('\t').collect();
        if fields.len() != 4 || fields[0].trim().is_empty() {
            return Err("native usage row has an unsupported shape".into());
        }
        let window = match fields[1] {
            "Weekly Limit Remaining" => "week",
            "Five Hour Limit Remaining" => "5h",
            _ => return Err("native usage window is unsupported".into()),
        };
        let remaining = fields[2]
            .strip_suffix('%')
            .and_then(|n| n.parse::<f64>().ok())
            .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
            .ok_or("native usage remaining percent is invalid")?;
        let reset: Timestamp = fields[3]
            .parse()
            .map_err(|_| "native usage reset is invalid")?;
        if windows
            .iter()
            .any(|w: &Window| w.model_group == fields[0] && w.window == window)
        {
            return Err("duplicate native usage window".into());
        }
        windows.push(Window {
            model_group: fields[0].to_owned(),
            window: window.to_owned(),
            remaining_pct: remaining,
            used_pct: 100.0 - remaining,
            resets_at: (reset > at).then(|| reset.to_string()),
        });
    }
    if windows.is_empty() {
        return Err("native usage returned no windows".into());
    }
    Ok(Usage {
        v: 1,
        at: at.to_string(),
        provider: "antigravity",
        source: "native-cli",
        windows,
    })
}

pub fn collect(spec: &Spec) -> Result<Usage, String> {
    let mut command = spec.command();
    command.args(["--print-timeout", "30s", "--print", "/usage"]);
    let (status, output, _) = crate::identity::run_for(command, Duration::from_secs(40))
        .map_err(|e| format!("native usage failed: {}", e.kind()))?;
    if !status.success() {
        return Err("native usage is unavailable; no API fallback was attempted".into());
    }
    let text = String::from_utf8(output).map_err(|_| "native usage is not UTF-8")?;
    parse(&text, Timestamp::now())
}
