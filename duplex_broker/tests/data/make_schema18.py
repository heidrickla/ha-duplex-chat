"""Writes schema18-0.15.6.sql: a database as the live broker held it after the 0.15.6 deploy (commit
f578647, schema 18), with status notices a service delivered before schema 16 stopped delivering them. Two
brokers write it in turn, each with its own source first on the path:

    git archive a98a971 duplex_broker/src | tar -x -C <old>
    git archive f578647 duplex_broker/src | tar -x -C <new>
    PYTHONPATH=<old>/duplex_broker/src python make_schema18.py old <db>
    PYTHONPATH=<new>/duplex_broker/src python make_schema18.py new <db> <out.sql>

The 0.14.0 broker (schema 15) stores notices from forge-queue, each in its notices-to-be conversation with a
session, all read (consumed) unless named otherwise:

- n3 to `worker` and n4 to `retiree`, two hours before the others;
- n5 to `rereg`, taken into a turn (accepted) and ended uncertain when that session registered again;
- n1 to `worker`, and n2 an hour later, taken into a turn (accepted).

The 0.15.6 broker upgrades the database to schema 18, which gives each notice an answer deadline, and then
treats them as requests: the owner retires `retiree`, which fails n4 as a read, unanswered request; its
delivery window (3 hours here) fails n3 the same way; it takes two real requests from forge-queue in the
owner's conversation with `worker`, both queued since n2 is in flight (req-0 dated an hour before n1, so its
deadline passes first, and req-1 half an hour before the sweep); and its deadline sweep fails req-0 and n1.
req-1 and n2 stay open, and n5 keeps its end.
"""

from __future__ import annotations

import sqlite3
import sys
from contextlib import closing
from pathlib import Path

from duplex_broker import __version__
from duplex_broker.store import SCHEMA_VERSION, Actor, Store

CAPABILITIES = {"receive_messages": "verified", "send_modes": ["auto", "queue"], "turn_state": True}
START = 1_800_000_000.0
WINDOW = 24 * 3600  # the 0.15.6 broker's REQUEST_ANSWER_WINDOW
SERVICE = Actor.user("forge-queue")  # before schema 17 a service was stored as a user


class Clock:
    def __init__(self, now: float) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


def old(path: Path) -> None:
    assert (__version__, SCHEMA_VERSION) == ("0.14.0", 15), "run this with a98a971's broker on the path"
    clock = Clock(START - 2 * 3600)
    store = Store(path, now=clock, owner="owner")
    sessions = {
        title: store.register_binding("codex", f"thread-{title}", title, "/work", "local", CAPABILITIES)[0]
        for title in ("worker", "retiree", "rereg")
    }
    store.open_direct("owner", sessions["worker"].id)

    def notice(title: str, client_id: str, last: str) -> None:
        binding = sessions[title]
        conversation = store.open_direct("forge-queue", binding.id)
        store.post_message(SERVICE, conversation.id, client_id, f"[forge-queue status data] {client_id}")
        claimed = store.claim_next(binding.id, binding.lease_generation)
        assert claimed is not None
        store.transition(claimed[0].id, binding.id, binding.lease_generation, "accepted", f"turn-{client_id}")
        if last == "consumed":
            store.transition(claimed[0].id, binding.id, binding.lease_generation, "consumed")

    notice("worker", "n3", "consumed")
    notice("retiree", "n4", "consumed")
    notice("rereg", "n5", "accepted")
    store.register_binding("codex", "thread-rereg", "rereg", "/work", "local", CAPABILITIES)
    clock.now = START
    notice("worker", "n1", "consumed")
    clock.now += 3600
    notice("worker", "n2", "accepted")
    store.close()


def new(path: Path, out: Path) -> None:
    assert (__version__, SCHEMA_VERSION) == ("0.15.6", 18), "run this with f578647's broker on the path"
    clock = Clock(START + 2 * 3600)
    store = Store(path, now=clock, owner="owner", delivery_gone_hours=3)
    with store._read() as db:
        ids = {r[0]: r[1] for r in db.execute("SELECT title, id FROM session_bindings")}
    store.retire_binding(Actor.user("owner"), ids["retiree"])
    assert store.close_gone_deliveries() == 1, "the delivery window fails n3 as a read, unanswered request"
    clock.now = START - 3600
    store.post_request("forge-queue", ids["worker"], "req-0", "review the plan")
    clock.now = START + WINDOW - 1800
    store.post_request("forge-queue", ids["worker"], "req-1", "review the brief")
    clock.now = START + WINDOW
    assert store.expire_requests() == 2, "the sweep fails req-0 and n1, past their deadlines"
    store.close()
    with closing(sqlite3.connect(path)) as db:
        out.write_text("\n".join(db.iterdump()) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1] == "old":
        old(Path(sys.argv[2]))
    else:
        new(Path(sys.argv[2]), Path(sys.argv[3]))
