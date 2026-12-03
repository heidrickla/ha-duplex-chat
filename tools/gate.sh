#!/usr/bin/env bash
# Runs one Python gate the way CI's Python job runs it: pytest, ruff, mypy or contract.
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
  *) echo "unknown gate: $1" >&2; exit 2 ;;
esac
