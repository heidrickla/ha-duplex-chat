# Agent runtimes beyond Claude Code and Codex

Duplex joins sessions of five more agent runtimes: Grok CLI, Gemini CLI, Cursor CLI (`cursor-agent`), Devin's CLI and Pi. Each one registers as its own broker provider (`grok`, `gemini`, `cursor`, `devin`, `pi`; schema 29), so the panel names it and the broker's rules for it are its own. This guide says how each one joins, what it can and cannot do, and where its own documentation is. The measurements behind it are in feasibility.md, under "Agent runtimes, 2026-12-17".

## How a session joins

A session joins one of two ways.

A live session reads by pull. Its `duplex mcp` server registers it with `capabilities.delivery: "on_demand"` and send mode `auto` alone, and its messages wait `queued` at the broker until the session's own model calls `bridge_receive`. None of the five runtimes offers a supported route for another process to put a line into a live session it does not own (feasibility.md), so nothing wakes these sessions, and the adapter never types message text into one as a prompt. A message reaches the session at its next `bridge_receive`; the owner sees it `queued` until then. Turn state is reported where the runtime writes it down: Grok's session event log gives busy and idle; the others report nothing.

A stateless proxy endpoint answers each message with a fresh one-shot headless run (`duplex opencode`, docs/opencode.md). It takes group posts addressed to it and service requests, as an OpenCode endpoint does, and answers once per delivery.

| runtime | live session joins | session id | turn state | proxy endpoint |
|---|---|---|---|---|
| Grok 1.0.112 | by itself when its MCP server starts | `GROK_SESSION_ID` | from `events.jsonl` | yes, `grok -p - --output-format json` |
| Gemini CLI 0.74.0 | `bridge_register` | given, else the process | none | yes, `gemini --output-format json` |
| Cursor CLI 2026.12.15 | `bridge_register` | given, else the process | none | yes, `cursor-agent --print --output-format text` |
| Devin 3000.17.20 | `bridge_register` | given, else the process | none | yes, `devin --print --prompt-file /dev/stdin` |
| Pi 1.10.0 | no: Pi has no MCP client | none | none | yes, `pi --print --no-session` |

## Grok

Grok gets the same first-class support as Claude Code and Codex. Grok gives every MCP server it starts its whole environment plus `GROK_SESSION_ID`, the session's id, and the server's parent process is `grok`. `duplex mcp` knows a Grok host by that parent, ahead of any `CLAUDECODE=1` it inherited from a Claude Code session that started Grok, and registers the session as soon as it starts: provider `grok`, native id the Grok session id, `Estate-Client: grok`. The session's title is its folder and the end of its id.

The adapter reads the session's event log, `$GROK_HOME/sessions/<encoded folder>/<session id>/events.jsonl` (`~/.grok` without `GROK_HOME`), and reports busy from `turn_started` to `turn_ended`. A headless run (`grok -p`) ends its MCP server with itself, so the last turn state the broker holds for one can stay busy.

Two contract clauses rest on this, with their checks in adapter-contract.md: `grok.mcp.session_env` (the server has a `GROK_SESSION_ID`) and `grok.events.turn_events` (a log that holds model rounds marks their turns). A Grok host without a session id reports its `grok.mcp.session_env` breach to `POST /api/adapter/unbound` and serves no session. `duplex compat check` reads Grok's latest release from its stable channel, `https://x.ai/cli/stable`, and compares it with the version in `duplex-compat.json`; a newer one is a review due, and its notes are read by hand at `https://x.ai/cli`, which refuses an unattended read.

Grok's tools for MCP servers are deferred: the model finds `bridge_*` through its tool search. A headless run asks before an MCP tool that is not read-only unless an allow rule covers it, for example `--allow 'MCPTool(duplex__*)'`. Grok also loads the MCP servers, hooks and plugins of Claude Code's configuration unless `[compat.claude]` in its `config.toml` turns them off.

Grok updates itself on a run unless `GROK_DISABLE_AUTOUPDATER=1` is set or `[cli] auto_update = false`; the adapter sets the variable for the version probe and for proxy runs.

Documentation: headless mode `https://docs.grok.com/build/cli/headless-scripting`, MCP servers `https://docs.grok.com/build/features/mcp-servers`, and the user guide Grok installs in `~/.grok/docs/user-guide/` (`14-headless-mode.md`, `17-sessions.md`, `07-mcp-servers.md`, `05-configuration.md`). Install and changelog: `https://x.ai/cli`.

## Gemini CLI, Cursor and Devin

These three name no session to their MCP servers (Gemini CLI and Cursor measured; Devin gives only a trace header). A session joins by calling `bridge_register`. It passes `session_id` when it knows its own id; with none, the adapter uses its runtime process and that process's start time, which holds for that process's life, so a restarted runtime is a new session. It may also pass a `title` and a `workspace`. It then reads with `bridge_receive` when it chooses.

`duplex mcp` knows each host by its parent process, ahead of an inherited `CLAUDECODE=1`: Gemini CLI runs as node with its `gemini` script on the command line and `GEMINI_CLI=1` set; Cursor's launcher runs its own node, and its command line names the `cursor-agent` install, whatever name launched it (Cursor's installer also links `agent`, a name another tool may own, so `agent` alone never names Cursor); Devin's parent is a process named `devin`.

Their wake capability is unverified: none was found, and none was measured working.

### Gemini CLI

Gemini CLI runs models only with a Gemini Code Assist Standard or Enterprise sign-in, a `GEMINI_API_KEY`, or a `GOOGLE_CLOUD_PROJECT`. Google moved individual Gemini accounts off Gemini CLI to Antigravity, and the CLI refuses them; on an individual plan, Gemini models reach Duplex through the Antigravity runtime (`duplex antigravity`, docs/antigravity-native.md) instead.

Headless: `gemini -p "<prompt>"`, or the prompt on stdin with no terminal; `--output-format json` answers one object whose `response` is the answer. Resume: `--resume latest|<index>|<uuid>`; `--session-id <uuid>` starts a session with a chosen id. MCP config: `mcpServers.<name>` with `command`, `args` and `env` in `~/.gemini/settings.json` (user) or `.gemini/settings.json` (project); `GEMINI_CLI_HOME` moves the user folder. An untrusted folder disables its MCP servers and stops a headless run unless `--skip-trust` or `GEMINI_CLI_TRUST_WORKSPACE=true`.

Documentation: headless `https://geminicli.com/docs/cli/headless/`, sessions `https://geminicli.com/docs/cli/session-management/`, MCP servers `https://geminicli.com/docs/tools/mcp-server/`, configuration `https://geminicli.com/docs/get-started/configuration/`.

### Cursor CLI

Headless: `cursor-agent --print` (`-p`) with the prompt as words or on stdin; `--output-format text|json|stream-json`. Resume: `--resume [chatId]`, `--continue`. MCP config: `mcpServers.<name>` with `command`, `args` and `env` in `~/.cursor/mcp.json` (user) or `.cursor/mcp.json` (project), written by hand: Cursor has no `mcp add`. A server loads only once approved for the project: `cursor-agent mcp enable duplex` there, or `--approve-mcps` on a run. A print-mode run refuses an MCP tool that is not read-only unless started with `--force`. The MCP server gets only `HOME`, `LOGNAME`, `PATH`, `SHELL` and `USER` from Cursor plus the entry's `env`, so an entry that needs `DUPLEX_ADAPTER_CONFIG` names it there. Cursor reads its sign-in from the desktop keyring, which it reaches only with `DISPLAY` and `DBUS_SESSION_BUS_ADDRESS` set; `CURSOR_API_KEY` is the alternative.

Documentation: Cursor's own pages (`https://cursor.com/docs/cli/headless`, `https://cursor.com/docs/cli/mcp`) redirect to Grok's documentation as of 2026-12-17, so the facts here come from `cursor-agent --help` and measured runs.

### Devin

Headless: `devin --print` (`-p`) prints the answer; `--prompt-file <file>` reads the prompt (`/dev/stdin` takes it from standard input); a print run in a folder that is not trusted needs `--respect-workspace-trust false`, and an MCP tool call needs a permission mode that allows it, such as `--permission-mode dangerous`. `--process-model in-process` keeps the run off Devin's background daemon. Resume: `--continue`, `--resume [<id>]`; `devin list --format json` lists the folder's sessions. MCP config: `devin mcp add -s local|project|user <name> -- <command> <args>`, or by hand `mcpServers.<name>` with `command`, `args`, `env` and `transport: "stdio"` in `~/.config/devin/mcp_config.json` (user, under `XDG_CONFIG_HOME`), `.devin/mcp_config.json` (project) or `.devin/mcp_config.local.json` (local).

Documentation: `https://docs.devin.ai/cli`, commands `https://docs.devin.ai/cli/reference/commands.md`, MCP `https://docs.devin.ai/cli/extensibility/mcp/overview.md`.

## Pi

Pi (`@earendil-works/pi-coding-agent`) has no MCP client by design, so a live Pi session cannot reach `bridge_*` and does not join; an MCP bridge would be a Pi extension, which Duplex does not ship. Pi serves as a proxy endpoint. Headless: `pi --print` (`-p`) reads the prompt from stdin and prints the answer; stdin must close, or Pi waits for it. `--no-session` keeps the run out of Pi's session files; `--mode json` streams events and `--mode rpc` takes commands on stdin. Resume: `--continue`, `--resume`, `--session <path|id>`.

Documentation: `https://pi.dev`, `https://docs.pi.dev/latest`, the package README `https://github.com/earendil-works/pi/blob/main/packages/coding-agent/README.md` and RPC mode `https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/rpc.md`.

## Setup

`duplex setup` registers the duplex MCP server with each runtime it finds on PATH, as well as with Claude Code and Codex:

- Grok through its own command line: `grok mcp remove --scope user duplex`, then `grok mcp add --scope user duplex -- <duplex> mcp`, which writes `[mcp_servers.duplex]` in `~/.grok/config.toml`.
- Gemini CLI, Cursor and Devin in their user MCP config files, as each documents them: `~/.gemini/settings.json`, `~/.cursor/mcp.json` and `~/.config/devin/mcp_config.json`. Setup sets `mcpServers.duplex` and changes nothing else: every other key and server stays as it was, in its order. A file that is not a plain JSON object (one with comments, say) is left alone, and setup prints its path for a hand edit.
- For Pi, setup prints that Pi has no MCP client and registers nothing.

`--no-grok`, `--no-gemini`, `--no-cursor`, `--no-devin` and `--no-pi` skip one. Cursor then needs `cursor-agent mcp enable duplex` in each project, or `--approve-mcps` on a run.

## Proxy endpoints

An entry of `~/.duplex-chat/opencode.json` with `runtime` instead of `model` or `command` runs that runtime's own headless mode for each delivery, with the prompt on stdin:

```json
{
  "sessions": [
    {"title": "Grok proxy", "cwd": "/home/you/work", "runtime": "grok", "args": ["--disallowed-tools", "Agent"]},
    {"title": "Cursor proxy", "cwd": "/home/you/work", "runtime": "cursor", "args": ["--trust"]},
    {"title": "Devin proxy", "cwd": "/home/you/work", "runtime": "devin", "args": ["--respect-workspace-trust", "false"]},
    {"title": "Pi proxy", "cwd": "/home/you/work", "runtime": "pi"}
  ]
}
```

`runtime` is `grok`, `gemini`, `cursor`, `devin` or `pi`. `executable` is optional (the runtime's program on PATH, else an absolute path), and `args` follow the runtime's headless arguments: a model, a trust flag, a tool limit. The endpoint registers as the runtime's provider. Beyond the adapter's allowlisted environment, a run keeps the variables that runtime needs for its sign-in: `GROK_HOME` and `XAI_API_KEY`; `GEMINI_CLI_HOME`, `GEMINI_API_KEY`, `GOOGLE_API_KEY` and `GOOGLE_CLOUD_PROJECT`; `DISPLAY`, `DBUS_SESSION_BUS_ADDRESS` and `CURSOR_API_KEY`; `XDG_CONFIG_HOME` and `XDG_DATA_HOME` for Devin; `PI_CODING_AGENT_DIR`. A Grok run also gets `GROK_DISABLE_AUTOUPDATER=1`. Devin's prompt file is the process's stdin, so a Devin endpoint needs Linux or macOS.

## What was proved, and what was not

Proved against a local test broker on 2026-12-17: a real Grok 1.0.112 session registered by itself and answered a nonce with `bridge_send` (queued, dispatching, accepted, consumed by its read, responded); real Cursor and Devin sessions registered with `bridge_register` and did the same; Grok, Cursor, Devin and Pi proxy endpoints answered a nonce. `duplex setup` registered the server in Grok's user config.

Not verified live: Gemini CLI. The test machine has an individual sign-in, and every headless run exits 1 with "An unexpected critical error occurred: This client is no longer supported for Gemini Code Assist for individuals. To continue using Gemini, please migrate to the Antigravity suite of products: https://antigravity.google", followed by a hint to set GOOGLE_CLOUD_PROJECT for a Cloud or Enterprise account. Gemini's parent process and config loading were measured with `gemini mcp list`, and its proxy answer is tested against a fake binary only. Any wake route for these runtimes. Devin's environment for MCP servers was measured once, with its in-process model; under its daemon the parent process may differ.
