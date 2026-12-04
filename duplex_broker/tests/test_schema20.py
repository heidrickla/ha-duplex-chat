"""Schema 20 gives each session in a request's turn that request, so a turn that never ends holds the
requests behind it no longer than that request's deadline. The database is the live state at 0.15.8, with
sessions stuck behind expired requests, written by data/make_schema19.py with the 0.15.8 broker, on a copy."""

from __future__ import annotations

import sqlite3
from contextlib import closing
from pathlib import Path

from duplex_broker.store import REQUEST_ANSWER_WINDOW, SCHEMA_VERSION, Store

DATA = Path(__file__).parent / "data" / "schema19-0.15.8.sql"
START = 1_800_000_000.0  # the fixture's clock at the first hand-over
SWEPT = START + REQUEST_ANSWER_WINDOW + 600  # when the 0.15.8 sweep ended the first requests


class Clock:
    def __init__(self, now: float) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


def turn_requests(store: Store) -> dict[str, str | None]:
    """Each session's turn request, by title, as the client id of the request it names."""
    with store._read() as db:
        rows = db.execute(
            "SELECT b.title, m.client_message_id FROM session_bindings b"
            " LEFT JOIN deliveries d ON d.id = b.turn_request LEFT JOIN messages m ON m.id = d.message_id"
        ).fetchall()
    return {r["title"]: r["client_message_id"] for r in rows}


def snapshot(path: Path) -> list[tuple[object, ...]]:
    """Every row the step must leave alone: deliveries, events and the bindings' other columns."""
    with closing(sqlite3.connect(path)) as db:
        return [
            *db.execute("SELECT * FROM deliveries ORDER BY id"),
            *db.execute("SELECT * FROM events ORDER BY conversation_id, seq"),
            *db.execute(
                "SELECT id, turn_state, turn_state_at, turn_seq, lease_generation FROM session_bindings"
                " ORDER BY id"
            ),
        ]


def claim(store: Store, title: str) -> str | None:
    """What a claim hands the session now, by client id."""
    with store._read() as db:
        row = db.execute("SELECT id FROM session_bindings WHERE title = ?", (title,)).fetchone()
    binding = store.get_binding(row["id"])
    claimed = store.claim_next(binding.id, binding.lease_generation)
    return None if claimed is None else claimed[1].client_message_id


def test_schema20_releases_each_session_stuck_behind_an_ended_requests_turn(tmp_path: Path) -> None:
    path = tmp_path / "broker.db"
    with closing(sqlite3.connect(path)) as db:
        db.executescript(DATA.read_text(encoding="utf-8"))
        assert db.execute("SELECT version FROM schema_version").fetchone()[0] == 19
    before = snapshot(path)
    clock = Clock(SWEPT + 60)
    store = Store(path, now=clock, owner="owner")
    assert store.schema == SCHEMA_VERSION == 23
    # The last request handed over before each busy reading began, ended or not; none for a turn of the
    # session's own or a session that reads idle.
    assert turn_requests(store) == {
        "stuck": "s1",
        "two": "t2",
        "dispatching": "p1",
        "ownread": "o1",
        "owner": None,
        "joined": None,  # busy before j1 was handed into its turn
        "reader": None,
    }
    store.close()
    assert snapshot(path) == before
    store = Store(path, now=clock, owner="owner")
    # The sweep tells each released session once that its queue moves.
    assert store.expire_requests() == 0
    store.expire_requests()
    with store._read() as db:
        told = db.execute(
            "SELECT m.client_message_id FROM events e JOIN messages m ON m.id = e.message_id"
            " WHERE e.type = 'delivery.released' ORDER BY m.client_message_id"
        ).fetchall()
    assert [r[0] for r in told] == ["o2", "p2", "s2"]
    # Their requests ended past their deadlines, so the next goes out now; t2 is open until its own.
    assert [claim(store, t) for t in ("stuck", "dispatching", "ownread", "two", "owner")] == [
        "s2",
        "p2",
        "o2",
        None,
        None,
    ]
    clock.now = START + 1800 + REQUEST_ANSWER_WINDOW + 60
    assert claim(store, "two") == "t3"
    clock.now = START + 3600 + REQUEST_ANSWER_WINDOW
    for own, key in (("owner", "c"), ("joined", "j2")):
        assert claim(store, own) is None  # its own turn: the request waits for it and expires queued
        assert store.request("forge-queue", key)["state"] == "expired"
    store.close()
