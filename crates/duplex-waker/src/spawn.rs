//! Spawned workers: the waker takes the broker's spawn requests for its own host, judges each
//! against the policy file this machine's owner keeps (`spawn.json`), starts the ones it
//! allows as headless workers and stops each on release, at its idle or lifetime limit, or
//! when the broker no longer lists it. A request outside the policy fails with the reason,
//! before anything is claimed or started.

pub mod policy;
pub mod worker;

use crate::broker::{BrokerError, HttpBroker};
use crate::launch::Tools;
use crate::log::Log;
use duplex_proto::spawn::{self as wire, Claimed, End, Poll, Spawn};
use policy::{DailyStarts, Policy};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use worker::{Worker, WorkerPlan, WorkerSpec};

/// How long a stopped worker has after its stdin closes before its group is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(10);

pub trait SpawnBroker {
    fn poll(&self, host: &str, policy: &Value) -> Result<Poll, BrokerError>;
    fn claim(&self, host: &str, id: &str) -> Result<Claimed, BrokerError>;
    fn failed(&self, host: &str, id: &str, reason: &str) -> Result<(), BrokerError>;
    fn started(&self, host: &str, id: &str, pid: u32) -> Result<(), BrokerError>;
    fn ended(&self, host: &str, id: &str, how: End, detail: &str) -> Result<(), BrokerError>;
}

impl SpawnBroker for HttpBroker {
    fn poll(&self, host: &str, policy: &Value) -> Result<Poll, BrokerError> {
        wire::poll(self.client(), self.token(), host, policy)
    }
    fn claim(&self, host: &str, id: &str) -> Result<Claimed, BrokerError> {
        wire::claim(self.client(), self.token(), host, id)
    }
    fn failed(&self, host: &str, id: &str, reason: &str) -> Result<(), BrokerError> {
        wire::failed(self.client(), self.token(), host, id, reason)
    }
    fn started(&self, host: &str, id: &str, pid: u32) -> Result<(), BrokerError> {
        wire::started(self.client(), self.token(), host, id, pid)
    }
    fn ended(&self, host: &str, id: &str, how: End, detail: &str) -> Result<(), BrokerError> {
        wire::ended(self.client(), self.token(), host, id, how, detail)
    }
}

/// Starts a worker process; a test stands in its own.
pub trait Starter {
    fn start(&mut self, spawn_id: &str, plan: &WorkerPlan, dir: &Path) -> Result<Worker, String>;
}

pub struct SystemStarter;

impl Starter for SystemStarter {
    fn start(&mut self, spawn_id: &str, plan: &WorkerPlan, dir: &Path) -> Result<Worker, String> {
        Worker::start(spawn_id, plan, dir)
    }
}

/// Where the spawner keeps its files.
#[derive(Clone, Debug)]
pub struct SpawnPaths {
    /// `spawn.json`, the owner's policy.
    pub policy: PathBuf,
    /// `spawn-starts.json`, the starts of the last day.
    pub starts: PathBuf,
    /// `spawns/<id>/`, each worker's adapter.json and mcp.json.
    pub workers: PathBuf,
}

impl SpawnPaths {
    pub fn under(home: &Path) -> Self {
        Self {
            policy: home.join("spawn.json"),
            starts: home.join("spawn-starts.json"),
            workers: home.join("spawns"),
        }
    }
}

pub struct Spawner<'a> {
    broker: &'a dyn SpawnBroker,
    starter: &'a mut dyn Starter,
    tools: &'a dyn Tools,
    log: &'a Log,
    host: String,
    broker_url: String,
    paths: SpawnPaths,
    /// The duplex executable when the policy names none.
    duplex: Option<PathBuf>,
    starts: DailyStarts,
    workers: HashMap<String, Worker>,
    /// End reports the broker has not taken yet, retried each tick.
    unsent: HashMap<String, (End, String)>,
    policy: Option<Policy>,
    problem: Option<String>,
    outage: Option<String>,
    pub grace: Duration,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A 4xx other than a timeout or throttle will not change on a retry.
fn refused(err: &BrokerError) -> bool {
    matches!(err, BrokerError::Status { code, .. } if (400..500).contains(code) && *code != 408 && *code != 429)
}

/// Which limit a worker has reached: its lifetime since its start, or its idle time
/// between turns (None while a turn runs).
pub fn over_limit(elapsed: Duration, idle: Option<Duration>, limits: &Policy) -> Option<End> {
    if elapsed >= limits.lifetime {
        Some(End::Lifetime)
    } else if idle.is_some_and(|idle| idle >= limits.idle) {
        Some(End::Idle)
    } else {
        None
    }
}

/// Ids go into paths and URLs: letters, digits and hyphens only.
fn plain_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

impl<'a> Spawner<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        broker: &'a dyn SpawnBroker,
        starter: &'a mut dyn Starter,
        tools: &'a dyn Tools,
        log: &'a Log,
        host: &str,
        broker_url: &str,
        paths: SpawnPaths,
        duplex: Option<PathBuf>,
    ) -> Self {
        let starts = DailyStarts::new(&paths.starts);
        Self {
            broker,
            starter,
            tools,
            log,
            host: host.to_owned(),
            broker_url: broker_url.to_owned(),
            paths,
            duplex,
            starts,
            workers: HashMap::new(),
            unsent: HashMap::new(),
            policy: None,
            problem: None,
            outage: None,
            grace: STOP_GRACE,
        }
    }

    /// The workers this waker holds, by spawn id.
    pub fn running(&self) -> Vec<(&str, u32)> {
        self.workers
            .values()
            .map(|w| (w.spawn_id.as_str(), w.pid))
            .collect()
    }

    fn load_policy(&mut self) {
        match Policy::load(&self.paths.policy) {
            Ok(policy) => {
                if self.problem.take().is_some() || (policy.is_some() != self.policy.is_some()) {
                    self.log.line(&format!(
                        "spawn policy {}",
                        if policy.is_some() {
                            "loaded"
                        } else {
                            "absent: spawning is off"
                        }
                    ));
                }
                self.policy = policy;
            }
            Err(why) => {
                // A broken file takes no new request; the workers already running keep the
                // limits they started under.
                if self.problem.as_deref() != Some(why.as_str()) {
                    self.log.line(&format!("{why}; taking no spawn request"));
                    self.problem = Some(why);
                }
                self.policy = None;
            }
        }
    }

    pub fn tick(&mut self) {
        let had_limits = self.policy.clone();
        self.load_policy();
        if self.policy.is_none() && self.workers.is_empty() && self.unsent.is_empty() {
            return;
        }
        self.reap();
        if let Some(limits) = self.policy.clone().or(had_limits) {
            self.enforce(&limits);
        }
        self.flush_ends();
        let summary = self
            .policy
            .as_ref()
            .map_or_else(|| json!({"spawning": false}), Policy::summary);
        // A kept-alive connection the broker closed as this poll reused it fails at once; a
        // second try opens a new one (measured: uvicorn closes idle connections after 5 s).
        let polled = match self.broker.poll(&self.host, &summary) {
            Err(BrokerError::Unreachable(_)) => self.broker.poll(&self.host, &summary),
            other => other,
        };
        let poll = match polled {
            Ok(poll) => {
                if self.outage.take().is_some() {
                    self.log.line("spawn poll answered again");
                }
                poll
            }
            Err(err) => {
                let text = err.to_string();
                if self.outage.is_none() {
                    self.log.line(&format!("spawn poll failed: {text}"));
                }
                self.outage = Some(text);
                return;
            }
        };
        self.reconcile(&poll);
        if self.policy.is_some() {
            for request in &poll.requests {
                self.judge(request);
            }
        }
    }

    /// Workers that ended by themselves.
    fn reap(&mut self) {
        let mut done = Vec::new();
        for (id, worker) in &mut self.workers {
            if let Some(code) = worker.exited() {
                done.push((id.clone(), code));
            }
        }
        for (id, code) in done {
            if let Some(mut worker) = self.workers.remove(&id) {
                worker.stop(Duration::ZERO);
                worker.remove_files();
                let detail = code.map_or_else(
                    || "exited without a code".to_owned(),
                    |c| format!("exit code {c}"),
                );
                self.log
                    .line(&format!("spawn {id}: pid {} {detail}", worker.pid));
                self.unsent.insert(id, (End::Exited, detail));
            }
        }
    }

    /// The idle and lifetime limits.
    fn enforce(&mut self, limits: &Policy) {
        let over: Vec<(String, End)> = self
            .workers
            .iter()
            .filter_map(|(id, w)| {
                over_limit(w.started.elapsed(), w.idle_for(), limits).map(|how| (id.clone(), how))
            })
            .collect();
        for (id, how) in over {
            let minutes = match how {
                End::Lifetime => limits.lifetime.as_secs() / 60,
                _ => limits.idle.as_secs() / 60,
            };
            self.stop(&id, how, &format!("{} limit {minutes} min", how.name()));
        }
    }

    fn stop(&mut self, id: &str, how: End, detail: &str) {
        if let Some(mut worker) = self.workers.remove(id) {
            worker.stop(self.grace);
            worker.remove_files();
            self.log.line(&format!(
                "spawn {id}: pid {} stopped ({})",
                worker.pid,
                how.name()
            ));
            self.unsent.insert(id.to_owned(), (how, detail.to_owned()));
        }
    }

    fn flush_ends(&mut self) {
        let ids: Vec<String> = self.unsent.keys().cloned().collect();
        for id in ids {
            let Some((how, detail)) = self.unsent.get(&id).cloned() else {
                continue;
            };
            match self.broker.ended(&self.host, &id, how, &detail) {
                Ok(()) => {
                    self.log
                        .line(&format!("spawn {id}: end reported ({})", how.name()));
                    self.unsent.remove(&id);
                }
                Err(err) if refused(&err) => {
                    self.log
                        .line(&format!("spawn {id}: end report refused ({err})"));
                    self.unsent.remove(&id);
                }
                Err(_) => {} // retried next tick; the poll's outage line says why
            }
        }
    }

    /// Release asked for, a worker the broker no longer lists, a listed one this waker
    /// does not hold.
    fn reconcile(&mut self, poll: &Poll) {
        let listed: Vec<&str> = poll.running.iter().map(|r| r.spawn.id.as_str()).collect();
        let gone: Vec<String> = self
            .workers
            .keys()
            .filter(|id| !listed.contains(&id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            if let Some(mut worker) = self.workers.remove(&id) {
                worker.stop(self.grace);
                worker.remove_files();
                self.log.line(&format!(
                    "spawn {id}: pid {} stopped; the broker no longer lists it running",
                    worker.pid
                ));
            }
        }
        for running in &poll.running {
            let id = &running.spawn.id;
            if self.unsent.contains_key(id) {
                continue;
            }
            if !self.workers.contains_key(id) {
                self.unsent.insert(
                    id.clone(),
                    (End::Lost, "this waker holds no process for it".to_owned()),
                );
            } else if running.release {
                self.stop(id, End::Released, "");
            }
        }
        self.flush_ends();
    }

    /// One request: the policy's answer first, so a refusal starts and claims nothing.
    fn judge(&mut self, request: &Spawn) {
        if !plain_id(&request.id) {
            self.log.line("spawn request with a malformed id ignored");
            return;
        }
        let (program, workspace, duplex) = match self.allowed(request) {
            Ok(found) => found,
            Err(why) => {
                self.log
                    .line(&format!("spawn {}: refused: {why}", request.id));
                if let Err(err) = self.broker.failed(&self.host, &request.id, &why) {
                    self.log.line(&format!(
                        "spawn {}: refusal not reported ({err})",
                        request.id
                    ));
                }
                return;
            }
        };
        let claimed = match self.broker.claim(&self.host, &request.id) {
            Ok(claimed) => claimed,
            Err(err) => {
                self.log
                    .line(&format!("spawn {}: not claimed ({err})", request.id));
                return;
            }
        };
        let dir = self.paths.workers.join(&request.id);
        let started = self.launch(&claimed, &program, &workspace, &duplex, &dir);
        match started {
            Ok(worker) => {
                let pid = worker.pid;
                self.log.line(&format!(
                    "spawn {}: {} worker started as pid {pid} in {}",
                    request.id,
                    request.runtime,
                    workspace.display()
                ));
                if let Err(why) = self.starts.record(now_secs()) {
                    self.log.line(&why);
                }
                self.workers.insert(request.id.clone(), worker);
                if let Err(err) = self.broker.started(&self.host, &request.id, pid) {
                    self.log
                        .line(&format!("spawn {}: start not reported ({err})", request.id));
                }
            }
            Err(why) => {
                let _ = std::fs::remove_dir_all(&dir);
                self.log
                    .line(&format!("spawn {}: start failed: {why}", request.id));
                if let Err(err) = self.broker.failed(&self.host, &request.id, &why) {
                    self.log.line(&format!(
                        "spawn {}: failure not reported ({err})",
                        request.id
                    ));
                }
            }
        }
    }

    /// The runtime's program, the canonical workspace and the duplex executable, or why
    /// the policy or the machine refuses the request.
    fn allowed(&self, request: &Spawn) -> Result<(PathBuf, PathBuf, PathBuf), String> {
        let policy = self
            .policy
            .as_ref()
            .ok_or("this host has no spawn policy")?;
        policy.allows_runtime(&request.runtime)?;
        let workspace = policy.workspace(&request.workspace)?;
        let held = self.workers.len();
        if held >= policy.max_concurrent as usize {
            return Err(format!(
                "this host already runs {held} spawned worker(s), its spawn policy's max_concurrent"
            ));
        }
        let today = self.starts.count(now_secs());
        if today >= policy.max_per_day as usize {
            return Err(format!(
                "this host started {today} spawned workers in the last day, its spawn policy's max_per_day"
            ));
        }
        let program = match request.runtime.as_str() {
            "claude" => self
                .tools
                .claude()
                .ok_or("Claude Code executable not found")?,
            _ => self.tools.codex().ok_or("Codex executable not found")?,
        };
        let duplex = policy
            .duplex
            .clone()
            .or_else(|| self.duplex.clone())
            .filter(|p| p.is_file())
            .ok_or("the duplex executable for the worker's MCP server was not found")?;
        Ok((program, workspace, duplex))
    }

    fn launch(
        &mut self,
        claimed: &Claimed,
        program: &Path,
        workspace: &Path,
        duplex: &Path,
        dir: &Path,
    ) -> Result<Worker, String> {
        let policy = self.policy.as_ref().ok_or("the spawn policy went away")?;
        let spec = WorkerSpec {
            runtime: &claimed.spawn.runtime,
            title: &claimed.spawn.title,
            model: claimed.spawn.model.as_deref(),
            workspace,
            program: program.to_owned(),
            duplex,
            dir,
            claude_permission_mode: policy.claude_permission_mode.as_deref(),
            codex_sandbox: &policy.codex_sandbox,
        };
        let plan = worker::plan(&spec)?;
        worker::write_files(
            dir,
            &self.broker_url,
            &claimed.token,
            duplex,
            &claimed.spawn.runtime,
        )?;
        self.starter.start(&claimed.spawn.id, &plan, dir)
    }

    /// Stops every worker, for the waker's own exit.
    pub fn stop_all(&mut self) {
        let ids: Vec<String> = self.workers.keys().cloned().collect();
        for id in ids {
            self.stop(&id, End::Released, "the waker stopped");
        }
        self.flush_ends();
    }
}
