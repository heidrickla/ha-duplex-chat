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

The rest are the add-on's options in upper case with a `DUPLEX_` prefix (`DUPLEX_OWNER_NAME`, `DUPLEX_MODEL_URL` and so on; `duplex_broker/DOCS.md`).

## Screenshots

The README images come from a local broker holding example sessions and conversations, owner name `Pat`, captured headless at 1440 pixels wide in the dark theme. They show no real sessions, paths or names.
