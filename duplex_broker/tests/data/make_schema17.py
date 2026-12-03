"""Writes schema17-0.15.6.sql: a database as the broker at commit 780542a (0.15.6, schema 17) leaves it, with
service requests stored before schema 18 gave each its answer deadline. Run it with that broker's source first
on the path:

    git archive 780542a duplex_broker/src | tar -x -C <dir>
    PYTHONPATH=<dir>/duplex_broker/src python make_schema17.py <out.sql>

One request is taken into a turn (accepted), a second waits queued behind it an hour later, and the owner's
message, which has no deadline, was answered.
"""

from __future__ import annotations

import sqlite3
import sys
import tempfile
from contextlib import closing
from pathlib import Path

from duplex_broker import __version__
from duplex_broker.store import SCHEMA_VERSION, Actor, Store

CAPABILITIES = {"receive_messages": "verified", "send_modes": ["auto", "queue"], "turn_state": True}
START = 1_800_000_000.0


class Clock:
    now = START

    def __call__(self) -> float:
        return self.now


def main(out: Path) -> None:
    assert (__version__, SCHEMA_VERSION) == ("0.15.6", 17), "run this with 780542a's broker on the path"
    with tempfile.TemporaryDirectory() as scratch:
        path = Path(scratch) / "broker.db"
        clock = Clock()
        store = Store(path, now=clock, owner="owner")
        binding, _ = store.register_binding("codex", "thread-1", "worker", "/work", "local", CAPABILITIES)
        lease = binding.lease_generation
        direct = store.open_direct("owner", binding.id)
        store.post_message(Actor.user("owner"), direct.id, "owner-1", "the owner's plan")
        claimed = store.claim_next(binding.id, lease)
        assert claimed is not None
        store.transition(claimed[0].id, binding.id, lease, "accepted", "turn-1")
        store.transition(claimed[0].id, binding.id, lease, "responded", "turn-1")
        store.post_request("forge-queue", binding.id, "req-1", "review the brief")
        claimed = store.claim_next(binding.id, lease)
        assert claimed is not None
        store.transition(claimed[0].id, binding.id, lease, "accepted", "turn-2")
        clock.now += 3600
        store.post_request("forge-queue", binding.id, "req-2", "review the plan")
        store.close()
        with closing(sqlite3.connect(path)) as db:
            out.write_text("\n".join(db.iterdump()) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
