"""A notices conversation's delivery is never a request. Schema 19 ends each one a service's notices had
before schema 16 and gives the notice reason to each the broker ended as a request; the one request test
excludes a notices conversation, so no reader takes one for a request, and admission delivers none. The
database is the live state after the 0.15.6 deploy, written by data/make_schema18.py with the 0.14.0 and
0.15.6 brokers."""

from __future__ import annotations

import json
import sqlite3
from contextlib import closing
from pathlib import Path
from typing import Any

import pytest

from duplex_broker.store import (
    NOTICE_DELIVERED_BEFORE,
    OWNER_RETIRED,
    READ_UNANSWERED,
    REQUEST_ANSWER_WINDOW,
    REQUEST_EXPIRED,
    REREGISTERED,
    SCHEMA_VERSION,
    Actor,
    Store,
)

DATA = Path(__file__).parent / "data" / "schema18-0.15.6.sql"
START = 1_800_000_000.0  # the fixture's clock when the first notice was posted


class Clock:
    def __init__(self, now: float) -> None:
        self.now = now

    def __call__(self) -> float:
        return self.now


def rows(path: Path) -> dict[str, dict[str, Any]]:
    """Each delivery by its message's client id, with its conversation's kind."""
    with closing(sqlite3.connect(path)) as db:
        db.row_factory = sqlite3.Row
        return {
            r["client_message_id"]: dict(r)
            for r in db.execute(
                "SELECT m.client_message_id, c.kind, d.id, d.state, d.reason, d.answer_by, d.updated_at"
                " FROM deliveries d JOIN messages m ON m.id = d.message_id"
                " JOIN conversations c ON c.id = m.conversation_id"
            )
        }


def counts(path: Path) -> tuple[int, int]:
    with closing(sqlite3.connect(path)) as db:
        notices = db.execute("SELECT COUNT(*) FROM sender_notices").fetchone()[0]
        events = db.execute("SELECT COUNT(*) FROM events").fetchone()[0]
    return int(notices), int(events)


def test_schema19_ends_each_notice_delivery_and_leaves_every_request(tmp_path: Path) -> None:
    path = tmp_path / "broker.db"
    with closing(sqlite3.connect(path)) as db:
        db.executescript(DATA.read_text(encoding="utf-8"))
        assert db.execute("SELECT version FROM schema_version").fetchone()[0] == 18
    before = rows(path)
    # The live defect: schema 18 dated every notice, and the broker ended three of them as requests.
    notices = ("n1", "n2", "n3", "n4", "n5")
    assert {before[n]["kind"] for n in notices} == {"notices"}
    assert all(before[n]["answer_by"] is not None for n in notices)
    assert before["n1"]["state"] == "failed" and before["n1"]["reason"].startswith(REQUEST_EXPIRED)
    assert before["n3"]["state"] == "failed" and before["n3"]["reason"].startswith(READ_UNANSWERED)
    assert (before["n4"]["state"], before["n4"]["reason"]) == ("failed", OWNER_RETIRED)
    assert (before["n5"]["state"], before["n5"]["reason"]) == ("uncertain", REREGISTERED)
    assert before["n2"]["state"] == "accepted"
    assert (before["req-0"]["kind"], before["req-0"]["state"]) == ("direct", "failed")
    assert before["req-0"]["reason"].startswith(REQUEST_EXPIRED)
    assert before["req-1"]["state"] == "queued"
    sender_notices, events = counts(path)
    with closing(sqlite3.connect(path)) as db:
        binding_id, lease = db.execute(
            "SELECT id, lease_generation FROM session_bindings WHERE title = 'worker'"
        ).fetchone()

    clock = Clock(START + REQUEST_ANSWER_WINDOW + 60)
    store = Store(path, now=clock, owner="owner")
    try:
        assert store.schema == SCHEMA_VERSION == 23
        after = rows(path)
        # Each notice ended as a request keeps its end and its time, and says it was a notice.
        for n in ("n1", "n3", "n4"):
            assert (after[n]["state"], after[n]["reason"]) == ("failed", NOTICE_DELIVERED_BEFORE)
            assert after[n]["updated_at"] == before[n]["updated_at"]
        # The open one ends; one any delivery could have ended that way is left as it is.
        assert (after["n2"]["state"], after["n2"]["reason"]) == ("uncertain", NOTICE_DELIVERED_BEFORE)
        assert {k: v for k, v in after["n5"].items() if k != "answer_by"} == {
            k: v for k, v in before["n5"].items() if k != "answer_by"
        }
        assert all(after[n]["answer_by"] is None for n in notices)
        # The requests, the failed one and the queued one, are exactly as they were.
        assert after["req-0"] == before["req-0"] and after["req-1"] == before["req-1"]
        # One delivery.changed for each notice delivery changed, and the service is told of none.
        new_notices, new_events = counts(path)
        assert new_notices == sender_notices
        assert new_events == events + 4
        with closing(sqlite3.connect(path)) as db:
            changed = {
                (c["delivery_id"], c["state"], c["reason"])
                for c in (
                    json.loads(r[0])
                    for r in db.execute(
                        "SELECT payload FROM events WHERE type = 'delivery.changed' AND created_at = ?",
                        (clock.now,),
                    ).fetchall()
                )
            }
        assert changed == {
            (after["n3"]["id"], "failed", NOTICE_DELIVERED_BEFORE),
            (after["n4"]["id"], "failed", NOTICE_DELIVERED_BEFORE),
            (after["n1"]["id"], "failed", NOTICE_DELIVERED_BEFORE),
            (after["n2"]["id"], "uncertain", NOTICE_DELIVERED_BEFORE),
        }
        # With the notice out of flight, the request behind it goes out.
        claimed = store.claim_next(binding_id, lease)
        assert claimed is not None and claimed[1].client_message_id == "req-1"
    finally:
        store.close()


CAPABILITIES = {"receive_messages": "verified", "send_modes": ["auto", "queue", "steer"], "turn_state": True}


def notice_delivery(store: Store, state: str, answer_by: float | None) -> tuple[str, str, str]:
    """A notice with a delivery in `state`, reopened by hand as one from before schema 16 was:
    (binding, message, delivery)."""
    binding, _ = store.register_binding("codex", "thread-1", "worker", "/work", "local", CAPABILITIES)
    _, posted = store.post_notice("forge-queue", binding.id, "n1", "[forge-queue status data] built")
    assert posted.deliveries == ()
    with store._write() as db:
        db.execute(
            "INSERT INTO deliveries (id, message_id, binding_id, state, attempt, native_turn_id,"
            " lease_generation, seq, updated_at, answer_by) VALUES ('d1', ?, ?, ?, 1, NULL, ?, 1, ?, ?)",
            (posted.message.id, binding.id, state, binding.lease_generation, store._now(), answer_by),
        )
    return binding.id, posted.message.id, "d1"


def test_the_deadline_sweep_never_takes_a_notices_delivery_for_a_request(tmp_path: Path) -> None:
    clock = Clock(START)
    store = Store(tmp_path / "broker.db", now=clock, owner="owner")
    try:
        _, message_id, _ = notice_delivery(store, "consumed", START - 1)
        assert store.expire_requests() == 0
        assert [(d.state, d.reason) for d in store.deliveries_for(message_id)] == [("consumed", None)]
    finally:
        store.close()


def test_admission_never_delivers_a_notice_and_ends_one_that_comes_back(tmp_path: Path) -> None:
    clock = Clock(START)
    store = Store(tmp_path / "broker.db", now=clock, owner="owner")
    try:
        _, message_id, delivery_id = notice_delivery(store, "accepted", None)
        other, _ = store.register_binding("codex", "thread-2", "other", "/work", "local", {})
        with pytest.raises(AssertionError, match="delivers nothing"), store._write() as db:
            store._enqueue(db, message_id, other.id)
        with store._write() as db:
            assert not store.requeue_unanswered(db, delivery_id, "the run ended")
            answer_by = db.execute(
                "SELECT answer_by FROM deliveries WHERE id = ?", (delivery_id,)
            ).fetchone()[0]
        assert answer_by is None
        assert [(d.state, d.reason) for d in store.deliveries_for(message_id)] == [
            ("uncertain", NOTICE_DELIVERED_BEFORE)
        ]
    finally:
        store.close()


def test_a_reopened_notice_delivery_is_no_request_in_flight(tmp_path: Path) -> None:
    clock = Clock(START)
    store = Store(tmp_path / "broker.db", now=clock, owner="owner")
    try:
        binding_id, _, _ = notice_delivery(store, "accepted", None)
        # Taken into a running turn, it holds back only what may not join that turn; a request in flight
        # would hold back everything.
        direct = store.open_direct("owner", binding_id)
        store.post_message(Actor.user("owner"), direct.id, "o1", "an aside")
        lease = store.get_binding(binding_id).lease_generation
        claimed = store.claim_next(binding_id, lease)
        assert claimed is not None and claimed[1].client_message_id == "o1"
    finally:
        store.close()


def test_the_delivery_window_never_fails_a_reopened_notice_as_unanswered(tmp_path: Path) -> None:
    clock = Clock(START)
    store = Store(tmp_path / "broker.db", now=clock, owner="owner", delivery_gone_hours=1)
    try:
        _, message_id, _ = notice_delivery(store, "consumed", None)
        clock.now = START + 2 * 3600
        assert store.close_gone_deliveries() == 0
        assert [(d.state, d.reason) for d in store.deliveries_for(message_id)] == [("consumed", None)]
    finally:
        store.close()
