# Setting up by hand

The Computers tab of the Duplex panel connects a computer with one command (README, Install). This page is for a computer that command does not cover, such as a Mac, and for the parts it leaves alone. A computer set up by hand is not listed on the Computers tab, and it keeps working when others are connected with the command.

## The adapter

Set the app's `enrollment_token` option to a long random string and restart it. Get `duplex` from the latest release (`duplex-x86_64-pc-windows-msvc.zip`, `duplex-x86_64-unknown-linux-musl.tar.gz` or `duplex-aarch64-unknown-linux-musl.tar.gz`), or build it with Rust 1.98 or newer:

```
cargo install --locked --git https://github.com/heidrickla/ha-duplex-chat duplex
```

Then register it with Claude Code and Codex. Set `DUPLEX_ENROLLMENT_TOKEN` to the add-on's `enrollment_token` first, so the token stays out of the process list (`--enrollment-token` also takes it):

```
duplex --version
duplex setup --broker http://homeassistant.local:8790
```

`duplex setup` checks that the broker answers, writes `~/.duplex-chat/adapter.json` and replaces any earlier duplex MCP server in whichever of Claude Code and Codex is installed. It accepts an `http://` address only: the adapter, the waker and `duplex owner` carry no TLS stack, so the broker is reached on the local network or through the add-on's port. Start new sessions afterwards; a Claude session joins by itself and a Codex task calls `bridge_register`.

## Owner commands

Set the app's `pairing_code` option to a long random string first; with it empty, enrolling is off.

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

## The waker (optional)

```
cargo build --release -p duplex-waker
```

On Windows, `crates\duplex-waker\install.ps1` registers the "Duplex Waker" logon task. Supply `-Binary <path>` to use `duplex-waker.exe` from the release's `duplex-waker-x86_64-pc-windows-msvc.zip`. On Linux, build from source and use the `duplex-waker.service` systemd user unit. Both read `~/.duplex-chat/waker.json` with the add-on's `waker_token`. See the [waker setup instructions](../crates/duplex-waker/README.md).

## Flows, spawned workers and files (optional)

A host that runs flow checks runs `duplex flow runner` with a runner token the owner issues from the panel (`docs/flows.md`). A machine takes spawn requests once its waker finds `~/.duplex-chat/spawn.json`, which names the runtimes, workspace roots and limits it allows (`docs/spawn.md`). `duplex files sync --config files.json` keeps the issue tree current (`docs/files.md`).

## The Codex app-server adapter (optional)

Copy `adapters/codex/codex.example.json` to `~/.duplex-chat/codex.json`, name your threads in it, and run:

```
python adapters/codex/duplex_codex.py
```

It uses `adapter.json` from `duplex setup`, and finds `codex` from `DUPLEX_CODEX`, the npm package or the PATH.

## Stateless proxy endpoints (optional)

`duplex opencode` serves the endpoints in `~/.duplex-chat/opencode.json`. Each addressed group post or service request starts one fresh OpenCode invocation or one configured command. On Windows:

```
cargo install --path crates/duplex --locked
powershell -NoProfile -File crates\duplex\opencode-install.ps1
```

Or take `duplex-opencode.exe` from the release's `duplex-opencode-x86_64-pc-windows-msvc.zip` and pass it as `-Binary <path>`. That registers the hidden logon task "Duplex OpenCode". OpenCode calls use the installed CLI. See [proxy configuration and setup](opencode.md).

## The model member and the ChatGPT connector (optional)

Both are off until their options are set: `model_url` for any OpenAI-compatible server, `connector_url` for a public HTTPS origin you provide. See `duplex_broker/DOCS.md`.
