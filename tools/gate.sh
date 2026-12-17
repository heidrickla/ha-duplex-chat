#!/usr/bin/env bash
# Runs one Python gate the way CI's Python job runs it: pytest, ruff, mypy, contract, sdk-python, sdk-ts or sdk-swift.
# Usage, from any checkout: bash tools/gate.sh <gate>. The venv is DUPLEX_GATE_VENV, default
# $HOME/venvs/ha-duplex-chat, with duplex_broker[test] installed; the checkout's own source is
# put first on the path so an installed copy of the broker never stands in for it.
set -euo pipefail
cd "$(dirname "$0")/.."
PY="${DUPLEX_GATE_VENV:-$HOME/venvs/ha-duplex-chat}/bin/python"
export PYTHONPATH="$PWD/duplex_broker/src${PYTHONPATH:+:$PYTHONPATH}"
case "${1:?gate name}" in
  pytest) "$PY" -m pytest -c duplex_broker/pyproject.toml duplex_broker/tests adapters/codex -q -p no:cacheprovider ;;
  ruff)
    "$PY" -m ruff check duplex_broker adapters tools
    "$PY" -m ruff format --check duplex_broker adapters tools
    ;;
  mypy) "$PY" -m mypy --config-file duplex_broker/pyproject.toml duplex_broker/src duplex_broker/tests ;;
  contract) "$PY" tools/contract_coverage.py ;;
  sdk-python)
    # The client tests start a real broker from the same venv (DUPLEX_BROKER_PYTHON) and must not skip it.
    cd sdk/python
    export PYTHONPATH="$PWD/src:$PYTHONPATH" DUPLEX_BROKER_PYTHON="$PY" DUPLEX_SDK_REQUIRE_BROKER=1
    "$PY" -m pytest -q -p no:cacheprovider
    "$PY" -m ruff check .
    "$PY" -m ruff format --check .
    "$PY" -m mypy --config-file pyproject.toml
    ;;
  sdk-ts)
    cd sdk/typescript
    export DUPLEX_BROKER_PYTHON="$PY" DUPLEX_SDK_REQUIRE_BROKER=1
    npm ci --ignore-scripts --no-audit --no-fund
    npm test
    ;;
  sdk-swift)
    export PATH="$HOME/.local/bin:$PATH" DUPLEX_BROKER_PYTHON="$PY" DUPLEX_SDK_REQUIRE_BROKER=1
    cd sdk/swift
    swift test
    ;;
  *) echo "unknown gate: $1" >&2; exit 2 ;;
esac
