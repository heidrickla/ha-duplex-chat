"""Writes schema16-0.15.4.sql: a database as the 0.15.4 broker (commit 2345b7b) leaves it, with a request
stored before schema 17 gave services their kind. Run it with that broker's source first on the path:

    git archive 2345b7b duplex_broker/src | tar -x -C <dir>
    PYTHONPATH=<dir>/duplex_broker/src python make_schema16.py <out.sql>

The owner's message is taken into a running turn (accepted, the session busy), and a service's request
waits queued behind it, stored in auto mode as 0.15.4 stored every request.
"""

from __future__ import annotations

import sqlite3
import sys
import tempfile
from contextlib import closing
from pathlib import Path

from duplex_broker import __version__
from duplex_broker.store import SCHEMA_VERSION, Actor, Store

CAPABILITIES = {"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"]}


def main(out: Path) -> None:
    assert (__version__, SCHEMA_VERSION) == ("0.15.4", 16), "run this with 2345b7b's broker on the path"
    with tempfile.TemporaryDirectory() as scratch:
        path = Path(scratch) / "broker.db"
        clock = iter(float(1_800_000_000 + i) for i in range(10_000))
        store = Store(path, now=lambda: next(clock), owner="owner")
        binding, _ = store.register_binding("codex", "thread-1", "worker", "/work", "local", CAPABILITIES)
        direct = store.open_direct("owner", binding.id)
        store.post_message(Actor.user("owner"), direct.id, "owner-1", "the owner's plan")
        claimed = store.claim_next(binding.id, binding.lease_generation)
        assert claimed is not None
        store.transition(claimed[0].id, binding.id, binding.lease_generation, "accepted", "turn-1")
        store.set_turn_state(binding.id, "busy", None)
        store.post_request("forge-queue", binding.id, "req-1", "review the brief")
        store.close()
        with closing(sqlite3.connect(path)) as db:
            out.write_text("\n".join(db.iterdump()) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
