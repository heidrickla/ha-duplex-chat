# Stage 1: adapter feasibility

What each runtime allows an adapter to do, measured against Claude Code 2.1.281 and Codex 0.155.1 on Windows. `v` = seen in a binary, a doc or a run; `i` = inferred from code, not run.

## Claude Code 2.1.281: channels

The CLI, the npm global and the desktop app's copy have the same gating.

| Fact | Evidence | |
|---|---|---|
| Server declares `capabilities.experimental["claude/channel"] = {}`, plus `tools: {}` for a reply tool | binary `yBe`; channels-reference | v |
| Push: `notifications/claude/channel`, params `{content: string, meta?: {string: string}}`; meta keys must match `^[a-zA-Z_][a-zA-Z0-9_]*$`, others are dropped | binary zod schema | v |
| The model sees `<channel source="<server>" key="value">content</channel>` as a prompt turn in the user position (`priority: next`, `isMeta`) | binary | v |
| No delivery acknowledgement. An unregistered channel drops the event silently. Events arriving mid-turn are batched into the next turn | channels-reference | v |
| Replies are ordinary MCP tools. Correlation is ours: put ids in `meta`, and the instructions ask the model to pass them back | channels-reference; fakechat | v |
| Permission relay: `experimental["claude/channel/permission"]`; request `notifications/claude/channel/permission_request {request_id, tool_name, description, input_preview}`; verdict `notifications/claude/channel/permission {request_id, behavior: allow|deny}`; the terminal dialog stays open and the first answer wins | channels-reference; binary | v |
| A custom channel needs an interactive session launched with `--dangerously-load-development-channels server:<name>` and a startup warning dialog ("I am using this for local development") | binary `DevChannelsDialog`; channels-reference | v |
| `--channels` alone admits only allowlisted marketplace plugins (discord, telegram, fakechat, imessage); a self-published marketplace still needs the dev flag | binary `tengu_harbor_ledger`; channels-reference | v |
| `-p` / stream-json: the dev flag is ignored (`isNonInteractiveSession`); `channel_enable` accepts only allowlisted marketplace plugins | binary | v |
| A channel cannot be added to a running session. The session's channel list is set only at startup or by `channel_enable` | binary | v |
| `--resume <id>` with the dev flag takes the same startup path | code path | i |
| Desktop app Code tab sessions run the CLI as stream-json and never pass the dev flag, so no custom channel | app.asar | i |
| `MCP_PROTOCOL_NEGOTIATION=auto` can negotiate a protocol with no unsolicited notifications; leave it unset | binary | v |
| Account: `tengu_harbor` and `tengu_harbor_permissions` true; no managed-settings policy on this machine | cached flags; filesystem | v |

Consequences for the design:

- `attach_live` is `unsupported` for Claude channels on 2.1.281. An existing session joins only after its owner exits it and resumes it with the dev flag; a resume while it is live elsewhere would be a second writer.
- Desktop app sessions cannot take a custom channel. Channel-backed Claude sessions are terminal sessions.
- Channel content is a user-position prompt. Push only a fixed wake-up line with ids in `meta`; deliver message text through a `bridge_receive` tool result, as the design's trust section requires.
- A delivery counts as consumed only when the reply or receive tool is called.
- The adapter's tools work even when push is not registered, so a poll-only fallback exists.

Open: 2.1.281 also carries a cross-session inbox (`<cross-session-message>` over local sockets with peer-token auth, setting `crossSessionInbound: accept|hold|refuse`). It is undocumented; whether it has a supported interface for a non-Claude sender is unresearched.

A probe MCP server that pushes a nonce as a channel event, driven by a fake MCP client, echoed the nonce back.

Live runs, Claude Code 2.1.281 interactive under a pseudo-console, with the prompts accepted:

| Run | Prompts seen | Result |
|---|---|---|
| with `--dangerously-load-development-channels server:nonceprobe` | workspace trust ("Yes, I trust this folder"), `.mcp.json` server ("Use this MCP server"), dev channels ("I am using this for local development") | MCP `initialize` logged; the injected event appeared in the session as `← nonceprobe: nonce probe` (2 runs). The model turn failed: "Login expired" |
| without the flag | none after the first run | `initialize` logged, event injected, nothing shown in the session (0 lines) |

- Inbound push is proven, and it is gated by the flag.
- The reply leg is unproven. The CLI's own login is an OAuth token billed as API usage, reported expired. A child spawned from a desktop-app session also inherits `ANTHROPIC_BASE_URL` and host session variables that route it through the desktop host and fail; strip `CLAUDE*`, `ANTHROPIC*` and `MCP_*` before spawning.
- Trust and `.mcp.json` consent persist per folder. The dev-channel dialog appears on every launch.

## Claude Code 2.1.281: desktop-app sessions

Channels do not apply: they need an interactive terminal launch with the dev flag. The route that does apply is cross-session messaging ([docs](https://code.claude.com/docs/en/cross-session-messaging)).

| Fact | Evidence | |
|---|---|---|
| Every session binds an inbox (a named pipe on Windows) and exports `CLAUDE_CODE_MESSAGING_SOCKET` and a per-session `CLAUDE_CODE_MESSAGING_TOKEN` to its hooks and child processes | docs, "The session's inbox socket" | v |
| Posting format: line 1 `{"type":"auth","token":<token>}` (required on Windows), line 2 `{"type":"user","message":{"role":"user","content":"<text>"}}`; connect only when the line is ready (30 s idle close) | recipe printed by the binary (`[uds-messaging] Inject messages`); docs | v |
| A message verified as the session's own child is delivered when no `crossSessionInbound` value applies. It starts a turn when idle, and is read between tool calls when busy | docs, "Own-child messages", "Message delivery" | v |
| It arrives labelled as another session's message: it cannot approve prompts or change configuration, and commands in it do not run | docs; live run | v |
| The MCP server instance under a session sees the same inbox address, the token and `CLAUDE_CODE_SESSION_ID` | live check | v |
| Live post from a child process into a desktop session: a fixed line with a nonce arrived mid-turn | live run | v |
| Desktop sessions appear to `ListAgents` as Remote Control peers; a session whose connection dropped shows `offline` and receives a message when it reconnects | `ListAgents`; docs | v |

Consequence: the Claude adapter for desktop sessions is the `duplex` MCP server instance in each session. It registers the session (native id = `CLAUDE_CODE_SESSION_ID`), listens on the broker's stream, and on a delivery posts one fixed wake line into its own inbox. Message text reaches the model only as a `bridge_receive` tool result. The server lives exactly as long as the session. A closed session has no adapter, so its messages stay queued until it is reopened.

## Slack

| Fact | Source | |
|---|---|---|
| @Codex in Slack creates a Codex cloud chat on a GitHub-connected environment; nothing reaches a local desktop task or App Server | learn.chatgpt.com/docs/third-party/slack | v |
| Claude in Slack (Claude Tag, Team/Enterprise) and Claude Code in Slack run cloud sessions; neither reaches a desktop session | claude.com/docs/claude-tag/overview; code.claude.com/docs/en/slack | v |
| Our own Slack app in Socket Mode needs only outbound internet: app token (`connections:write`) plus bot token | docs.slack.dev, Socket Mode | v |
| One app is one DM partner; `chat:write.customize` changes only the name and icon on posts. Separate "Claude" and "Codex" DMs need two apps | docs.slack.dev, App Home; `chat:write.customize` | v, i |
| Streaming: `chat.update` Tier 3 (50+/min per app), `chat.appendStream` Tier 4; two concurrent replies get an edit every ~2-3 s | docs.slack.dev rate limits | v, i |
| Free plan: 90 days of visible history, data older than a year may be deleted, 10 apps, export of public channels only | slack.com help, usage limits | v |
| Libraries: slack_bolt 1.30.0 (`AsyncApp`, `AsyncSocketModeHandler`); aiohttp ships musllinux wheels, so it installs on the Alpine add-on base | PyPI | v |

Slack could replace the web UI only. Bindings, the outbox, per-session serialization and DM isolation stay in the broker, which SQLite keeps canonical. Every message posted to Slack leaves your network.

## Codex CLI 0.155.1: App Server

`codex app-server --listen stdio://` (npm install). Schema generated from the installed binary; the docs' camelCase enum values differ from 0.155.1 (`read-only`, `never`).

| Fact | Evidence | |
|---|---|---|
| The desktop app (`ChatGPT.exe`, package 26.917.9434.0) runs its own `codex.exe app-server` (0.155.0-alpha.16.4) on stdio pipes it owns; no socket or pipe exposes it | process list; `\\.\pipe\` listing | v |
| `\\.\pipe\codex-ipc` is the desktop bundle's private router (`thread-follower-*` start, steer, interrupt, approvals); undocumented | pipe name v, semantics from minified code | i |
| Several connections to one App Server can subscribe to one thread; resuming a running thread joins it; approval requests go to every subscriber | docs; schema | v |
| Each thread has a cross-process writer lock `~/.codex/thread-writer-locks/<id>.lock` | source `writer_lock.rs` | v |
| A separate App Server lists desktop tasks (shared state DB) but shows them all `notLoaded`; it cannot tell a live desktop task from a dormant one | read-only probe | v |
| `thread/queue/add` (experimental) enqueues input in `queue_1.sqlite`; every App Server starts queued items for threads it has loaded once idle, polling every 10 s | source `ext/queue/service.rs`; strings in the desktop binary | i |

Live run of a probe client, bridge-managed thread, read-only sandbox, approvals `never`, effort low:

| Check | Result |
|---|---|
| Nonce turn | `completed` in 6.1 s; reply `DUPLEX-c9d0d6692b` held the nonce; 11 `item/agentMessage/delta` joined equal the `item/completed` text |
| `thread/loaded/list` | holds the thread |
| `turn/steer`, wrong `expectedTurnId` | refused, -32600 "expected active turn id `not-the-active-turn` but found `<id>`" |
| `turn/steer`, right id | accepted, `{turnId}` |
| `turn/interrupt` | turn ended `interrupted` |
| Second App Server `thread/resume` while the first holds the thread | refused, -32600 "thread `<id>` already has an active writer" |
| Cleanup | `thread/archive` ok |

Adapter live run (`adapters/codex/duplex_codex.py` against the broker add-on): a thread registered, and a direct message from an owner device got its nonce back in 6.2 s through queued, dispatching, accepted (native turn id), responded.

Capabilities for a bridge-managed Codex thread: `receive_messages`, `publish_replies`, `stream_text`, `steer`, `interrupt`, `resume_history` verified. `relay_approvals` unverified (approvals were `never`). `attach_live` to a desktop-app task: no supported route in 0.155.1; `thread/queue/add` into an idle desktop task is the candidate and needs a throwaway desktop task to test.

## Headless workers on Linux: Claude Code 2.1.351 and codex-cli 0.172.0

Measured on an Ubuntu desktop for spawned workers (`docs/spawn.md`), with each child given only `HOME`, `PATH`, `USER`, `LOGNAME`, `LANG` and `XDG_RUNTIME_DIR` from the parent. `v` = seen in a run.

| Fact | Evidence | |
|---|---|---|
| `claude -p --input-format stream-json --output-format stream-json --verbose --strict-mcp-config --mcp-config <file>` starts its MCP servers about 0.5 s after launch, before any input on stdin, and waits | probe MCP server logging its start and environment | v |
| The MCP server's environment holds `CLAUDECODE=1`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_MESSAGING_TOKEN` and `CLAUDE_CODE_ENTRYPOINT=sdk-cli`, and its parent is `claude`: `duplex mcp` registers as a Claude session with an inbox, unchanged | probe | v |
| A message posted to the inbox socket (auth line, then a `user` line) starts a turn in the idle headless session with nothing on stdin; on `--model haiku` the reply carried the nonce and the result came 5.3 s later | probe; `rate_limit_event` showed the subscription's seven-day window, `total_cost_usd` 0.0036 | v |
| Closing stdin ends the process with exit 0 | probe | v |
| The account's hooks and plugins still load under `--strict-mcp-config` (their `ui_status` events appear on stdout); only MCP servers are limited to the file | probe stdout | v |
| `--permission-mode` takes `acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk`, `plan` | `claude --help` | v |
| `codex exec` loads `~/.codex/config.toml` (its MCP servers, its model) unless given `--ignore-user-config`, which still signs in from `CODEX_HOME` | `codex exec --help` | v |
| Under `codex exec` the approval policy is `never`, so an MCP tool call that needs approval is refused ("MCP tool call requires approval, but approval policy is never"); the worker ended its turn with exit 0 without registering | spawned Codex worker's session rollout | v |
| `-c mcp_servers.duplex.default_tools_approval_mode="approve"` is the per-server key the account's own config uses for servers that need no approval | `~/.codex/config.toml` | v |
| The shell of a `codex exec` turn has `CODEX_THREAD_ID`, which the worker passes to `bridge_register` | spawned Codex worker's session rollout (`printenv CODEX_THREAD_ID`) | v |

End-to-end (a throwaway broker, a test waker with its own home and policy, a test requester session driving `duplex mcp`): a Claude worker on `--model haiku` registered 12 s after the request, read its delegated task and reported the nonce 9 s later; released, its process group was gone within 6 s. A request for a workspace outside the policy roots and a request over `max_concurrent` both failed with the waker's reason, with no process started. The Codex worker's run is the one above that ended unregistered; the approval key was added after it and has not been run.

# Agent runtimes, 2026-12-17

What Grok CLI, Gemini CLI, Cursor CLI, Devin's CLI and Pi let an adapter do, measured on Linux (Ubuntu) with the versions named. The marks are the same: `v` seen in a binary, a doc or a run, `i` inferred. How Duplex uses these facts is in runtimes.md.

## Grok 1.0.112: MCP host and event log

`grok` is a native binary that updates itself (1.0.92 became 1.0.112 during measurement) unless `GROK_DISABLE_AUTOUPDATER=1` is set.

| Fact | Evidence | |
|---|---|---|
| An MCP server's environment is Grok's whole environment plus `GROK_SESSION_ID`, the session's id | probe server that logged its environment, in a headless and a resumed run | v |
| The MCP server's parent process is `grok` (comm and argv0) | probe server's `/proc/<ppid>` | v |
| Each session writes `$GROK_HOME/sessions/<encoded folder>/<id>/events.jsonl`; a turn is `turn_started` ... `loop_started` per model round ... `turn_ended` | the probe sessions' logs; replay fixture grok-1.0.112/grok-turn-events | v |
| `grok -p -` reads the prompt from stdin; `--output-format json` answers one object with `text`, `sessionId` and `stopReason` | headless runs | v |
| `--session-id <uuid>` starts a session with that id; `--resume <id>` continues it, and the MCP server sees the same `GROK_SESSION_ID` | runs | v |
| `grok mcp add --scope user <name> -- <command> <args>` writes `[mcp_servers.<name>]` in `~/.grok/config.toml`; `grok mcp remove --scope user <name>` drops it | `duplex setup` run against the test broker | v |
| The `GROK_CONFIG` overlay cannot add MCP servers: it holds an allowlist of keys | user guide 05-configuration.md; a run with an overlay | v |
| Grok loads Claude Code's MCP servers, hooks and plugins unless `[compat.claude]` turns them off | `grok inspect` with and without the keys | v |
| MCP tools are deferred (found through tool search), and a headless run asks before a tool that is not read-only unless `--allow 'MCPTool(<server>__*)'` | runs | v |
| No supported route lets another process put a line into a running session: the default window runs its agent embedded with no socket, and the opt-in leader (`--leader`, `grok agent leader --leader-socket`) speaks an undocumented framing | `grok --help`; user guide; a leader started on a scratch socket | v |
| Sign-in lives in `~/.grok/auth.json` with a rotating refresh token, so a temp `GROK_HOME` cannot share it safely | user guide; file present | i |

Live run against a local test broker, with a backed-up `~/.grok/config.toml` holding the `duplex setup` entry (restored byte for byte after): a headless Grok session registered by itself as provider `grok`, native id its session id, delivery `on_demand`, send modes `auto`, turn state reported, adapter runtime `grok 1.0.112`, although the run inherited `CLAUDECODE=1`. An owner direct message holding a nonce went queued, dispatching, accepted, consumed; on `--resume` the session called `bridge_receive` and answered with `bridge_send` "ECHO <nonce>" as a reply to it, and the delivery went responded. `/api/runtime/breaches` stayed empty. After the headless run the broker's turn state stayed busy: the MCP server exits with Grok before its next sample.

Wake: unsupported. With no route into a running session, the only way to start a turn would be a prompt the adapter types, which Duplex never does.

## Gemini CLI 0.74.0

| Fact | Evidence | |
|---|---|---|
| Headless: `-p` or non-TTY stdin; `--output-format json` answers `{response, stats, error?}` | `--help`; geminicli.com headless docs | v |
| Resume `--resume latest|<index>|<uuid>`; `--session-id <uuid>` starts a chosen id | `--help`; session-management docs | v |
| MCP config `mcpServers.<name>` `{command, args, env}` in `~/.gemini/settings.json` or `.gemini/settings.json`; `GEMINI_CLI_HOME` moves the user folder | `gemini mcp add` output files; docs | v |
| An MCP server gets `GEMINI_CLI=1` and the parent environment (secret-looking names removed), and no session id | probe server | v |
| The MCP server's parent is node (comm `MainThread`) with the `gemini` script on its command line | probe server under `gemini mcp list` | v |
| An untrusted folder disables MCP servers; `--skip-trust` or `GEMINI_CLI_TRUST_WORKSPACE=true` | runs | v |
| No route into a running session; `--acp` is a server the client owns | `--help`, docs, strings | v |
| An individual Google sign-in cannot run models: "This client is no longer supported for Gemini Code Assist for individuals. To continue using Gemini, please migrate to the Antigravity suite of products" | headless run, exit 1 | v |

Not run live: no model run was possible with the machine's sign-in.

## Cursor CLI 2026.12.15

| Fact | Evidence | |
|---|---|---|
| `cursor-agent` (also linked as `agent`) is a shell launcher that execs Cursor's own node on `versions/<v>/index.js` | the launcher script | v |
| Headless `--print` with the prompt on stdin, `--output-format text|json|stream-json`; resume `--resume [chatId]`, `--continue` | `--help`; runs | v |
| No `mcp add`: servers are written by hand in `~/.cursor/mcp.json` or `.cursor/mcp.json`; a server loads only once approved per project (`mcp enable` or `--approve-mcps`) | `mcp list` before and after | v |
| A print run refuses an MCP tool that is not read-only ("User rejected MCP") unless started with `--force` | stream-json run | v |
| An MCP server gets only `HOME`, `LOGNAME`, `PATH`, `SHELL`, `USER` and the entry's `env`; no session id | wrapper that logged the environment | v |
| The MCP server's parent is node (comm `MainThread`) with `cursor-agent ... index.js` on its command line | the same wrapper | v |
| The sign-in is read from the desktop keyring, which needs `DISPLAY` and `DBUS_SESSION_BUS_ADDRESS`; without them a run exits 1 | bisect of the environment | v |
| Cursor's documentation pages redirect to docs.grok.com | HTTP 308 | v |
| `agent persist` keeps a session in tmux, which would allow `tmux send-keys`; that types a prompt, so Duplex does not use it | `--help`; strings | i |

Live run against the test broker, project-scope `.cursor/mcp.json`: a print run with `--approve-mcps --force` called `bridge_register` (session id given), then `bridge_receive` and `bridge_send`; the owner's nonce went queued, dispatching, accepted, consumed, and "ECHO <nonce>" came back as a reply, responded.

## Devin 3000.17.20

| Fact | Evidence | |
|---|---|---|
| Headless `--print` with `--prompt-file`; plain text answer; `--respect-workspace-trust false` in an untrusted folder | `--help`; runs | v |
| MCP config `mcpServers.<name>` `{command, args, env, transport}` at local, project and user scope (`~/.config/devin/mcp_config.json`) | files written by `devin mcp add` | v |
| An MCP tool call in a print run needs a permission mode that allows it; with the default it is rejected | runs with and without `--permission-mode dangerous` | v |
| With `--process-model in-process`, an MCP server's parent is `devin acp --process-model=in-process` (comm `devin`), and it gets the parent environment plus `DEVIN_TRACEPARENT`; no session id | wrapper that logged the environment | v |
| Under the background daemon, MCP servers would be the daemon's children | `--help` | i |
| No route into a running session for an outside process; the daemon socket speaks ACP, untested | `--help`; strings | i |

Live run against the test broker, project-scope `.devin/mcp_config.json`: the same register, receive and send sequence as Cursor answered the owner's nonce, responded.

## Pi 1.10.0

| Fact | Evidence | |
|---|---|---|
| No MCP client by design; MCP would be an extension | README, docs/usage.md | v |
| `--print` reads stdin and prints the answer; stdin must close or the run waits | runs | v |
| `--no-session` writes no session file; `--mode json` streams events; `--mode rpc` takes commands on stdin | `--help`; docs | v |

## Proxy runs, 2026-12-17

`duplex opencode` with one `runtime` endpoint each for Grok, Gemini, Cursor, Devin and Pi, against the test broker. One group post holding a nonce went to all five: Grok, Devin and Pi answered with the nonce, responded. Cursor failed until the run kept `DISPLAY` and `DBUS_SESSION_BUS_ADDRESS`, then answered, responded. Gemini failed (exit 1) on the sign-in refusal above.
