# duplex-waker

A background program that starts a closed Claude session or Codex thread when the broker lists a usage-limit resume. On Windows it runs as the "Duplex Waker" logon task. Linux uses a systemd user unit. With no waker running, a resume waits for the session to open.

It holds one credential, its own broker token, and acts only on a request the broker lists. Contract: `GET /api/waker/requests` and `POST /api/waker/requests/{id}/started` (`docs/adapter-contract.md`).

## What it does

Every 30 s:

| Step | Detail |
|---|---|
| List | `GET /api/waker/requests` with `Authorization: Bearer <token>`. Unreachable or refused: nothing is started; one log line when the outage begins, one when it ends. |
| Check | Ids are letters, digits and hyphens only, `reason` is `limit_resume`, and `provider` is `claude` or `codex`. A Claude session counts as closed only if its registry is readable, no live process matches the record's process ID and start time, and no running Claude Code process names the session ID on its command line. An unreadable registry or process skips the start. A start the waker made for the session that still runs also skips it. The check runs before resolving the route and again immediately before launch. |
| Start | The route for the provider (below), with no window. |
| Watch | Every second during a Claude run, the waker reads the command lines of other Claude Code processes. If another process opens that session or the check fails, it kills the child and reports `ok: false` with `the session was opened while the waker ran it`. The Codex command ends when it queues the line. |
| Report | `POST .../{id}/started` with `ok`, `route` and `detail` (at most 300 characters). A skip is `ok: false` with `detail` `session is live`. A run can have two reports, its start and then its kill. Each report carries `report_id`, `<request id>:<waker start>:<n>`: the waker process's creation time in UTC milliseconds and the report's 1-based number among that request's reports in this process, the same on every retry. The broker keeps one record per id and answers a repeat as taken, so a report whose answer was lost and is sent again is kept once, and a restarted waker never reuses an earlier process's id. The reports for a request go out in the order they happened: one the broker did not take is retried each poll, before the next listing, and a later report waits behind it, so a kill report never replaces or overtakes a start report. The request is not started again while any of its reports waits. A 4xx refusal drops only that report; a report still not taken after 24 h is dropped with the reports behind it. |

## Routes

| Provider | Route name | Command | Done when |
|---|---|---|---|
| claude | `claude-print-resume` | `claude -p --resume <session id> [--model <model>] "<wake line>"` in the request's `workspace` | still running, or exited 0, 5 s after the start |
| codex | `codex-queue-resume` | `codex queue --thread <thread id> --message "<wake line>" --resume` | exited 0 within 60 s. A resume warning reports failure unless an existing writer holds the thread and can drain its queue. |

- The wake line is the session adapter's own (`duplex_proto::wake::wake_line`, one constant for both): session id and message id only. The adapter in the started session registers, claims the queued delivery and reads it through `bridge_receive`.
- Windows uses the latest Claude Code executable installed by Claude Desktop, then `%USERPROFILE%\.local\bin\claude.exe` or `PATH`. It looks for the vendored npm `codex.exe` before `PATH`.
- Linux looks in `~/.local/bin` and then the absolute directories on `PATH` for both commands. Its Claude route uses the native `claude` executable so the waker can identify an opening process before Claude writes its registry record. A Claude Desktop record can supply the model for a matching CLI session under `$XDG_CONFIG_HOME/Claude` or `~/.config/Claude`. Linux compares the Claude registry's `procStart` with each PID's start ticks in `/proc`. Set `CLAUDE_CONFIG_DIR` to an absolute path when Claude uses a custom registry.
- Children have no stdin, and Windows uses `CREATE_NO_WINDOW`. The waker reads a bounded Codex stderr diagnostic to detect an unsuccessful resume and reports a fixed description.
- The launch allowlists in `src/launch.rs` pass the paths and settings needed for the provider’s subscription sign-in. Inherited API keys and tokens are removed. MCP servers that take a token from the environment start without it.

## Spawned workers

When `spawn.json` exists in the waker's home, the waker also takes requests for new headless Claude Code or Codex workers on this machine (`docs/spawn.md`). Every 5 s it polls `POST /api/waker/spawns/poll` with its host name and a summary of its policy, judges each request against the policy (runtime, workspace inside a root after resolving symlinks and `..`, `max_concurrent`, `max_per_day`), and fails one outside it with the reason before anything starts. For one inside it, it claims the request, writes the worker's adapter config with the one-time spawn token into `spawns/<id>/`, starts the worker with the launch allowlist's environment, and reports its process id. It stops a worker on release, after `idle_minutes` idle between turns or after `lifetime_minutes`, and reports one that exits by itself or that the broker lists but this waker does not hold. Its code is in `src/spawn.rs` and `src/spawn/`.

## What you see

Nothing on screen: no window, no focus change. A Claude session started this way shows the turn (the wake line, `bridge_receive`, the reply) in the desktop app the next time the session opens there. A Codex thread runs the line in the local app-server daemon.

## Files

| Path | What |
|---|---|
| `~/.duplex-chat/waker.json` | `{"broker_url": "http://<broker>:8790", "token": "<the broker's waker_token>", "host": "<optional spawn host name>"}`. Read at start and every 30 s until valid. Only `http://` is accepted. |
| `~/.duplex-chat/waker.log` | UTC events for starts, skips, failures, reports, outages and child exits. Rotates past 1 MB. |
| `~/.duplex-chat/waker.lock` | Linux kernel lock held for the waker's lifetime. Keep this file in place while the service runs. |
| `~/.duplex-chat/spawn.json` | The machine's spawn policy (`docs/spawn.md`). Absent: no spawn requests are taken. |
| `~/.duplex-chat/spawn-starts.json` | When workers were started in the last 24 h, for `max_per_day`. |
| `~/.duplex-chat/spawns/<id>/` | A running worker's adapter config (with its spawn token) and MCP config, mode 0700; removed when the worker ends. |
| `DUPLEX_WAKER_HOME` | Alternate configuration, log and lock directory for an isolated broker. |

A second copy for the same waker home exits at once. Windows uses a named mutex and Linux uses a file lock.

## Build

From the repository root:

```powershell
cargo build --release -p duplex-waker
```

## Install, stop, remove

The broker side first: set the add-on option `waker_token`, then write `waker.json` with the same token.

### Linux

Use the same Unix account as the Claude and Codex sessions. Closed Codex threads require that account's local Codex app-server daemon. Install `target/release/duplex-waker` as `~/.local/bin/duplex-waker` and copy `duplex-waker.service` to `~/.config/systemd/user/`. Keep `waker.json` readable only by that account. Load and start the unit with `systemctl --user daemon-reload` and `systemctl --user enable --now duplex-waker.service`.

Check the unit with `systemctl --user status duplex-waker.service`. `duplex owner waker` shows the broker's start reports. A report records the launch attempt. The message's downstream receipt establishes whether the session actually read it.

When its work is idle, stop the unit with `systemctl --user stop duplex-waker.service` or disable future starts and stop it with `systemctl --user disable --now duplex-waker.service`. To uninstall, disable the unit, remove the unit and binary, then reload systemd. Keep the configuration and logs for rollback.

### Windows

| Task | Command (Windows PowerShell 5.1, from `crates\duplex-waker\`) |
|---|---|
| Install or update | `.\install.ps1`: copies the build to `%USERPROFILE%\.duplex-chat\bin`, registers the task `Duplex Waker` for the current user, starts it. `-XmlOnly` prints the task definition and changes nothing; `-TaskName`, `-InstallDir` and `-Binary` change the names and places |
| Stop now | `Stop-ScheduledTask -TaskName 'Duplex Waker'` (it starts again at the next logon) |
| Start now | `Start-ScheduledTask -TaskName 'Duplex Waker'` |
| Keep it stopped | `Disable-ScheduledTask -TaskName 'Duplex Waker'`, then stop it |
| State | `Get-ScheduledTask -TaskName 'Duplex Waker'`, `Get-Process duplex-waker` |
| Remove | `.\uninstall.ps1`: stops and unregisters the task, ends the process, deletes the binary; keeps `waker.json` and the log |

### Windows task definition

`install.ps1` writes the definition for `%USERDOMAIN%\%USERNAME%` and registers it as `\Duplex Waker`:

| Setting | Value |
|---|---|
| Trigger | At logon of the installing user |
| Runs as | The installing user, only when logged on (`InteractiveToken`), least privilege |
| Action | `%USERPROFILE%\.duplex-chat\bin\duplex-waker.exe`, in `%USERPROFILE%\.duplex-chat` |
| Hidden | yes |
| Time limit | none (`PT0S`) |
| On failure | restart every minute, up to 999 times |
| Instances | one (`IgnoreNew`) |
| Power | runs on battery, not stopped by going on battery or by idle end |

The task starts the waker outside any Claude session's job object, so a Claude desktop app update does not end it. The binary is built for the Windows subsystem: it has no console.

## Gates

From the repository root: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check`, `cargo build --release -p duplex-waker`. The tests use a local HTTP broker and a recording launcher. The environment test runs a real child for each route; the launch tests run real children, with `cmd.exe` copied under the `claude.exe` image name to play the desktop app opening the session. `tests/broker_it.rs` runs the waker against the broker app from this tree (`duplex_broker/src`, served by uvicorn); it is ignored by default and runs with `DUPLEX_BROKER_PYTHON` set to a Python holding the broker's dependencies: `cargo test --workspace -- --ignored`.
