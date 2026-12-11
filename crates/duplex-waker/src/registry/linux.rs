//! Linux process identity from procfs, using the same start ticks as Claude's records.

use super::{ProcEntry, ProcState, ProcessTable};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

struct Stat {
    image: String,
    state: char,
    parent: u32,
    created: u64,
}

impl Stat {
    fn parse(text: &str) -> Option<Self> {
        // comm can contain spaces and parentheses. The last closing paren ends field two.
        let (_, rest) = text.split_once('(')?;
        let (image, rest) = rest.rsplit_once(')')?;
        let mut fields = rest.split_ascii_whitespace();
        let state = fields.next()?.chars().next()?;
        let parent = fields.next()?.parse().ok()?;
        let created = fields.nth(17)?.parse().ok()?;
        Some(Self {
            image: image.to_owned(),
            state,
            parent,
            created,
        })
    }

    fn exited(&self) -> bool {
        matches!(self.state, 'Z' | 'X' | 'x')
    }
}

pub struct LinuxProcesses;

fn proc_dir(pid: u32) -> PathBuf {
    Path::new("/proc").join(pid.to_string())
}

fn stat(pid: u32) -> io::Result<Stat> {
    let data = fs::read(proc_dir(pid).join("stat"))?;
    Stat::parse(&String::from_utf8_lossy(&data))
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid procfs stat"))
}

fn gone(error: &io::Error) -> bool {
    error.kind() == ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

impl ProcessTable for LinuxProcesses {
    fn state(&self, pid: u32) -> ProcState {
        match stat(pid) {
            Ok(stat) if stat.exited() => ProcState::Gone,
            Ok(stat) => ProcState::Running(stat.created),
            Err(e) if gone(&e) => ProcState::Gone,
            Err(_) => ProcState::Unreadable,
        }
    }

    fn snapshot(&self) -> Result<Vec<ProcEntry>, String> {
        let entries =
            fs::read_dir("/proc").map_err(|e| format!("process list unreadable: {}", e.kind()))?;
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| format!("process list unreadable: {}", e.kind()))?;
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            match stat(pid) {
                Ok(stat) if stat.exited() => {}
                Ok(stat) => out.push(ProcEntry {
                    pid,
                    parent: stat.parent,
                    image: stat.image,
                }),
                Err(e) if gone(&e) => {}
                Err(e) => return Err(format!("process {pid} unreadable: {}", e.kind())),
            }
        }
        Ok(out)
    }

    fn command_line(&self, pid: u32) -> Result<Option<String>, String> {
        match fs::read(proc_dir(pid).join("cmdline")) {
            Ok(line) if !line.is_empty() => {
                let line = line
                    .split(|&b| b == 0)
                    .map(String::from_utf8_lossy)
                    .collect::<Vec<_>>()
                    .join(" ");
                Ok(Some(line))
            }
            Ok(_) if self.state(pid) == ProcState::Gone => Ok(None),
            Ok(_) => Err(format!("command line of pid {pid} is empty")),
            Err(e) if gone(&e) => Ok(None),
            Err(e) => Err(format!(
                "command line of pid {pid} unreadable: {}",
                e.kind()
            )),
        }
    }
}

pub(crate) fn start_time_millis(created: u64) -> Option<u64> {
    // SAFETY: sysconf with this constant queries a numeric system setting.
    let ticks_per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    let stat = fs::read_to_string("/proc/stat").ok()?;
    let boot: u64 = stat
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .parse()
        .ok()?;
    boot.checked_mul(1_000)?
        .checked_add(created.checked_mul(1_000)?.checked_div(ticks_per_second)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_uses_the_kernel_field_numbers_even_when_comm_has_parens_and_whitespace() {
        let stat = Stat::parse(
            "69 (claude ) special ) S 13 1 1 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 935 0 0",
        )
        .unwrap();
        assert_eq!(stat.image, "claude ) special ");
        assert_eq!(stat.parent, 13);
        assert_eq!(stat.created, 935);
        assert!(!stat.exited());
    }

    #[test]
    fn own_start_is_in_utc_milliseconds_and_pid_is_in_the_snapshot() {
        let pid = std::process::id();
        let ProcState::Running(age) = LinuxProcesses.state(pid) else {
            panic!("current process is unreadable");
        };
        let started = start_time_millis(age).expect("UTC creation time");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        assert!(u128::from(started).abs_diff(now) < 60_000);
        assert!(
            LinuxProcesses
                .snapshot()
                .unwrap()
                .iter()
                .any(|entry| entry.pid == pid)
        );
    }
}
