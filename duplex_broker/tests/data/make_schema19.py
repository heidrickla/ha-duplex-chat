"""Writes schema19-0.15.8.sql: a database as the live broker held it at 0.15.8 (commit 451405a, schema 19),
with sessions stuck in a turn when schema 20 arrives. One broker writes it, with its own source first on the
path:

    git archive 451405a duplex_broker/src | tar -x -C <old>
    python -I make_schema19.py <old>/duplex_broker/src <db> <out.sql>

Codex app-server sessions, each reporting its turn, and forge-queue's requests to them, each handed over
to a session that read idle:

- `stuck` took s1 (accepted) and read busy: s1's turn, which never ends; s2 waits behind it;
- `two` read t1 (consumed) and went idle, then took t2 half an hour later (accepted) and read busy; t3 waits;
- `dispatching` was handed p1, never confirmed it (dispatching), and read busy; p2 waits;
- `ownread` read o1 (consumed) and then read busy; o2 waits;
- `owner` read busy with no request handed to it (a turn of its own); c waits;
- `joined` read busy and was then handed j1 into that running turn, as 0.15.5 handed an auto-mode request
  (written here past the claim gate), and took it (accepted); the turn is its own, and j2 waits;
- `reader` read d (consumed) and reads idle.

Ten minutes past 24 hours after the first hand-over and the 0.15.8 sweep ends s1, t1, p1, o1, j1 and d
at their deadlines; every session still reads as it did, so s2, p2, o2, c and j2 stay queued behind a busy
turn, which is the defect schema 20 releases for the requests' turns. The waiting requests were sent an
hour after the first.
"""

from __future__ import annotations

import sqlite3
import sys
from contextlib import closing
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from duplex_broker.store import DeliveryState

CAPABILITIES = {
    "receive_messages": "verified",
    "send_modes": ["auto", "queue", "steer", "restart"],
    "turn_state": True,
}
START = 1_800_000_000.0
WINDOW = 24 * 3600  # the 0.15.8 broker's REQUEST_ANSWER_WINDOW


class Clock:
    def __init__(self, now: float) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


def main(source: Path, path: Path, out: Path) -> None:
    sys.path.insert(0, str(source))
    from duplex_broker import __version__  # the old broker's source
    from duplex_broker.store import SCHEMA_VERSION, Actor, Store

    assert (__version__, SCHEMA_VERSION) == ("0.15.8", 19), "run this with 451405a's broker"
    clock = Clock(START)
    store = Store(path, now=clock, owner="owner")
    titles = ("stuck", "two", "dispatching", "ownread", "owner", "joined", "reader")
    sessions = {
        t: store.register_binding("codex", f"thread-{t}", t, "/work", "local", CAPABILITIES)[0]
        for t in titles
    }
    seqs = dict.fromkeys(titles, 0)

    def reading(title: str, state: str) -> None:
        binding = sessions[title]
        seqs[title] += 1
        clock.now += 1
        with store._write() as db:
            store._write_turn_state(
                db, binding.id, state, None, lease=binding.lease_generation, seq=seqs[title]
            )

    def hand(title: str, key: str, *states: DeliveryState) -> None:
        binding = sessions[title]
        store.post_request("forge-queue", binding.id, key, f"review {key}")
        clock.now += 1
        claimed = store.claim_next(binding.id, binding.lease_generation)
        assert claimed is not None, key
        for state in states:
            clock.now += 1
            store.transition(claimed[0].id, binding.id, binding.lease_generation, state, f"turn-{key}")

    for title in titles:
        reading(title, "idle")
    hand("stuck", "s1", "accepted")
    reading("stuck", "busy")
    hand("two", "t1", "accepted", "consumed")
    reading("two", "busy")
    reading("two", "idle")
    hand("dispatching", "p1")
    reading("dispatching", "busy")
    hand("ownread", "o1", "accepted", "consumed")
    reading("ownread", "busy")
    reading("owner", "busy")
    reading("joined", "busy")
    joined = sessions["joined"]
    store.post_request("forge-queue", joined.id, "j1", "review j1")
    clock.now += 1
    with store._write() as db:
        j1 = db.execute("SELECT id FROM deliveries WHERE binding_id = ?", (joined.id,)).fetchone()["id"]
        store._set_state(db, j1, "dispatching", None, Actor.binding(joined.id), joined.lease_generation)
    clock.now += 1
    store.transition(j1, joined.id, joined.lease_generation, "accepted", "turn-j1")
    hand("reader", "d", "accepted", "consumed")
    clock.now = START + 1800
    hand("two", "t2", "accepted")
    reading("two", "busy")
    clock.now = START + 3600
    for title, key in (
        ("stuck", "s2"),
        ("two", "t3"),
        ("dispatching", "p2"),
        ("ownread", "o2"),
        ("owner", "c"),
        ("joined", "j2"),
    ):
        store.post_request("forge-queue", sessions[title].id, key, f"review {key}")
    clock.now = START + WINDOW + 600
    assert store.expire_requests() == 6, "the sweep ends s1, t1, p1, o1, j1 and d"
    for title in ("stuck", "dispatching", "ownread", "owner", "joined"):
        binding = sessions[title]
        assert store.claim_next(binding.id, binding.lease_generation) is None, f"{title} is held"
    store.close()
    with closing(sqlite3.connect(path)) as db:
        out.write_text("\n".join(db.iterdump()) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]))
