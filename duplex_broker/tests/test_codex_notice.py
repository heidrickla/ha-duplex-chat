"""A Codex adapter wakes its session with one notice at a time. The broker side of it: the claim says
whether the notice is outstanding, the wake ladder asks for no re-wake and does not close the delivery
meanwhile (for `NOTICE_GRACE` past its close time), a hand-over that waits behind the notice is `accepted`
with the reason `queued`, and the adapter says when a turn took the notice."""

from __future__ import annotations

import uuid
from pathlib import Path

from fastapi.testclient import TestClient

from duplex_broker.api import Settings, create_app
from duplex_broker.ladder import Policy, sweep, take_rewake
from duplex_broker.store import NOTICE_GRACE, Actor, Binding, Store

OWNER = Actor.user("owner")
ENROLL = "enroll-me"
POLICY = Policy(wake_timeout=300, rewake_interval=120, rewake_limit=3, hold_after=2)
REWAKE = {"receive_messages": "verified", "rewake": "verified"}


class Clock:
    def __init__(self) -> None:
        self.t = 1_000_000.0

    def __call__(self) -> float:
        return self.t


def bind(store: Store) -> Binding:
    binding, _ = store.register_binding("codex", uuid.uuid4().hex, "noticed", "w", "codex-queue", REWAKE)
    return binding


def dm(store: Store, binding: Binding, *texts: str) -> list[str]:
    conversation = store.open_direct("owner", binding.id)
    return [
        store.post_message(OWNER, conversation.id, uuid.uuid4().hex, text).deliveries[0].id for text in texts
    ]


def hand_over(store: Store, binding: Binding) -> str:
    claimed = store.claim_next(binding.id, binding.lease_generation)
    assert claimed is not None
    store.transition(claimed[0].id, binding.id, binding.lease_generation, "accepted", reason="queued")
    return claimed[0].id


def notice_at(store: Store, binding: Binding) -> float | None:
    with store._read() as db:
        row = db.execute("SELECT notice_at FROM session_bindings WHERE id = ?", (binding.id,)).fetchone()
    return None if row is None else row[0]


def test_no_rewake_is_asked_and_nothing_expires_while_the_notice_is_outstanding(tmp_path: Path) -> None:
    clock = Clock()
    store = Store(tmp_path / "b.db", now=clock)
    session = bind(store)
    first, second = dm(store, session, "first", "second")
    hand_over(store, session)
    store.set_notice(session.id, session.lease_generation, True)
    sweep(store, POLICY, "owner")  # the deadlines
    # Every re-wake of the ladder falls due while the notice waits in the thread: none is asked for.
    clock.t += POLICY.wake_timeout
    for _ in range(POLICY.rewake_limit):
        assert sweep(store, POLICY, "owner") == 0
        assert take_rewake(store, session.id, session.lease_generation) is None
        clock.t += POLICY.rewake_interval
    # Past its close time a turn may still be running the notice: the delivery is not expired.
    conversation = store.open_direct("owner", session.id).id
    clock.t += POLICY.window
    assert sweep(store, POLICY, "owner") == 0
    assert not [e for e in store.events_after(OWNER, conversation) if e.type == "delivery.expired"]
    # A notice the adapter no longer reports lets the close run, and the queue moves on.
    store.set_notice(session.id, session.lease_generation, False)
    assert sweep(store, POLICY, "owner") == 1
    expired = [e for e in store.events_after(OWNER, conversation) if e.type == "delivery.expired"]
    assert [e.payload["delivery_id"] for e in expired] == [first]
    assert expired[0].payload["rewakes_asked"] == 0
    claimed = store.claim_next(session.id, session.lease_generation)
    assert claimed is not None and claimed[0].id == second
    store.close()


def test_a_notice_older_than_the_grace_no_longer_defers_the_close(tmp_path: Path) -> None:
    clock = Clock()
    store = Store(tmp_path / "b.db", now=clock)
    session = bind(store)
    (first,) = dm(store, session, "first")
    hand_over(store, session)
    store.set_notice(session.id, session.lease_generation, True)
    sweep(store, POLICY, "owner")
    clock.t += POLICY.window + NOTICE_GRACE - 1
    assert sweep(store, POLICY, "owner") == 0
    clock.t += 1
    assert sweep(store, POLICY, "owner") == 1
    conversation = store.open_direct("owner", session.id).id
    expired = [e for e in store.events_after(OWNER, conversation) if e.type == "delivery.expired"]
    assert [e.payload["delivery_id"] for e in expired] == [first]
    store.close()


def test_a_cleared_notice_lets_the_ladder_ask_for_a_rewake(tmp_path: Path) -> None:
    clock = Clock()
    store = Store(tmp_path / "b.db", now=clock)
    session = bind(store)
    (first,) = dm(store, session, "first")
    hand_over(store, session)
    store.set_notice(session.id, session.lease_generation, True)
    sweep(store, POLICY, "owner")
    clock.t += POLICY.wake_timeout
    assert sweep(store, POLICY, "owner") == 0
    store.set_notice(session.id, session.lease_generation, False)
    clock.t += POLICY.rewake_interval
    assert sweep(store, POLICY, "owner") == 1
    due = take_rewake(store, session.id, session.lease_generation)
    assert due is not None and (due[0].id, due[0].rewakes) == (first, 1)
    store.close()


def test_the_claim_carries_the_notice_and_a_registration_resets_it(tmp_path: Path) -> None:
    clock = Clock()
    store = Store(tmp_path / "b.db", now=clock)
    body = {
        "provider": "codex",
        "native_id": "n",
        "title": "noticed",
        "workspace": "w",
        "endpoint_ref": "codex-queue",
        "capabilities": REWAKE,
    }
    with TestClient(create_app(store, Settings(enrollment_token=ENROLL, collaboration_sweep=3600))) as client:
        enroll = {"authorization": f"Bearer {ENROLL}"}
        r = client.post("/api/adapter/register", headers=enroll, json=body)
        session = store.get_binding(r.json()["binding"]["id"])
        auth = {"authorization": f"Bearer {r.json()['token']}"}
        assert notice_at(store, session) is None
        client.post("/api/adapter/claim", headers=auth, json={"notice": {"pending": True}})
        first = notice_at(store, session)
        assert first == clock.t
        clock.t += 30
        client.post("/api/adapter/claim", headers=auth, json={"notice": {"pending": True}})
        assert notice_at(store, session) == first, "the time the broker first heard of it stays"
        client.post("/api/adapter/claim", headers=auth, json={})
        assert notice_at(store, session) == first, "a claim that says nothing of it changes nothing"
        client.post("/api/adapter/claim", headers=auth, json={"notice": {"pending": False}})
        assert notice_at(store, session) is None
        client.post("/api/adapter/claim", headers=auth, json={"notice": {"pending": True}})
        assert notice_at(store, session) is not None
        # A registration starts the session over: its old notice is not carried.
        again = client.post(
            "/api/adapter/register",
            headers=enroll,
            json={**body, "current_token": auth["authorization"].split()[1]},
        )
        assert again.status_code == 201
        assert notice_at(store, session) is None
    store.close()


def test_a_hand_over_waiting_behind_the_notice_is_accepted_as_queued_and_taken_once(tmp_path: Path) -> None:
    clock = Clock()
    store = Store(tmp_path / "b.db", now=clock)
    body = {
        "provider": "codex",
        "native_id": "n",
        "title": "noticed",
        "workspace": "w",
        "endpoint_ref": "codex-queue",
        "capabilities": REWAKE,
    }
    with TestClient(create_app(store, Settings(enrollment_token=ENROLL, collaboration_sweep=3600))) as client:
        r = client.post("/api/adapter/register", headers={"authorization": f"Bearer {ENROLL}"}, json=body)
        session = store.get_binding(r.json()["binding"]["id"])
        auth = {"authorization": f"Bearer {r.json()['token']}"}
        (first,) = dm(store, session, "first")
        assert client.post("/api/adapter/claim", headers=auth).json()["delivery"]["id"] == first
        # Handed over but not yet accepted: no notice holds it, so nothing was taken.
        assert client.post(f"/api/adapter/deliveries/{first}/taken", headers=auth).status_code == 409
        r = client.post(
            f"/api/adapter/deliveries/{first}/state",
            headers=auth,
            json={"state": "accepted", "reason": "queued"},
        )
        assert r.status_code == 200
        assert (r.json()["state"], r.json()["reason"]) == ("accepted", "queued")
        conversation = store.open_direct("owner", session.id).id
        changed = [e for e in store.events_after(OWNER, conversation) if e.type == "delivery.changed"]
        assert [(e.payload["state"], e.payload.get("reason")) for e in changed][-1] == ("accepted", "queued")
        first_taken = client.post(f"/api/adapter/deliveries/{first}/taken", headers=auth)
        assert (first_taken.status_code, first_taken.json()) == (200, {"recorded": True})
        again = client.post(f"/api/adapter/deliveries/{first}/taken", headers=auth)
        assert (again.status_code, again.json()) == (200, {"recorded": False})
        taken = [e for e in store.events_after(OWNER, conversation) if e.type == "delivery.taken"]
        assert [e.payload["delivery_id"] for e in taken] == [first]
        # The delivery is still accepted: a notice taken is not a message read.
        assert store.deliveries_for(_message_of(store, first))[0].state == "accepted"
        client.post(f"/api/adapter/deliveries/{first}/state", headers=auth, json={"state": "consumed"})
        assert client.post(f"/api/adapter/deliveries/{first}/taken", headers=auth).status_code == 409
    store.close()


def _message_of(store: Store, delivery_id: str) -> str:
    with store._read() as db:
        return store._delivery(db, delivery_id).message_id
