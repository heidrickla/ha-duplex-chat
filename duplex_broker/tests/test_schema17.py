"""A request stored before schema 17 is a request like any other once the broker upgrades: the claim keeps it
a turn of its own, and only the broker answers it. The database is the 0.15.4 broker's own (commit 2345b7b),
written by data/make_schema16.py."""

from __future__ import annotations

import sqlite3
from contextlib import closing
from pathlib import Path

from duplex_broker.store import SCHEMA_VERSION, Actor, Store, is_request

DATA = Path(__file__).parent / "data" / "schema16-0.15.4.sql"


def upgraded(tmp_path: Path) -> Store:
    path = tmp_path / "broker.db"
    with closing(sqlite3.connect(path)) as db:
        db.executescript(DATA.read_text(encoding="utf-8"))
        assert db.execute("SELECT version FROM schema_version").fetchone()[0] == 16
        assert db.execute("SELECT COUNT(*) FROM messages WHERE actor_id = 'forge-queue'").fetchone()[0] == 1
    store = Store(path, owner="owner")
    assert store.schema == SCHEMA_VERSION
    return store


def test_a_request_stored_before_schema_17_is_a_turn_of_its_own_and_only_the_broker_answers_it(
    tmp_path: Path,
) -> None:
    store = upgraded(tmp_path)
    try:
        with closing(sqlite3.connect(tmp_path / "broker.db")) as db:
            binding_id, lease = db.execute(
                "SELECT id, lease_generation FROM session_bindings WHERE title = 'worker'"
            ).fetchone()
            request_id, request_mode, kind = db.execute(
                "SELECT id, mode, actor_kind FROM messages WHERE actor_id = 'forge-queue'"
            ).fetchone()
            owner_conversation, owner_delivery = db.execute(
                "SELECT m.conversation_id, d.id FROM messages m JOIN deliveries d ON d.message_id = m.id"
                " WHERE m.actor_id = 'owner'"
            ).fetchone()
        assert kind == "service", "schema 17 moved the request to its sender's kind"
        assert store.deliveries_for(request_id)[0].state == "queued"
        with closing(sqlite3.connect(tmp_path / "broker.db")) as db:
            assert db.execute("SELECT state FROM deliveries WHERE id = ?", (owner_delivery,)).fetchone() == (
                "accepted",
            )
        # Stored in auto mode while the owner's turn runs and the session declares steer: 0.15.4 handed it
        # over to join that turn. Now it waits for the turn to end.
        assert request_mode == "auto"
        assert store.claim_next(binding_id, lease) is None
        store.transition(owner_delivery, binding_id, lease, "responded")
        store.set_turn_state(binding_id, "idle", None)
        claimed = store.claim_next(binding_id, lease)
        assert claimed is not None and claimed[1].id == request_id
        with store._read() as db:
            assert is_request(db, claimed[1].id), "the request is a service's, by the one definition"
        store.transition(claimed[0].id, binding_id, lease, "accepted", "turn-2")
        # Nothing joins the request's turn, though the owner's message is auto and the session declares steer.
        store.set_turn_state(binding_id, "busy", None)
        store.post_message(Actor.user("owner"), owner_conversation, "owner-2", "an aside")
        assert store.claim_next(binding_id, lease) is None
        # An adapter's responded report is not an answer: the request stays delivered, unanswered.
        assert store.transition(claimed[0].id, binding_id, lease, "responded").state == "consumed"
        record = store.request("forge-queue", "req-1")
        assert (record["state"], record["answer"]) == ("delivered", None)
    finally:
        store.close()
