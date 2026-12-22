# Contributing

Issues and pull requests are welcome. A change lands when every gate below passes; CI (`.github/workflows/ci.yml`, `.gitea/workflows/ci.yml`) runs the same commands. Commit messages follow Conventional Commits (`type(scope): description`).

## Set up

| Step | Command |
|---|---|
| Python venv | `cd duplex_broker`, then `uv venv --python 3.14 .venv` and `uv pip install --python .venv/bin/python -e ".[test]"` (`.venv/Scripts/python.exe` on Windows) |
| Rust | Rust 1.98 or newer, with `cargo-deny` for the advisory gate |

## Gates

`gates.toml` lists them for `ship land`; `bash tools/gate.sh <gate>` runs a Python gate with the venv in `DUPLEX_GATE_VENV` (default `$HOME/venvs/ha-duplex-chat`).

| Gate | Command, from the repository root |
|---|---|
| Python tests | `python -m pytest -c duplex_broker/pyproject.toml duplex_broker/tests adapters/codex` |
| Lint and format | `python -m ruff check duplex_broker adapters tools` and `python -m ruff format --check duplex_broker adapters tools` |
| Types | `python -m mypy --config-file duplex_broker/pyproject.toml duplex_broker/src duplex_broker/tests` |
| Contract coverage | `python tools/contract_coverage.py` |
| Rust | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked`, `cargo deny check` |
| Rust tests against the real broker | `cargo test --workspace -- --include-ignored` with `DUPLEX_BROKER_PYTHON` set to a Python that has `./duplex_broker` installed |
| Theme copy | `theme-sync check duplex_broker/src/duplex_broker/static/airgap-theme` from airgap-theme (`theme-sync copy` to update it) |

A new clause in `docs/adapter-contract.md` names the test that proves it for each implementer it binds; the contract coverage gate checks that the test exists.

## What is in the repository

| Path | What |
|---|---|
| `duplex_broker/` | The broker and its Home Assistant add-on (`duplex_broker`, port 8790). Options and routes: `duplex_broker/DOCS.md`. |
| `crates/duplex/` | The `duplex` binary. `duplex mcp` is the MCP server a Claude Code session or a Codex task runs: `bridge_*` tools, the wake, the turn state and usage-limit readers. `duplex connect` is what the Computers tab's command runs, `duplex setup` registers it by hand, `duplex owner` runs owner commands, `duplex compat check` compares the installed Claude Code and Codex with the releases this build was reviewed against. `duplex opencode` (also built as the windowless `duplex-opencode.exe`) serves OpenCode and one-shot command proxy endpoints; `duplex antigravity` and `duplex gui-mcp` serve Antigravity. |
| `crates/duplex-proto/` | What `duplex` and the waker share: the broker client, IDs, the wake line and the contract types. |
| `crates/duplex-waker/` | Starts a closed Claude session or Codex thread when a usage-limit resume is waiting, and spawned workers within the machine's policy. See the [waker build and setup instructions](../crates/duplex-waker/README.md). |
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

## Run the broker locally

```
DUPLEX_PAIRING_CODE=x DUPLEX_ENROLLMENT_TOKEN=y duplex_broker/.venv/bin/python -m duplex_broker
curl 127.0.0.1:8790/health
```

`/health` answers `{"ok":true,"version":"...","schema":...,"ready":true}`. Open `http://127.0.0.1:8790/` and pair with the code to use the panel.

Broker settings outside Home Assistant are environment variables:

| Variable | Default | Meaning |
|---|---|---|
| `DUPLEX_USER_AUTH` | `pairing` | `ingress`: trust only the Supervisor proxy; `pairing`: a browser pairs with the code |
| `DUPLEX_PAIRING_CODE` | empty (pairing off) | One code for browser pairing and device enrollment; five wrong tries lock an address for a minute |
| `DUPLEX_ENROLLMENT_TOKEN` | empty (registration off) | Adapters present it once to register and receive a per-binding token |
| `DUPLEX_TRUSTED_PROXIES` | `172.30.32.2` | Ingress proxy addresses, comma-separated |
| `DUPLEX_DATA_DIR` | `runtime` | Holds `broker.db` |
| `DUPLEX_HOST`, `DUPLEX_PORT` | `127.0.0.1`, `8790` | Listen address |
| `DUPLEX_RELEASES_URL` | this repository's GitHub releases | Where the panel's connect command downloads `duplex` from: `<url>/v<version>/` with the archives and `SHA256SUMS` |

The rest are the add-on's options in upper case with a `DUPLEX_` prefix (`DUPLEX_OWNER_NAME`, `DUPLEX_MODEL_URL` and so on; `duplex_broker/DOCS.md`).

## Release

The command on the Computers tab downloads the `duplex` program of the app's own version from the GitHub release `v<version>`. Home Assistant offers an update as soon as `main` holds the new version, so the release comes first:

1. Raise the version in `Cargo.toml` (three places), `Cargo.lock`, `duplex_broker/config.yaml`, `duplex_broker/pyproject.toml` and `duplex_broker/src/duplex_broker/__init__.py`, and give it a section in `duplex_broker/CHANGELOG.md`.
2. Push that commit as the tag `v<version>`, with `main` left where it is. `.github/workflows/release.yml` builds the programs and publishes the release with them, `SHA256SUMS` and the changelog section.
3. Once the release is published, move `main` to the same commit.

A manual run of the Release workflow builds the same archives without publishing them.

## Screenshots

The images in `docs/images` come from a local broker holding example sessions and conversations, owner name `Pat`, captured headless at 1440 pixels wide in the dark theme. They show no real sessions, paths or names.
