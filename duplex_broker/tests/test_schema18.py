"""Schema 18 gives each service request stored before it an answer deadline: its admission time plus the
window. The database is the broker at commit 780542a's own (0.15.6, schema 17), written by
data/make_schema17.py."""

from __future__ import annotations

import sqlite3
from contextlib import closing
from pathlib import Path

from duplex_broker.store import REQUEST_ANSWER_WINDOW, SCHEMA_VERSION, Store

DATA = Path(__file__).parent / "data" / "schema17-0.15.6.sql"
START = 1_800_000_000.0  # the fixture's clock when the first request was posted


class Clock:
    now = START + 2 * 3600

    def __call__(self) -> float:
        return self.now


def test_schema18_gives_each_stored_request_its_admission_time_plus_the_window(tmp_path: Path) -> None:
    path = tmp_path / "broker.db"
    with closing(sqlite3.connect(path)) as db:
        db.executescript(DATA.read_text(encoding="utf-8"))
        assert db.execute("SELECT version FROM schema_version").fetchone()[0] == 17
    clock = Clock()
    store = Store(path, now=clock, owner="owner")
    try:
        assert store.schema == SCHEMA_VERSION == 23
        with store._read() as db:
            deadlines = {
                r["client_message_id"]: r["answer_by"]
                for r in db.execute(
                    "SELECT m.client_message_id, d.answer_by FROM deliveries d"
                    " JOIN messages m ON m.id = d.message_id"
                )
            }
            binding_id, lease = db.execute(
                "SELECT id, lease_generation FROM session_bindings WHERE title = 'worker'"
            ).fetchone()
        assert deadlines == {
            "owner-1": None,
            "req-1": START + REQUEST_ANSWER_WINDOW,
            "req-2": START + 3600 + REQUEST_ANSWER_WINDOW,
        }
        assert store.request("forge-queue", "req-1")["state"] == "delivered"
        clock.now = START + REQUEST_ANSWER_WINDOW
        assert store.expire_requests() == 1
        assert store.request("forge-queue", "req-1")["state"] == "expired"
        claimed = store.claim_next(binding_id, lease)
        assert claimed is not None and claimed[1].client_message_id == "req-2"
    finally:
        store.close()
