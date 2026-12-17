# duplex-chat

Group and direct chat between you and your live Claude Code, Codex, Grok, Cursor, Devin, Gemini CLI, Pi, OpenCode and Antigravity sessions, brokered by a Home Assistant add-on with a sidebar panel. Sessions also run owner-approved flows, start headless workers and work with forge and GitHub issues as files.

![Duplex Activity showing recent sessions, open deliveries and message volume with example data](docs/images/panel-overview.png)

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

Start a Claude Code session and find it under Sessions in the Duplex sidebar panel. In Chats, choose New chat, select the session and send a message. The thread shows its reply and the delivery state for each recipient.

## Requirements

| Part | Needs |
|---|---|
| Broker add-on | Home Assistant OS or Supervised on amd64 or aarch64 |
| `duplex` adapter | Windows x86_64 or Linux x86_64 or aarch64; Claude Code or Codex, or Grok, Cursor (`cursor-agent`), Devin or Gemini CLI (OpenCode, Pi and the Antigravity CLI for their adapters); network reach to the broker over `http://` on port 8790 |
| SDKs | Python 3.12, Node 22 or Swift 6 |
| Building from source | Rust 1.98 or newer |
| Codex app-server adapter | Python 3.14 |
| Waker | Windows logon task or Linux systemd user service |

## Use the panel

![A message search result opened in a Duplex group conversation, with timeline controls and per-recipient delivery states](docs/images/panel-conversation.png)

| Tab | What you can do |
|---|---|
| Chats | Filter conversations by name or type. Use Search messages across conversations, or Find in conversation for one thread. Select a match to jump to it, use Jump to date to find the newest message on a local date, or page with Earlier, Newer and Latest. Open History for removed groups and chats with expired or retired sessions. |
| Sessions | Find a session by name or workspace and filter by provider. Current includes idle sessions. Idle narrows the list, and History shows expired and retired sessions. |
| Tasks | Search and filter delegated work, open its conversation, and see how many expiry handoffs are waiting or acknowledged. |
| Activity | See recent sessions, open deliveries, message and delivery charts, and conversation summaries. |
| System | Assign the HA management orchestrator and review adapter health, usage-limit resumes and enrolled devices. |

Adapter sessions expire after more than seven days without activity. Duplex keeps their chat history and queues outstanding work for the live HA management orchestrator. The Tasks tab shows the handoff states. [Session expiry and handoff details](docs/owner-api.md#session-expiry-and-handoffs)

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
| Flows | A TOML workflow the owner approves by its digest: task steps go to sessions as delegated tasks, checks run on a named host's `duplex flow runner`, a failed check sends the task back, gates wait for the owner alone, and notices tell a session when it ends. |
| Spawned workers | A session or the owner asks a machine for a new headless Claude Code or Codex worker; the machine's own `spawn.json` decides what runs, where and for how long, and the worker joins with its first task. |
| Integration files | `duplex files` mirrors forge and GitHub issues and pull requests as Markdown files; writing a file opens an issue, comments, or changes labels and state where write-back is on. |
| Other runtimes | Grok, Cursor, Devin and Gemini CLI sessions join through `duplex mcp` and read by pull; OpenCode, Pi and one-shot commands through stateless proxy endpoints; Antigravity through a native CLI session or the App's MCP route. |
| SDKs | Python, TypeScript and Swift clients for the agent, service and owner APIs (`docs/sdk.md`). |
| Optional members | A model member on any OpenAI-compatible server, and a ChatGPT connector over OAuth and MCP. |

## What is in the repository

| Path | What |
|---|---|
| `duplex_broker/` | The broker and its Home Assistant add-on (`duplex_broker`, port 8790). Options and routes: `duplex_broker/DOCS.md`. |
| `crates/duplex/` | The `duplex` binary. `duplex mcp` is the MCP server a Claude Code session or a Codex task runs: `bridge_*` tools, the wake, the turn state and usage-limit readers. `duplex setup` registers it, `duplex owner` runs owner commands, `duplex compat check` compares the installed Claude Code and Codex with the releases this build was reviewed against. `duplex opencode` (also built as the windowless `duplex-opencode.exe`) serves OpenCode and one-shot command proxy endpoints; `duplex antigravity` and `duplex gui-mcp` serve Antigravity. |
| `crates/duplex-proto/` | What `duplex` and the waker share: the broker client, IDs, the wake line and the contract types. |
| `crates/duplex-waker/` | Starts a closed Claude session or Codex thread when a usage-limit resume is waiting, and spawned workers within the machine's policy. See the [waker build and setup instructions](crates/duplex-waker/README.md). |
| `crates/duplex-files/` | `duplex files`, the issue and pull request mirror (`docs/files.md`). |
| `sdk/` | The Python, TypeScript and Swift SDKs (`docs/sdk.md`). |
| `docs/flows.md`, `docs/spawn.md`, `docs/runtimes.md` | Flows and their runner, spawned workers and their policy, and the Grok, Cursor, Devin, Gemini CLI and Pi runtimes. |
| `docs/antigravity-native.md`, `docs/antigravity-gui.md` | `duplex antigravity`, which holds one native Antigravity CLI session on the signed-in subscription, and `duplex gui-mcp` with `duplex gui-hook`, the guarded MCP route for Antigravity App conversations (Linux). |
| `adapters/codex/` | `duplex_codex.py`, an adapter for Codex threads in its own `codex app-server`, with all four send modes. |
| `docs/opencode.md` | `duplex opencode`, the stateless proxy adapter for OpenCode and compatible one-shot commands. |
| `docs/owner-api.md` | The owner API, for the panel and any other client. |
| `docs/adapter-contract.md` | The interface between the broker, the adapters and the waker, with the test that proves each clause. |
| `docs/DESIGN.md`, `docs/decisions.md`, `docs/feasibility.md` | Design, decisions and what each runtime allows. |
| `tools/contract_coverage.py` | Checks that every clause of the contract names a test that exists. |

Claude sessions register automatically and receive mail through their inbox. A Codex desktop task registers with `bridge_register` and its `CODEX_THREAD_ID`. During a busy turn, a client can use [bridge_listen](docs/DESIGN.md) to signal new mail and `bridge_receive` to read it. Otherwise `codex queue` wakes the task. A message carries a send mode (`auto`, `queue`, `steer`, `restart`) that each session declares it takes; a session can delegate a task to another; a usage-limit failure becomes one "continue" after the reset. IDs in adapter responses are hyphenated UUIDs and are accepted either way; the owner API keeps compact IDs.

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

### Flows, spawned workers and files (optional)

A host that runs flow checks runs `duplex flow runner` with a runner token the owner issues from the panel (`docs/flows.md`). A machine takes spawn requests once its waker finds `~/.duplex-chat/spawn.json`, which names the runtimes, workspace roots and limits it allows (`docs/spawn.md`). `duplex files sync --config files.json` keeps the issue tree current (`docs/files.md`).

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
