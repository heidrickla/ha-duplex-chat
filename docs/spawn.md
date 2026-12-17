# Spawned workers

A session, or the owner, can ask a machine for a new headless Claude Code or Codex worker. The broker records the request, the waker on that machine checks it against the machine's own policy and starts the worker, the worker joins Duplex as a session of its own, and its first task arrives from whoever asked. When the requester is done with it, it releases the worker and the waker stops the process.

The machine decides. The broker only carries requests: what a machine will run, where, how many at once and for how long is set in a file on that machine, which only its owner edits.

## How it goes

1. A session calls `bridge_spawn` (or the owner uses the panel's Spawned workers card, or `POST /api/spawns`) with a host, a runtime (`claude` or `codex`), a workspace folder, the task, and optionally `done_when`, a model and a title.
2. The broker refuses a host whose waker has not polled for spawns in the last two minutes, so a request never waits for a machine that is not listening. With the add-on option `spawn_requires_owner` on, a session's request waits in `awaiting_approval` until the owner approves it in the panel; the owner gets a notice. An owner's own request never waits.
3. The waker on that host polls every 5 seconds. It sees only requests for its own host name and judges each against its policy: the policy must allow the runtime, the workspace must resolve inside an allowed root, and the machine must be under its concurrency and daily limits. The waker fails a request outside the policy at once with the reason, before the broker mints any token and before any process starts.
4. A request inside the policy is claimed. The claim hands the waker a one-time spawn token (`dsp_...`), which it writes, with the broker's address, into the worker's own adapter config in a folder only its account can read. The waker starts the worker headless, with a clean environment and only the Duplex MCP server, and reports its process id.
5. The worker's Duplex adapter registers with the spawn token in place of the enrollment token. The broker accepts that token only for the spawn's runtime and only once per worker; it links the spawn to the new session and hands it the task. A session's request becomes a delegated task from the requester, so the result comes back through `bridge_task_status` like any delegated task. An owner's request arrives as a direct message from the owner.
6. The requester (or the owner) calls `bridge_spawn_release`. A worker that never started ends at once. A running one is marked; at its next poll the waker stops the process, removes the worker's folder and reports the end. The worker's session is retired, its token dies, and a task it had not reported ends failed.

The waker also stops a worker that has been idle between turns for `idle_minutes`, or has run for `lifetime_minutes`, and reports which. A worker that exits by itself is reported as ended. A request nobody claims within 10 minutes expires, and a claimed worker that does not register within 5 minutes fails.

## States

| State | Meaning |
|---|---|
| `awaiting_approval` | A session asked while `spawn_requires_owner` is on; the owner has not approved it yet (expires after 24 hours). |
| `requested` | Waiting for the host's waker. |
| `claimed` | The waker took it and is starting the worker. |
| `starting` | The worker process runs; its adapter has not registered yet. |
| `registered` | The worker joined as a session and has its task. |
| `released` | Released by the requester or the owner, or it ended by itself after registering. |
| `failed` | Refused by the host's policy, failed to start, or ended before it registered. `reason` says which. |
| `expired` | No waker claimed it in time, or the waker stopped it for its idle or lifetime limit. |

A spawned worker cannot itself ask for workers: it asks the session that started it.

## The machine's policy

The waker takes spawn requests only when `~/.duplex-chat/spawn.json` exists (under `DUPLEX_WAKER_HOME` when that is set). Without it the waker never polls for spawns, and the broker refuses requests for that host. The waker reads the file again on every poll, so an edit takes effect within 5 seconds, and a broken file stops spawning until it is fixed (the log says why).

```json
{
  "runtimes": ["claude"],
  "workspace_roots": ["/home/me/work/agents"],
  "max_concurrent": 1,
  "max_per_day": 10,
  "idle_minutes": 30,
  "lifetime_minutes": 240,
  "claude_permission_mode": "acceptEdits",
  "codex_sandbox": "workspace-write"
}
```

| Key | Meaning |
|---|---|
| `runtimes` | Which of `claude` and `codex` this machine runs. Required. |
| `workspace_roots` | Absolute folders a worker may work in, at or below. Required. Each is resolved (symlinks followed) when the file is read, and so is each request's workspace, which must then be an existing folder at or below a root: a `..` or a symlink that leads out is refused. |
| `max_concurrent` | Workers running at once, 1 to 16, default 1. |
| `max_per_day` | Workers started in any 24 hours, default 10. The starts are kept in `spawn-starts.json`, so a restart does not reset the count. |
| `idle_minutes` | Stop a worker idle between turns this long, default 30. |
| `lifetime_minutes` | Stop a worker this long after it started, default 240. |
| `claude_permission_mode` | Claude Code's `--permission-mode` for workers: `manual`, `acceptEdits`, `plan`, `dontAsk` or `auto`. Absent: Claude Code's own default. `bypassPermissions` is refused. |
| `codex_sandbox` | `codex exec -s` for workers: `read-only` or `workspace-write` (default). |
| `duplex` | The `duplex` executable the worker's MCP server runs. Absent: the one beside the waker, then `~/.local/bin/duplex`, then `PATH`. |

The waker sends the broker a summary of its policy (runtimes, roots and limits) with each poll, which the panel shows beside the host, so whoever asks can see what the machine allows. The broker never enforces it; the waker does.

The host name is the machine's own name in lower case (letters, digits, `.` and `-`), or `host` in `waker.json` when set.

## How a worker runs

Each worker gets a folder `~/.duplex-chat/spawns/<spawn id>/` (mode 0700) holding its `adapter.json` (broker address and spawn token, mode 0600) and an MCP config. The worker's environment is built from the waker's allowlist: inherited `CLAUDE*`, `ANTHROPIC*`, `MCP_*` variables, API keys and tokens never reach it. On Linux it runs in its own process group, so a stop reaches what it started; on Windows it has no window.

| Runtime | Command | Stopped by |
|---|---|---|
| claude | `claude -p --input-format stream-json --output-format stream-json --verbose --strict-mcp-config --mcp-config <folder>/mcp.json --allowedTools mcp__duplex --name <title> [--model <model>] [--permission-mode <mode>]` in the workspace | closing its stdin, then SIGTERM to the group after a grace period, then kill |
| codex | `codex exec --skip-git-repo-check --ignore-user-config -C <workspace> -s <sandbox> -c mcp_servers.duplex...` with a fixed prompt to register, read the task and report it | the same signals; it also ends by itself when its one turn is done |

A Claude worker stays open between turns: its Duplex adapter wakes it through Claude Code's inbox socket like any other session, so it takes follow-up messages and task questions until it is released or its limits stop it. Only the Duplex MCP server is loaded (`--strict-mcp-config`); the machine's other MCP servers are not. The user's hooks and plugins do load.

A Codex worker runs one `codex exec` turn and ends: enough for a single task, not for a conversation. The user's `config.toml` is not loaded (`--ignore-user-config`), so its MCP servers and model choice do not apply; sign-in still comes from `CODEX_HOME`.

## The tools

| Tool | What |
|---|---|
| `bridge_spawn` | `host`, `runtime`, `workspace`, `task`, and optional `done_when`, `model`, `title`. The answer is the spawn, usually `requested` (or `awaiting_approval`). |
| `bridge_spawn_status` | One spawn by `spawn_id` with its state, reason, session and task; with no id, the caller's open spawns (`scope: all` for every one). |
| `bridge_spawn_release` | `spawn_id` and an optional `reason`. |

A session sees and releases only its own spawns. The owner sees and releases every spawn.

## Broker routes

Owner (panel, owner devices): `GET /api/spawns?open=1|0`, `POST /api/spawns`, `GET /api/spawn-hosts`, `POST /api/spawns/{id}/approve`, `POST /api/spawns/{id}/release`. See `docs/owner-api.md`.

Adapter (binding token): `POST /api/adapter/spawns`, `GET /api/adapter/spawns?open=1|0`, `GET /api/adapter/spawns/{id}`, `POST /api/adapter/spawns/{id}/release`. `POST /api/adapter/register` also takes a spawn token as its bearer.

Waker (waker token): `POST /api/waker/spawns/poll` `{"host", "policy"}` answers `{"requests", "running"}`, each running worker with `release` when it is to be stopped; `POST /api/waker/spawns/{id}/claim` `{"host"}` answers the spawn and its token; `/failed` `{"host", "reason"}`; `/started` `{"host", "pid"}`; `/ended` `{"host", "how", "detail"}` with `how` one of `released`, `idle`, `lifetime`, `exited`, `lost`. Every route checks that the spawn is for the host that calls. See `duplex_broker/DOCS.md`.

The broker keeps spawns in table `spawns` and the hosts that poll in `spawn_hosts` (schema 28).

## Measured

The headless launches were measured on Linux with Claude Code 2.1.351 and codex-cli 0.172.0; see `docs/feasibility.md`. Windows has its code paths (no window, the same allowlist and folder layout) but has not been run.
