//! The spawner against an in-memory broker and a stand-in Claude Code: a script that reads
//! its stdin until it closes, as `claude -p --input-format stream-json` does.
#![cfg(target_os = "linux")]

use duplex_proto::BrokerError;
use duplex_proto::spawn::{Claimed, End, Poll, Running, Spawn};
use duplex_waker::launch::Tools;
use duplex_waker::log::Log;
use duplex_waker::spawn::policy::Policy;
use duplex_waker::spawn::worker::{Worker, WorkerPlan};
use duplex_waker::spawn::{SpawnBroker, SpawnPaths, Spawner, Starter, SystemStarter, over_limit};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Default)]
struct Fake {
    poll: RefCell<Poll>,
    calls: RefCell<Vec<String>>,
    policies: RefCell<Vec<Value>>,
    /// The next poll fails as a dropped connection.
    drop_next: std::cell::Cell<bool>,
}

impl Fake {
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
    fn request(&self, id: &str, runtime: &str, workspace: &Path) {
        self.poll
            .borrow_mut()
            .requests
            .push(spawn(id, runtime, workspace, "requested"));
    }
}

fn spawn(id: &str, runtime: &str, workspace: &Path, state: &str) -> Spawn {
    Spawn {
        id: id.to_owned(),
        runtime: runtime.to_owned(),
        workspace: workspace.display().to_string(),
        model: None,
        title: format!("worker {id}"),
        state: state.to_owned(),
        binding_id: None,
    }
}

impl SpawnBroker for Fake {
    fn poll(&self, host: &str, policy: &Value) -> Result<Poll, BrokerError> {
        assert_eq!(host, "testhost");
        if self.drop_next.replace(false) {
            return Err(BrokerError::Unreachable("io: Peer disconnected".into()));
        }
        self.policies.borrow_mut().push(policy.clone());
        Ok(self.poll.borrow().clone())
    }
    fn claim(&self, _: &str, id: &str) -> Result<Claimed, BrokerError> {
        self.calls.borrow_mut().push(format!("claim {id}"));
        let mut poll = self.poll.borrow_mut();
        let index = poll.requests.iter().position(|r| r.id == id).unwrap();
        let mut spawn = poll.requests.remove(index);
        spawn.state = "claimed".into();
        poll.running.push(Running {
            spawn: spawn.clone(),
            release: false,
        });
        Ok(Claimed {
            spawn,
            token: "dsp_test-token".into(),
        })
    }
    fn failed(&self, _: &str, id: &str, reason: &str) -> Result<(), BrokerError> {
        self.calls
            .borrow_mut()
            .push(format!("failed {id}: {reason}"));
        self.poll.borrow_mut().requests.retain(|r| r.id != id);
        Ok(())
    }
    fn started(&self, _: &str, id: &str, pid: u32) -> Result<(), BrokerError> {
        assert!(pid > 1);
        self.calls.borrow_mut().push(format!("started {id}"));
        Ok(())
    }
    fn ended(&self, _: &str, id: &str, how: End, detail: &str) -> Result<(), BrokerError> {
        self.calls
            .borrow_mut()
            .push(format!("ended {id} {} {detail}", how.name()));
        self.poll.borrow_mut().running.retain(|r| r.spawn.id != id);
        Ok(())
    }
}

struct FakeTools {
    claude: PathBuf,
}

impl Tools for FakeTools {
    fn claude(&self) -> Option<PathBuf> {
        Some(self.claude.clone())
    }
    fn codex(&self) -> Option<PathBuf> {
        None
    }
    fn claude_model(&self, _: &str) -> Option<String> {
        None
    }
}

/// Counts starts, then starts the real process.
#[derive(Default)]
struct Counting {
    starts: Vec<(String, WorkerPlan)>,
}

impl Starter for Counting {
    fn start(&mut self, id: &str, plan: &WorkerPlan, dir: &Path) -> Result<Worker, String> {
        self.starts.push((id.to_owned(), plan.clone()));
        SystemStarter.start(id, plan, dir)
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("duplex-spawn-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        fs::create_dir_all(dir.join("root/project")).unwrap();
        fs::create_dir_all(dir.join("outside")).unwrap();
        let claude = dir.join("fake-claude");
        fs::write(&claude, "#!/bin/sh\ncat >/dev/null\n").unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        Self(dir)
    }
    fn policy(&self, extra: &Value) {
        let mut doc = json!({
            "runtimes": ["claude"],
            "workspace_roots": [self.0.join("root")],
            "max_concurrent": 1,
            "max_per_day": 5,
            "duplex": self.0.join("fake-claude"),
        });
        for (k, v) in extra.as_object().unwrap() {
            doc[k] = v.clone();
        }
        fs::write(self.0.join("home/spawn.json"), doc.to_string()).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn alive(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        !stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with('Z')
    })
}

#[test]
fn requests_outside_the_policy_fail_before_any_claim_or_start_and_the_allowed_one_starts() {
    let scratch = Scratch::new("policy");
    let fake = Fake::default();
    let tools = FakeTools {
        claude: scratch.0.join("fake-claude"),
    };
    let log = Log::new(&scratch.0.join("home/waker.log"));
    let mut starter = Counting::default();
    let paths = SpawnPaths::under(&scratch.0.join("home"));
    let mut spawner = Spawner::new(
        &fake,
        &mut starter,
        &tools,
        &log,
        "testhost",
        "http://broker.test:8790",
        paths.clone(),
        None,
    );
    spawner.grace = Duration::from_secs(3);

    // No policy file: the waker does not even poll.
    fake.request("s0", "claude", &scratch.0.join("root/project"));
    spawner.tick();
    assert!(fake.policies.borrow().is_empty() && fake.calls().is_empty());

    scratch.policy(&json!({}));
    fake.poll.borrow_mut().requests.clear();
    fake.request("codex1", "codex", &scratch.0.join("root/project"));
    fake.request("out1", "claude", &scratch.0.join("outside"));
    fake.request(
        "dots1",
        "claude",
        &scratch.0.join("root/project/../../outside"),
    );
    fake.request("ok1", "claude", &scratch.0.join("root/project"));
    fake.request("cap1", "claude", &scratch.0.join("root/project"));
    // A poll on a connection the broker had just closed is tried again at once.
    fake.drop_next.set(true);
    spawner.tick();
    assert!(
        !fake.drop_next.get(),
        "the dropped poll was retried in the same tick"
    );
    let calls = fake.calls();
    assert!(
        calls[0].starts_with("failed codex1: this host's spawn policy does not allow codex"),
        "{calls:?}"
    );
    assert!(
        calls[1].starts_with("failed out1: workspace")
            && calls[1].contains("outside this host's spawn policy")
    );
    assert!(calls[2].starts_with("failed dots1: workspace") && calls[2].contains("outside"));
    assert_eq!(calls[3..5], ["claim ok1", "started ok1"]);
    assert!(
        calls[5].starts_with("failed cap1: this host already runs 1 spawned worker"),
        "{calls:?}"
    );
    assert_eq!(calls.len(), 6);
    let policy = fake.policies.borrow()[0].clone();
    assert_eq!(policy["max_concurrent"], 1);

    // Only the allowed request started, with its own files, readable by this account only.
    drop(spawner);
    assert_eq!(starter.starts.len(), 1);
    let (_, plan) = &starter.starts[0];
    assert_eq!(
        plan.cwd,
        fs::canonicalize(scratch.0.join("root/project")).unwrap()
    );
    let dir = paths.workers.join("ok1");
    let adapter = fs::read_to_string(dir.join("adapter.json")).unwrap();
    assert!(adapter.contains("dsp_test-token") && adapter.contains("http://broker.test:8790"));
    assert_eq!(
        fs::metadata(dir.join("adapter.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert!(
        fs::read_to_string(dir.join("mcp.json"))
            .unwrap()
            .contains("DUPLEX_ADAPTER_CONFIG")
    );
}

#[test]
fn a_released_worker_is_stopped_and_reported_and_its_files_removed() {
    let scratch = Scratch::new("release");
    scratch.policy(&json!({}));
    let fake = Fake::default();
    let tools = FakeTools {
        claude: scratch.0.join("fake-claude"),
    };
    let log = Log::new(&scratch.0.join("home/waker.log"));
    let mut starter = SystemStarter;
    let paths = SpawnPaths::under(&scratch.0.join("home"));
    let mut spawner = Spawner::new(
        &fake,
        &mut starter,
        &tools,
        &log,
        "testhost",
        "http://broker.test:8790",
        paths.clone(),
        None,
    );
    spawner.grace = Duration::from_secs(3);
    fake.request("r1", "claude", &scratch.0.join("root/project"));
    spawner.tick();
    let (_, pid) = spawner.running()[0];
    assert!(alive(pid));
    spawner.tick();
    assert!(alive(pid), "a listed worker with no release keeps running");

    fake.poll.borrow_mut().running[0].release = true;
    spawner.tick();
    assert!(!alive(pid), "closing stdin ended the worker");
    assert!(
        fake.calls().contains(&"ended r1 released ".to_owned()),
        "{:?}",
        fake.calls()
    );
    assert!(!paths.workers.join("r1").exists());
    assert!(spawner.running().is_empty());

    // A spawn the broker lists running here that this waker does not hold is reported lost.
    fake.poll.borrow_mut().running.push(Running {
        spawn: spawn(
            "ghost",
            "claude",
            &scratch.0.join("root/project"),
            "registered",
        ),
        release: false,
    });
    spawner.tick();
    assert!(fake.calls().last().unwrap().starts_with("ended ghost lost"));

    // One the broker stops listing (it ended there) is stopped without a report.
    fake.request("r2", "claude", &scratch.0.join("root/project"));
    spawner.tick();
    let (_, pid2) = spawner.running()[0];
    fake.poll.borrow_mut().running.clear();
    let before = fake.calls().len();
    spawner.tick();
    assert!(!alive(pid2) && spawner.running().is_empty());
    assert_eq!(fake.calls().len(), before);
}

#[test]
fn a_worker_that_exits_by_itself_is_reported_exited() {
    let scratch = Scratch::new("exit");
    let quick = scratch.0.join("quick-claude");
    fs::write(&quick, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&quick, fs::Permissions::from_mode(0o755)).unwrap();
    scratch.policy(&json!({"max_per_day": 1}));
    let fake = Fake::default();
    let tools = FakeTools { claude: quick };
    let log = Log::new(&scratch.0.join("home/waker.log"));
    let mut starter = SystemStarter;
    let mut spawner = Spawner::new(
        &fake,
        &mut starter,
        &tools,
        &log,
        "testhost",
        "http://broker.test:8790",
        SpawnPaths::under(&scratch.0.join("home")),
        None,
    );
    fake.request("q1", "claude", &scratch.0.join("root/project"));
    spawner.tick();
    std::thread::sleep(Duration::from_millis(500));
    spawner.tick();
    assert!(
        fake.calls()
            .contains(&"ended q1 exited exit code 3".to_owned()),
        "{:?}",
        fake.calls()
    );
    // The day's one start is used: the next request fails on max_per_day.
    fake.request("q2", "claude", &scratch.0.join("root/project"));
    spawner.tick();
    assert!(fake.calls().last().unwrap().contains("max_per_day"));
}

#[test]
fn the_idle_and_lifetime_limits() {
    let scratch = Scratch::new("limits");
    scratch.policy(&json!({"idle_minutes": 30, "lifetime_minutes": 240}));
    let policy = Policy::load(&scratch.0.join("home/spawn.json"))
        .unwrap()
        .unwrap();
    let min = |m: u64| Duration::from_secs(m * 60);
    assert_eq!(over_limit(min(10), Some(min(5)), &policy), None);
    assert_eq!(over_limit(min(40), Some(min(30)), &policy), Some(End::Idle));
    assert_eq!(
        over_limit(min(40), None, &policy),
        None,
        "a running turn is never idle"
    );
    assert_eq!(over_limit(min(240), None, &policy), Some(End::Lifetime));
}
