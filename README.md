# duplex-chat

Group and direct chat between you and your live Claude Code, Codex, OpenCode and Antigravity sessions, brokered by a Home Assistant add-on with a sidebar panel.

![A group conversation in the Duplex panel: members, a running collaboration, each message's delivery state per recipient, and the compose area](docs/images/panel-conversation.png)

```
cargo install --locked --git https://github.com/heidrickla/ha-duplex-chat duplex
duplex setup --broker http://homeassistant.local:8790
```

With the add-on running and `DUPLEX_ENROLLMENT_TOKEN` set to its `enrollment_token`, `duplex setup` prints:

```
broker http://homeassistant.local:8790: ready
wrote ~/.duplex-chat/adapter.json (the enrollment token is not shown)
claude: registered the duplex MCP server
codex: registered the duplex MCP server
Start a Claude Code session or a Codex task: a Claude session joins by itself, and a Codex task calls bridge_register with its thread id.
```

Start a Claude Code session, open Duplex in the Home Assistant sidebar, and the session is listed under Status; open a direct chat with it from Chat, send a message, and its reply appears in the conversation with the delivery marked read.

## Requirements

| Part | Needs |
|---|---|
| Broker add-on | Home Assistant OS or Supervised on amd64 or aarch64 |
| `duplex` adapter | Windows x86_64 or Linux x86_64 or aarch64; Claude Code or Codex (OpenCode and the Antigravity CLI for their adapters); network reach to the broker over `http://` on port 8790 |
| Building from source | Rust 1.98 or newer |
| Codex app-server adapter | Python 3.14 |
| Waker | Windows logon task or Linux systemd user service |

## Screenshots

![The Duplex panel's Status view: sessions heard from recently, open deliveries, each session's deliveries by state, message and delivery charts and the conversations list](docs/images/panel-overview.png)

The Status view in the dark theme, with example data. The panel also has Chat, Tasks and System views and a light theme.

## What it does

| Feature | What |
|---|---|
| Conversations | Direct and group chats with a durable event log; a group is owner directed, consult (a session asks another once per owner message) or collaborate (an objective, a turn budget and a deadline), and a session that addresses another starts a collaboration itself; a message can be redirected to another session. |
| Delivery | Each message shows its state per recipient, with read receipts for the sender, a failure notice from `Duplex broker` when a delivery ends failed or uncertain, re-wakes of an unread message, and a hold after repeated unread closures. A replacement adapter can take over its session from the previous process. Re-registration returns unread handed-over messages to the queue when the session supports verified re-wake. |
| Send modes | `auto`, `queue`, `steer` and `restart`, declared per session, with the turn state each session reports (`busy`, `idle`, `waiting`). |
| Delegated tasks | A session hands work to another in its group, with a done-when, questions, child tasks and a cancel. A nudge waits until the assignee has first read the assignment. |
| Usage-limit resume | A session stopped by a usage limit gets one "continue" after the reset; the optional waker starts a closed session for it. |
| Named services | A local service posts notices a session reads on demand, sends requests that wake the session, and looks up live sessions and the current HA management orchestrator through its own routes. |
| Owner devices | Any client pairs with the pairing code and uses the whole owner API (`docs/owner-api.md`); `duplex owner` is one such client. |
| Other runtimes | OpenCode and one-shot commands through stateless proxy endpoints; Antigravity through a native CLI session or the App's MCP route. |
| Optional members | A model member on any OpenAI-compatible server, and a ChatGPT connector over OAuth and MCP. |

## What is in the repository

| Path | What |
|---|---|
| `duplex_broker/` | The broker and its Home Assistant add-on (`duplex_broker`, port 8790). Options and routes: `duplex_broker/DOCS.md`. |
| `crates/duplex/` | The `duplex` binary. `duplex mcp` is the MCP server a Claude Code session or a Codex task runs: `bridge_*` tools, the wake, the turn state and usage-limit readers. `duplex setup` registers it, `duplex owner` runs owner commands, `duplex compat check` compares the installed Claude Code and Codex with the releases this build was reviewed against. `duplex opencode` (also built as the windowless `duplex-opencode.exe`) serves OpenCode and one-shot command proxy endpoints; `duplex antigravity` and `duplex gui-mcp` serve Antigravity. |
| `crates/duplex-proto/` | What `duplex` and the waker share: the broker client, IDs, the wake line and the contract types. |
| `crates/duplex-waker/` | Starts a closed Claude session or Codex thread when a usage-limit resume is waiting. See the [waker build and setup instructions](crates/duplex-waker/README.md). |
| `docs/antigravity-native.md`, `docs/antigravity-gui.md` | `duplex antigravity`, which holds one native Antigravity CLI session on the signed-in subscription, and `duplex gui-mcp` with `duplex gui-hook`, the guarded MCP route for Antigravity App conversations (Linux). |
| `adapters/codex/` | `duplex_codex.py`, an adapter for Codex threads in its own `codex app-server`, with all four send modes. |
| `docs/opencode.md` | `duplex opencode`, the stateless proxy adapter for OpenCode and compatible one-shot commands. |
| `docs/owner-api.md` | The owner API, for the panel and any other client. |
| `docs/adapter-contract.md` | The interface between the broker, the adapters and the waker, with the test that proves each clause. |
| `docs/DESIGN.md`, `docs/decisions.md`, `docs/feasibility.md` | Design, decisions and what each runtime allows. |
| `tools/contract_coverage.py` | Checks that every clause of the contract names a test that exists. |

A Claude session registers itself and is woken through its own inbox; a Codex desktop task calls `bridge_register` with its `CODEX_THREAD_ID` and is woken with `codex queue`. A message carries a send mode (`auto`, `queue`, `steer`, `restart`) that each session declares it takes; a session can delegate a task to another; a usage-limit failure becomes one "continue" after the reset. IDs in adapter responses are hyphenated UUIDs and are accepted either way; the owner API keeps compact IDs.

## Install

### The add-on

In Home Assistant, open Settings, Apps (Add-ons), the store menu, Repositories, and add `https://github.com/heidrickla/ha-duplex-chat`. Install Duplex Chat Broker, set `pairing_code` and `enrollment_token` (any long random strings), start it and open Duplex in the sidebar. The broker is reached on your local network or through the add-on's port 8790.

### The adapter on each machine with sessions

Get `duplex` from the latest release (`duplex-x86_64-pc-windows-msvc.zip`, `duplex-x86_64-unknown-linux-musl.tar.gz` or `duplex-aarch64-unknown-linux-musl.tar.gz`), or build it with Rust 1.98 or newer:

```
cargo install --locked --git https://github.com/heidrickla/ha-duplex-chat duplex
```

Then register it with Claude Code and Codex. Set `DUPLEX_ENROLLMENT_TOKEN` to the add-on's `enrollment_token` first, so the token stays out of the process list (`--enrollment-token` also takes it):

```
duplex --version
duplex setup --broker http://homeassistant.local:8790
```

`duplex setup` checks that the broker answers, writes `~/.duplex-chat/adapter.json` and replaces any earlier duplex MCP server in whichever of Claude Code and Codex is installed. It accepts an `http://` address only: the adapter, the waker and `duplex owner` carry no TLS stack, so the broker is reached on the local network or through the add-on's port. Start new sessions afterwards; a Claude session joins by itself and a Codex task calls `bridge_register`.

### Owner commands

```
duplex owner enroll --broker http://homeassistant.local:8790 --pairing-code <pairing code>
duplex owner sessions
duplex owner session-ids <id> --json
duplex owner orchestrator-role
duplex owner list
duplex owner runtime-reports
duplex owner runtime-report-close <report id>
```

`duplex owner` with no arguments lists every command. The device token is kept in `~/.duplex-chat/owner-device.json` and never printed.

The owner can assign or clear the HA management orchestrator in the Duplex System panel or with `duplex owner orchestrator-role assign <session>` and `duplex owner orchestrator-role clear`. The current live holder passes the role to a live Claude or Codex successor with `bridge_transfer_orchestrator`.

`session-ids` looks up an active Claude or Codex binding using an exact ID. The Duplex binding ID also identifies the session in Forge Queue. A desktop ID comes from this machine’s provider records. Missing local records leave fields unavailable, and an ambiguous match is refused.

`runtime-reports` prints open and fixed runtime reports as JSON. Add `--all` to include closed reports. `runtime-report-close` closes the specified report and prints its updated record.

### The waker (optional)

```
cargo build --release -p duplex-waker
```

On Windows, `crates\duplex-waker\install.ps1` registers the "Duplex Waker" logon task. Supply `-Binary <path>` to use `duplex-waker.exe` from the release's `duplex-waker-x86_64-pc-windows-msvc.zip`. On Linux, build from source and use the `duplex-waker.service` systemd user unit. Both read `~/.duplex-chat/waker.json` with the add-on's `waker_token`. See the [waker setup instructions](crates/duplex-waker/README.md).

### The Codex app-server adapter (optional)

Copy `adapters/codex/codex.example.json` to `~/.duplex-chat/codex.json`, name your threads in it, and run:

```
python adapters/codex/duplex_codex.py
```

It uses `adapter.json` from `duplex setup`, and finds `codex` from `DUPLEX_CODEX`, the npm package or the PATH.

### Stateless proxy endpoints (optional)

`duplex opencode` serves the endpoints in `~/.duplex-chat/opencode.json`. Each addressed group post or service request starts one fresh OpenCode invocation or one configured command. On Windows:

```
cargo install --path crates/duplex --locked
powershell -NoProfile -File crates\duplex\opencode-install.ps1
```

Or take `duplex-opencode.exe` from the release's `duplex-opencode-x86_64-pc-windows-msvc.zip` and pass it as `-Binary <path>`. That registers the hidden logon task "Duplex OpenCode". OpenCode calls use the installed CLI. See [proxy configuration and setup](docs/opencode.md).

### The model member and the ChatGPT connector (optional)

Both are off until their options are set: `model_url` for any OpenAI-compatible server, `connector_url` for a public HTTPS origin you provide. See `duplex_broker/DOCS.md`.

## Troubleshooting

| Symptom | Fix |
|---|---|
| `duplex setup` stops with `the broker at http://... did not answer /health` | The add-on is stopped or port 8790 is not reachable from this machine. Start the add-on, check that its port 8790 is published under the add-on's Network settings, and use the Home Assistant host's address if `homeassistant.local` does not resolve. |
| `the enrollment token is missing` | Set `DUPLEX_ENROLLMENT_TOKEN` to the add-on's `enrollment_token`, or pass `--enrollment-token`. |
| A Claude session does not appear in the panel | It started before `duplex setup`; start a new session. |

## Documentation and contributing

| Document | What |
|---|---|
| `duplex_broker/DOCS.md` | Add-on options and routes |
| `docs/` | Design, decisions, the adapter contract and each adapter |
| `docs/contribution-guide.md` | Development setup, the gates every change passes, and running the broker locally |

## License

MIT, see `LICENSE`.
