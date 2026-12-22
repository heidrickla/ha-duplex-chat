# Flows

A flow is a workflow whose steps the broker enforces. It is written once as a TOML definition, approved by the owner by its digest, and then started by name, by a session or the owner, or on a schedule. Its steps are tasks delegated to sessions, checks a runner runs on a named host, gates only the owner decides, and notices to the owner or a session. A step starts only when every step it needs has passed, a required step cannot be skipped, and a run ends `done`, `failed` or `cancelled`. Every transition is an event in the run's own conversation.

The broker never runs a command. Checks run in `duplex flow runner`, a process the owner starts on each host that runs checks, which claims only its own host's checks and runs only what it can verify the owner approved.

## A definition

```toml
name = "ship-fix"
description = "A fix, its tests, the owner's yes, and word back."
schedule = "0 6 * * 1-5"   # optional, five cron fields in UTC

[inputs.repo]
description = "Which repository"
required = true
# default = "duplex"

[[steps]]
id = "fix"
kind = "task"
to = "worker"                  # a title or id, or a table of name, provider, workspace, role
text = "Fix the failing test in {repo}."
done_when = "the tests pass"
checks = ["tests"]
max_attempts = 3

[[steps]]
id = "tests"
kind = "check"
host = "builder"
argv = ["cargo", "test", "--workspace"]
cwd = "/work/duplex"
env = ["PATH", "HOME"]
timeout = 600

[[steps]]
id = "ship"
kind = "gate"
needs = ["tests"]
text = "Ship the fix to {repo}?"

[[steps]]
id = "tell"
kind = "notify"
needs = ["ship"]
to = "boss"                    # or "owner"
text = "The fix to {repo} shipped."
```

The top level takes `name` (lowercase letters, digits, `-` and `_`, starting with a letter, at most 64), `description`, `inputs`, `steps` (1 to 50) and `schedule`, and nothing else: an unknown key anywhere is refused, so a misspelt field never passes silently. A definition is at most 64 KiB.

Each input has `description`, `required` (default false) and `default`. A run's input values are strings of at most 2000 characters, at most 20 of them. `{name}` in a task's `text` and `done_when`, a gate's `text` or a notice's `text` is replaced with the input's value; a placeholder naming no input is refused at proposal. Inputs never reach a check: a check's argv, cwd and environment are exactly what the owner approved.

Every step has an `id`, a `kind` and `needs`, the ids of the steps it waits on. Steps that wait on each other in a loop are refused.

| Kind | Fields | Passes when |
|---|---|---|
| `task` | `to`, `text`, `done_when`, `checks` (check step ids), `max_attempts` (1 to 10, default 3) | its session reports it done and every check it lists passes |
| `check` | `host`, `argv` (a list of strings, never a shell string), `cwd` (absolute), `env` (variable names), `timeout` (1 to 3600 seconds, default 300) | the runner reports exit 0 |
| `gate` | `text` | the owner approves it |
| `notify` | `to` (`owner`, a title or id, or a table), `text` | its message is posted |

A task's `to` is a session's title or id, or a table of `name`, `provider`, `workspace` and `role` (`ha-management-orchestrator`) that the session must all match, among the live sessions that have the task tools. A name or a role must match exactly one session; a provider or workspace alone takes the one heard from most recently. A task that finds no session fails its step, and so its run.

A check listed by a task belongs to it: its `needs` is the task alone (filled in when left out), it runs each time the task is reported done, and no other step lists it. A check no task lists is a step of its own: it runs once when its needs pass, and fails its run when it fails.

## Approval

A definition is stored by the SHA-256 digest of its canonical form: the parsed definition, defaults filled in, as JSON with sorted keys and no spaces. Comments and layout do not change the digest; any change to what runs does. Digests are shown as `sha256:<hex>`.

A session proposes a definition with `bridge_flow_propose`, and the owner can propose one from the panel. The same text proposed again is the same proposal. Nothing of a proposal runs: starting it is refused while it awaits approval. The owner approves it by sending back the digest they read, and the broker checks the stored text still hashes to it. A changed definition is a new digest, a new proposal, and needs approval again; when it is approved, the earlier approved version of the name is retired, and its open runs finish on the text they started with. Rejecting a proposal keeps it as rejected. Revoking an approved definition cancels its open runs.

Approving a definition and deciding a gate are the owner's alone. The broker takes either from the owner's browser (ingress, or the pairing cookie with its CSRF token) or from an owner device token the owner has allowed to decide gates in the panel's Flows view. A binding token, a service token and a runner token are refused, and so is an allowed device token when the call declares itself from a session (`Estate-Client` of `claude`, `codex`, `opencode` or `antigravity`): no session decides a gate, even through an owner device token it holds. A device cannot allow itself; only the owner's browser allows or stops one.

## A run

Starting a run checks its inputs, creates the group `Flow: <name>` owned by the owner with the broker and the starter as members, and starts every step that needs nothing. The run's events are in that conversation: `flow.started`, `flow.step` for each change of a step's state, `flow.check_queued`, `flow.check_claimed`, `flow.check_finished`, `flow.task_sent_back`, `flow.gate_decided`, `flow.check_requeued` and `flow.ended`.

A step is `pending`, `running`, `checking` (a task reported done whose checks run), `waiting` (a gate), `passed`, `failed` or `cancelled`. The first step that fails ends the run `failed` with that step's reason; the run is `done` when every step has passed. The owner can cancel a run, which cancels its live tasks and queued checks.

The Flows panel shows the current check attempt as `Queued for` its host until a runner claims it, then as `Running on` that host. The summary shows a task's initial assignee when the assignment is recorded in the step. Details retain the check history.

A task step is a delegated task (Delegated tasks in duplex_broker/DOCS.md) whose requester is the broker. The assignee gets the ordinary `task_assigned` notice and works with the task tools, but no session can cancel a flow's task; only the owner can, which fails the step. When the assignee reports done, the task's checks are queued. If one fails and attempts remain, the task goes back to `working` and the assignee gets a `task_rework` notice with the check, its exit and the end of its output, and the next attempt's checks run on the next report. On the last attempt a failed check fails the step. A task reported failed fails its step at once.

A gate waits, and the owner is told in the broker's notices to the owner. The owner approves or rejects it with an optional note; a rejection fails the run.

A notice to the owner goes to the broker's notices to the owner. A notice to a session is posted in the run's conversation with kind `flow_notify`, and the session is added to it. When a run ends, its starter, if a session, gets a `flow_ended` notice, and the owner is told when a run fails.

With a `schedule`, the broker starts a run at each matching minute, in UTC, using the inputs' defaults, so a scheduled flow needs a default for every input. Day of month and day of week, both restricted, match either, as cron does. A scheduled run that cannot start is reported to the owner.

## The runner

```
DUPLEX_FLOW_RUNNER_TOKEN=<token> duplex flow runner --broker http://homeassistant.local:8790
duplex flow runner --broker <url> --token-file ~/.config/duplex/runner.token [--interval 10] [--once]
```

The owner issues a runner token for one host in the Flows view (`POST /api/flows/runners`). It is shown once; the broker keeps only its hash, and the owner can revoke it. The runner reads it from `DUPLEX_FLOW_RUNNER_TOKEN` or the file `--token-file` names, never from its arguments. It asks the broker which host its token serves, then every `--interval` seconds (default 10) claims that host's queued checks one at a time; `--once` runs what is queued and exits.

For each claim the runner verifies, itself, that the definition is approved (or retired, for a run already open), that its text hashes to the digest the owner approved, and that the claimed step is a check for this host. The command is read from that verified text alone. Anything that does not verify is refused back to the broker, which fails the run with the runner's reason, and nothing runs. The broker makes the same checks before it hands a check out, so a definition changed in the broker's database is refused at both ends.

A check runs as its argv, without a shell, in its `cwd`, with an environment holding only the variables its `env` names, copied from the runner's own environment (never the runner token). At its timeout the runner kills it and what it started. Once it exits, the runner waits at most five seconds for its output to close, so a process it left behind holding the output does not hold the report. Its stdout and stderr together, the last 64 KiB, are redacted of anything shaped like a credential and reported with the exit code. The broker keeps the last 16000 characters. A check claimed but not reported within its timeout plus two minutes goes back to the queue.

The runner trusts the broker's word on which digest the owner approved; it guards against a definition that changed after approval, not against a broker that lies.

## Sessions

| Tool | What |
|---|---|
| `bridge_flow_propose` | `source`: a TOML definition. Returns its id, digest and state. |
| `bridge_flow_start` | `name`, `inputs` (an object of strings). Returns the run. |
| `bridge_flow_status` | `run_id`: one run with its steps and checks; with none, the flows the session may start, its proposals and the runs it started. `field` and `offset` page a long result. |

A session reads a run it started or works in. It cannot approve, decide a gate, cancel a run or run a check: no tool and no adapter route does those.

| Adapter route (binding token) | Body | Answer |
|---|---|---|
| `POST /api/adapter/flows/definitions` | `source` | 201 or 200 (the same text again) definition |
| `POST /api/adapter/flows/start` | `name`, `inputs`? | 201 run; 403 while it awaits approval; 404 when no flow has the name; 422 for missing or unknown inputs |
| `GET /api/adapter/flows` | | `{flows, proposals, runs}` |
| `GET /api/adapter/flows/runs/{id}` | | the run, to its starter or a session with a task in it |

## The owner

The panel's Flows view lists runs with their steps, checks and events and decides gates; starts a flow; lists definitions with their source and digest and approves, rejects or revokes them; proposes a definition; issues and revokes runner tokens; and allows or stops devices deciding gates. Its routes are in docs/owner-api.md under Flows.

## Data

Schema 27 adds `flow_definitions` (name, digest, source, canonical text, state, approved digest, who decided, next scheduled run), `flow_runs`, `flow_steps`, `flow_checks`, `flow_runners` (host, token hash, revoked) and `devices.decides_gates`.
