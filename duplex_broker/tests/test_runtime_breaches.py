"""Runtime-contract breaches (runtime.py): one live per (runtime, version, clause, check), opened by
evidence and counted on repeats; one transition function taking it open, fixed and closed; adapter floors
set by fixes; holds computed from floors and from the sessions that reported a breach; bounded evidence;
and the flags that send a breach to a session that can fix the adapter."""

from __future__ import annotations

import dataclasses
import logging
import sqlite3
import time
import uuid
from collections.abc import Iterator
from contextlib import closing
from pathlib import Path
from typing import Any

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

import duplex_broker.store as store_module
from duplex_broker import runtime
from duplex_broker.api import Settings, create_app
from duplex_broker.runtime import Observation, Runtime
from duplex_broker.store import Actor, Binding, Provider, Store

OWNER = Actor.user("owner")
START = 1_000_000.0
ENROLL = "enroll-me"
CODE = "pair-me"
WAKER = "waker-secret"
KEYS = {"claude": "claude_code", "codex": "codex", "grok": "grok"}
ORCHESTRATORS = {"claude": "ha-management", "codex": "codex-management"}
FLAGS = "codex.queue.flags"


class Clock:
    def __init__(self) -> None:
        self.t = START

    def __call__(self) -> float:
        return self.t


class Seen:
    """What the API knows of adapters: open streams and last claims, by binding id."""

    def __init__(self) -> None:
        self.streams: set[str] = set()
        self.polls: dict[str, float] = {}

    def streaming(self, binding_id: str) -> bool:
        return binding_id in self.streams

    def polled(self, binding_id: str) -> float | None:
        return self.polls.get(binding_id)


class Guarded(dict[Any, Any]):
    """An in-memory table that fails any change made without its lock held."""

    def __init__(self, lock: Any) -> None:
        super().__init__()
        self.lock = lock

    def _locked(self) -> None:
        assert self.lock.locked(), "an in-memory table changed outside the lock"

    def __setitem__(self, key: Any, value: Any) -> None:
        self._locked()
        super().__setitem__(key, value)

    def __delitem__(self, key: Any) -> None:
        self._locked()
        super().__delitem__(key)

    def pop(self, *args: Any) -> Any:
        self._locked()
        return super().pop(*args)


@pytest.fixture
def clock(monkeypatch: pytest.MonkeyPatch) -> Clock:
    c = Clock()
    # The API reads liveness from time.time and the store from its injected clock; one clock drives both.
    monkeypatch.setattr(time, "time", c)
    return c


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    s = Store(":memory:", now=clock)
    yield s
    s.close()


@pytest.fixture
def app(store: Store) -> FastAPI:
    settings = Settings(
        enrollment_token=ENROLL, pairing_code=CODE, waker_token=WAKER, breach_orchestrators=ORCHESTRATORS
    )
    return create_app(store, settings)


@pytest.fixture
def client(app: FastAPI) -> Iterator[TestClient]:
    with TestClient(app) as c:
        paired = c.post("/api/pair", json={"code": CODE})
        assert paired.status_code == 200
        c.headers["x-csrf-token"] = paired.json()["csrf"]
        yield c


def adapter(provider: str, version: str, adapter_version: str) -> dict[str, Any]:
    key = KEYS[provider]
    return {
        "version": adapter_version,
        "runtime": {key: version},
        "built_against": {key: {"version": "base"}},
    }


def bind(
    store: Store,
    provider: Provider = "codex",
    version: str = "0.180.0",
    adapter_version: str = "0.13.0",
    workspace: str = "D:/work/app",
) -> Binding:
    binding, _ = store.register_binding(
        provider,
        uuid.uuid4().hex,
        f"{provider} {uuid.uuid4().hex[:6]}",
        workspace,
        "e",
        {"send_modes": ["auto", "queue"]},
        adapter=adapter(provider, version, adapter_version),
    )
    return binding


def register(
    client: TestClient,
    provider: str = "codex",
    version: str = "0.180.0",
    adapter_version: str | None = "0.13.0",
    contract: dict[str, Any] | None = None,
) -> tuple[str, dict[str, str]]:
    """A registration through the API; adapter_version None is an adapter from before versioning."""
    body: dict[str, Any] = {
        "provider": provider,
        "native_id": uuid.uuid4().hex,
        "title": f"{provider} {uuid.uuid4().hex[:6]}",
        "workspace": "D:/work/app",
        "endpoint_ref": "e",
        "capabilities": {"send_modes": ["auto", "queue"]},
    }
    if adapter_version is not None:
        body["adapter"] = adapter(provider, version, adapter_version)
        if contract is not None:
            body["adapter"]["contract"] = contract
    r = client.post("/api/adapter/register", headers={"authorization": f"Bearer {ENROLL}"}, json=body)
    assert r.status_code == 201, r.text
    return r.json()["binding"]["id"], {"authorization": f"Bearer {r.json()['token']}"}


def runs(client: TestClient, auth: dict[str, str], verdict: str, clause: str = FLAGS, **extra: Any) -> Any:
    """A run-check report from an adapter."""
    body = {"clause": clause, "verdict": verdict, **extra}
    r = client.post("/api/adapter/runtime", headers=auth, json=body)
    assert r.status_code == 200, r.text
    return r.json()


def send(store: Store, binding_id: str, mode: str = "auto") -> str:
    direct = store.open_direct("owner", binding_id)
    return store.post_message(OWNER, direct.id, uuid.uuid4().hex, "hello", mode=mode).deliveries[0].id


def end(store: Store, binding: Binding, state: Any, reason: str) -> None:
    """One message to the session, handed over and ended failed or uncertain."""
    send(store, binding.id)
    claimed = store.claim_next(binding.id, binding.lease_generation)
    assert claimed is not None
    store.transition(claimed[0].id, binding.id, binding.lease_generation, state, reason=reason)


def read(store: Store, binding: Binding) -> None:
    send(store, binding.id)
    claimed = store.claim_next(binding.id, binding.lease_generation)
    assert claimed is not None
    store.transition(claimed[0].id, binding.id, binding.lease_generation, "accepted")
    store.transition(claimed[0].id, binding.id, binding.lease_generation, "consumed")


def rows(store: Store) -> list[runtime.Breach]:
    with store._read() as db:
        found = db.execute("SELECT * FROM runtime_breaches ORDER BY first_seen, id").fetchall()
    return [runtime._breach(row) for row in found]


def notices(store: Store) -> list[str]:
    """The owner's `Duplex broker` conversation: each message's text, and each other event's type."""
    with store._read() as db:
        conversation = store._notices_conversation(db)
    if conversation is None:
        return []
    return [
        e.payload["text"] if e.type == "message.accepted" else e.type
        for e in store.events_after(OWNER, conversation)
    ]


def held(store: Store, binding_id: str) -> bool:
    """Whether a runtime hold keeps the session from claiming; the ladder's own hold is `held_at`."""
    with store._read() as db:
        return store_module.runtime_hold(db, store._binding(db, binding_id)) is not None


def floor_rows(store: Store) -> list[dict[str, Any]]:
    with store._read() as db:
        return [dict(r) for r in db.execute("SELECT * FROM adapter_floors")]


# Schema 15 ------------------------------------------------------------------------------------------------


def test_schema15_migrates_a_14_database(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    path = tmp_path / "schema14.db"
    monkeypatch.setattr(store_module, "SCHEMA_VERSION", 14)
    old = Store(path, owner="owner")
    send(old, bind(old).id)
    old.close()
    monkeypatch.undo()
    tables = ("session_bindings", "messages", "deliveries", "events")
    with closing(sqlite3.connect(path)) as db, db:
        assert db.execute("SELECT version FROM schema_version").fetchone()[0] == 14
        assert db.execute("SELECT 1 FROM sqlite_master WHERE name = 'runtime_breaches'").fetchone() is None
        # nosemgrep: formatted-sql-query -- table names are fixed literals
        before = {t: db.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0] for t in tables}
    upgraded = Store(path, owner="owner")
    assert upgraded.schema == store_module.SCHEMA_VERSION
    upgraded.close()
    with closing(sqlite3.connect(path)) as db, db:
        # nosemgrep: formatted-sql-query -- table names are fixed literals
        assert {t: db.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0] for t in tables} == before
        assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        # A delivery claimed before 15 has no runtime version, and correlation leaves it out.
        assert db.execute("SELECT runtime_version FROM deliveries").fetchall() == [(None,)]
        assert db.execute("SELECT 1 FROM sqlite_master WHERE name = 'deliveries_by_end'").fetchone()
        assert db.execute("SELECT COUNT(*) FROM adapter_floors").fetchone()[0] == 0
        insert = (
            'INSERT INTO runtime_breaches (id, runtime, runtime_version, clause, "check", source,'
            " adapter_version, fixed_in, state, transitions, evidence, first_seen, last_seen, count,"
            " bindings, reporters, closed_at, flags) VALUES"
            " (?, 'codex', '0.180.0', 'codex.queue.flags', ?, 'adapter', '0.13.0', ?, ?, 1, '{}', 1, 1, 1,"
            " '[]', '[]', ?, '[]')"
        )
        db.execute(insert, ("b1", "run", None, "open", None))
        db.execute(insert, ("b2", "start", None, "open", None))  # the other check's breach beside it
        db.execute(insert, ("b0", "run", None, "closed", 1.0))  # any number of closed ones
        for bad in (
            ("b3", "run", "0.13.1", "fixed", None),  # one live per clause and check
            ("b4", "start", None, "fixed", None),  # a fixed breach says in what
            ("b5", "run", None, "closed", None),  # a closed breach says when
            ("b6", "boot", None, "closed", 1.0),  # a check is start or run
        ):
            with pytest.raises(sqlite3.IntegrityError):
                db.execute(insert, bad)


# Opening, counting and correlation -----------------------------------------------------------------------


def test_a_repeat_report_counts_and_never_duplicates(store: Store, clock: Clock) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    a, b = bind(store), bind(store)
    raw = {"observed": "thread not found", "text": "t " * 250, "exit": 2, "argv": "not a field"}
    first = rt.report(a, "codex.rollout.turn_events", "breach", raw)
    clock.t += 60
    second = rt.report(b, "codex.rollout.turn_events", "breach", {"observed": "again"})
    (only,) = rows(store)
    assert first["breach"]["id"] == second["breach"]["id"] == only.id
    assert (only.count, only.bindings, only.reporters, only.first_seen, only.last_seen) == (
        2,
        [a.id, b.id],
        [a.id, b.id],
        START,
        START + 60,
    )
    assert (only.check, only.source, only.state, only.transitions) == ("run", "adapter", "open", 1)
    # The first evidence is kept, in its fixed fields only.
    assert only.evidence == {"observed": "thread not found", "text": "t " * 150, "exit": 2}
    assert sum(line.startswith("Runtime breach opened") for line in notices(store)) == 1
    assert notices(store).count("runtime.breach_opened") == 1
    # Another version is another breach.
    rt.report(bind(store, version="0.181.0"), "codex.rollout.turn_events", "breach", {})
    assert [r.runtime_version for r in rows(store)] == ["0.180.0", "0.181.0"]
    # A session reports its own runtime's clauses only, never the broker's, and none that is not known.
    for clause in ("claude.inbox.accepts", "delivery.wake_to_read", "codex", "codex.task.rejoins"):
        with pytest.raises(store_module.Invalid):
            rt.report(a, clause, "breach", {})


def test_one_closed_session_never_opens_a_breach(store: Store, clock: Clock) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    closed = bind(store)  # its process is gone: it claims nothing, so its messages stay queued
    for _ in range(4):
        send(store, closed.id)
    unread = bind(store)  # one session that never reads: its deliveries close unread
    for _ in range(4):
        end(store, unread, "uncertain", "not read within 1200 s; 3 re-wakes asked for, 3 sent by the adapter")
    refused = bind(store)  # refusals of a send mode say nothing about the runtime
    for _ in range(2):
        end(store, refused, "failed", 'queue is not supported by "codex" (supports: auto)')
    read(store, bind(store, version="0.172.0"))
    clock.t += 20 * 60
    assert rt.sweep() == 0
    assert rows(store) == []
    assert not [line for line in notices(store) if "untime breach" in line or line.startswith("runtime.")]


def test_failures_on_one_version_across_two_bindings_open_one_breach_while_another_version_reads(
    store: Store, clock: Clock
) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    a, b = bind(store), bind(store)
    c1, c2 = bind(store, version="0.172.0"), bind(store, version="0.172.0")
    read(store, a)  # 0.180.0 read once, two hours before it broke
    clock.t += 2 * 3600
    unread = "not read within 1200 s; the adapter said Bearer " + "Q" * 40
    for binding, state, reason in (
        (a, "failed", "wake failed: exit 2"),
        (a, "failed", "wake failed: exit 2"),
        (b, "uncertain", unread),
    ):
        end(store, binding, state, reason)
        clock.t += 1
    # 0.172.0 fails as often, but it also reads within the hour: that is not its version breaking.
    for binding in (c1, c2, c1):
        end(store, binding, "failed", "wake failed: the session was busy")
    read(store, c2)
    assert rt.sweep() == 1
    (only,) = rows(store)
    assert (only.runtime, only.runtime_version, only.clause) == ("codex", "0.180.0", "delivery.wake_to_read")
    assert (only.check, only.source, only.reporters) == ("run", "correlation", [])
    assert only.evidence == {
        "observed": "deliveries ended failed or uncertain",
        # The newest end's reason, through the same redaction as an adapter's evidence.
        "text": "not read within 1200 s; the adapter said [redacted:bearer token]",
        "endings": 3,
        "bindings": 2,
        "minutes": 60,
    }
    assert sorted(only.bindings) == sorted([a.id, b.id])
    assert not held(store, a.id) and not held(store, b.id)  # a guess holds nothing
    assert any(
        "Runtime breach opened: Codex 0.180.0 fails delivery.wake_to_read" in x for x in notices(store)
    )
    assert [f["binding"] for f in only.flags] == ["owner"]  # no Claude session is live
    clock.t += 60
    assert rt.sweep() == 0  # nothing newer: no recount, no second flag
    assert rows(store)[0].count == 1


def test_correlation_groups_ends_by_the_version_that_claimed_them(store: Store, clock: Clock) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    a, b = bind(store), bind(store)
    for binding in (a, a, b):
        end(store, binding, "failed", "wake failed: exit 2")
        clock.t += 1
    # Both sessions then upgrade and read on 0.181.0. Their earlier ends stay 0.180.0's, so 0.181.0 reading
    # is a read on another version, not one on the version that failed.
    upgraded = [
        store.register_binding(
            "codex",
            old.native_id,
            old.title,
            old.workspace,
            "e",
            {},
            adapter=adapter("codex", "0.181.0", "0.13.0"),
        )[0]
        for old in (a, b)
    ]
    read(store, upgraded[0])
    assert rt.sweep() == 1
    assert [(r.runtime_version, r.clause) for r in rows(store)] == [("0.180.0", "delivery.wake_to_read")]
    # Ends whose claim carried no version (claimed before schema 15) never open one.
    c, d = bind(store, version="0.190.0"), bind(store, version="0.190.0")
    for binding in (c, d, c):
        end(store, binding, "failed", "wake failed: exit 2")
    with store._write() as db:
        db.execute("UPDATE deliveries SET runtime_version = NULL WHERE binding_id IN (?, ?)", (c.id, d.id))
    clock.t += 1
    assert rt.sweep() == 0
    assert len(rows(store)) == 1


def test_stale_busy_for_two_hours_on_two_bindings_opens_an_advisory_claude_record_status(
    store: Store, clock: Clock
) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    a, b = bind(store, "claude", "2.1.340"), bind(store, "claude", "2.1.340")
    for binding in (a, b):
        store.set_turn_state(binding.id, "busy", None)
    send(store, a.id, mode="queue")
    clock.t += 121 * 60
    assert rt.sweep() == 0  # one stale session alone is not evidence
    send(store, b.id, mode="queue")
    clock.t += 31 * 60
    assert rt.sweep() == 0  # half an hour behind a busy is a long turn, not a stale record
    clock.t += 90 * 60
    assert rt.sweep() == 1
    (only,) = rows(store)
    assert (only.runtime, only.runtime_version, only.clause) == ("claude", "2.1.340", "claude.record.status")
    assert sorted(only.bindings) == sorted([a.id, b.id])
    assert (only.check, only.source, only.evidence["bindings"], only.evidence["minutes"]) == (
        "run",
        "stale_busy",
        2,
        120,
    )
    assert not held(store, a.id) and not held(store, b.id)  # a guess holds nothing


# Certainty and scope ----------------------------------------------------------------------------------------


def test_correlated_faults_open_an_advisory_breach_that_holds_nothing(store: Store, clock: Clock) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    a, b = bind(store), bind(store)
    fault = {"observed": "codex queue exited 2", "exit": 2}
    rt.report(a, FLAGS, "fault", fault)
    assert rows(store) == []  # one fault opens nothing
    clock.t += 60
    answer = rt.report(b, FLAGS, "fault", fault)
    (only,) = rows(store)
    assert (only.clause, only.source, only.state, only.reporters) == (FLAGS, "faults", "open", [])
    assert answer["breach"]["source"] == "faults"
    # Logged, posted and flagged, but nothing is held: both sessions are still handed their messages.
    assert not held(store, a.id) and not held(store, b.id)
    for binding in (a, b):
        send(store, binding.id)
        assert store.claim_next(binding.id, binding.lease_generation) is not None
    assert [f["binding"] for f in only.flags] == ["owner"]
    # The adapter's own breach verdict on that clause makes it certain; it holds the session that said so.
    rt.report(a, FLAGS, "breach", {})
    assert rows(store)[0].source == "adapter" and held(store, a.id) and not held(store, b.id)


def test_one_session_holds_only_itself_until_a_second_confirms(store: Store, client: TestClient) -> None:
    a, a_auth = register(client)
    b, b_auth = register(client)
    c, _ = register(client)
    newer, _ = register(client, adapter_version="0.13.1")
    other, _ = register(client, version="0.172.0")
    runs(client, a_auth, "breach")
    assert [held(store, x) for x in (a, b, c, newer, other)] == [True, False, False, False, False]
    # A start-check breach of the same clause is another breach: it confirms nothing for the run check.
    register(client, contract={FLAGS: "breach"})
    assert not held(store, b) and not held(store, c)
    # A second session reporting it from the run check holds the version, up to the newest adapter that
    # showed it: a newer adapter goes on and can prove a fix.
    runs(client, b_auth, "breach")
    assert [held(store, x) for x in (a, b, c, newer, other)] == [True, True, True, False, False]
    run_breach = next(r for r in rows(store) if r.check == "run")
    assert run_breach.reporters == [a, b]


def test_an_adapter_breach_requeues_the_wake_and_keeps_messages_queued(
    store: Store, client: TestClient
) -> None:
    a, a_auth = register(client)
    old, old_auth = register(client, adapter_version=None)  # an adapter that sends none of this
    first = send(store, a)
    claimed = client.post("/api/adapter/claim", headers=a_auth)
    assert claimed.json()["delivery"]["id"] == first
    answer = runs(
        client,
        a_auth,
        "breach",
        evidence={"observed": "codex queue rejected --resume", "exit": 2, "text": "error: unexpected"},
        delivery_id=first,
    )
    assert answer["requeued"] is True
    (delivery,) = store.deliveries_for(_message_of(store, first))
    assert delivery.state == "queued"
    assert client.post("/api/adapter/claim", headers=a_auth).status_code == 204
    own = client.get("/api/adapter/binding", headers=a_auth).json()
    assert own["runtime_hold"]["kind"] == "breach" and own["runtime_hold"]["clause"] == FLAGS
    send(store, old)
    assert client.post("/api/adapter/claim", headers=old_auth).status_code == 200
    assert any("The session that reported it is held" in line for line in notices(store))
    assert "session.held" in notices(store)


def _message_of(store: Store, delivery_id: str) -> str:
    with store._read() as db:
        return store._delivery(db, delivery_id).message_id


# The lifecycle: checks, fixes, floors ------------------------------------------------------------------


def test_a_probe_pass_never_clears_a_run_breach(store: Store, client: TestClient) -> None:
    a, a_auth = register(client)
    runs(client, a_auth, "breach")
    # The start check passing, on the same adapter or a newer one, says nothing of what the run check saw.
    register(client, contract={FLAGS: "pass"})
    register(client, adapter_version="0.13.1", contract={FLAGS: {"verdict": "pass"}})
    (only,) = rows(store)
    assert (only.check, only.state, only.fixed_in, only.transitions) == ("run", "open", None, 1)
    assert held(store, a)
    # A run-check pass from a newer adapter fixes it.
    _, newer_auth = register(client, adapter_version="0.13.1")
    runs(client, newer_auth, "pass")
    assert (rows(store)[0].state, rows(store)[0].fixed_in) == ("fixed", "0.13.1")


def test_a_start_pass_on_the_same_binary_closes_a_probe_breach(store: Store, client: TestClient) -> None:
    a, _ = register(client, contract={FLAGS: {"verdict": "breach", "evidence": {"observed": "no --resume"}}})
    (only,) = rows(store)
    assert (only.check, only.source, only.state) == ("start", "probe", "open") and held(store, a)
    # The same adapter passing the probe means another binary on that version.
    register(client, contract={FLAGS: "pass"})
    (only,) = rows(store)
    assert only.state == "closed" and not held(store, a)


def test_a_second_fix_after_an_unfix_announces_and_registers(store: Store, client: TestClient) -> None:
    register(client, contract={FLAGS: "breach"})
    register(client, adapter_version="0.13.1", contract={FLAGS: "pass"})  # fixed in 0.13.1
    register(client, adapter_version="0.13.1", contract={FLAGS: "breach"})  # the fix did not hold
    (only,) = rows(store)
    assert (only.state, only.fixed_in) == ("open", None)
    register(client, adapter_version="0.13.2", contract={FLAGS: "pass"})  # fixed again
    (only,) = rows(store)
    assert (only.state, only.fixed_in, only.transitions) == ("fixed", "0.13.2", 4)
    moves = tuple(f"Runtime breach {move}" for move in ("opened", "fixed", "reopened", "closed"))
    lines = [line for line in notices(store) if line.startswith(moves)]
    assert [line.split(":")[0] for line in lines] == [
        "Runtime breach opened",
        "Runtime breach fixed",
        "Runtime breach reopened",
        "Runtime breach fixed",
    ]
    with store._read() as db:
        floor = db.execute("SELECT min_adapter FROM adapter_floors").fetchall()
    assert [row[0] for row in floor] == ["0.13.2"]


def test_a_registration_survives_a_failing_breach_step(
    store: Store, client: TestClient, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    def broken(*args: Any) -> bool:
        raise RuntimeError("the flag step broke")

    monkeypatch.setattr(Runtime, "_flag", broken)
    with caplog.at_level(logging.ERROR):
        binding_id, auth = register(client, contract={FLAGS: "breach"})
    # The breach step rolled back alone: no half-made breach, no hold; the registration stands.
    assert rows(store) == [] and not held(store, binding_id)
    assert "runtime-contract step" in caplog.text
    send(store, binding_id)
    assert client.post("/api/adapter/claim", headers=auth).status_code == 200


def test_a_fixed_breach_holds_only_older_adapters_and_never_reflags(
    store: Store, clock: Clock, app: FastAPI, client: TestClient
) -> None:
    rt = app.state.runtime
    a, a_auth = register(client)
    b, b_auth = register(client)
    runs(client, a_auth, "breach", evidence={"observed": "no --resume"})
    runs(client, b_auth, "breach")
    fixer, fixer_auth = register(client, adapter_version="0.13.1")
    runs(client, fixer_auth, "pass")
    (row,) = rows(store)
    assert (row.state, row.fixed_in) == ("fixed", "0.13.1")
    assert [held(store, x) for x in (a, b, fixer)] == [True, True, False]
    hold = client.get("/api/adapter/binding", headers=a_auth).json()["runtime_hold"]
    assert (hold["kind"], hold["clause"], hold["min_adapter"]) == ("floor", FLAGS, "0.13.1")
    # An older adapter showing it again counts on the same row and is never flagged again.
    flagged = len(row.flags)
    runs(client, b_auth, "breach")
    for _ in range(2):
        clock.t += 7 * 3600
        client.post("/api/adapter/claim", headers=b_auth)  # b stays live
        rt.sweep()
    (row,) = rows(store)
    assert (row.state, row.count, row.fixed_in, len(row.flags)) == ("fixed", 3, "0.13.1", flagged)


def test_an_old_adapter_registering_after_close_is_held_by_the_floor(
    store: Store, clock: Clock, app: FastAPI, client: TestClient
) -> None:
    rt = app.state.runtime
    old, old_auth = register(client, contract={FLAGS: "breach"})
    register(client, adapter_version="0.13.1", contract={FLAGS: "pass"})
    assert rows(store)[0].state == "fixed"
    # A live session below the floor keeps the fixed breach from closing.
    assert client.post("/api/adapter/claim", headers=old_auth).status_code == 204
    rt.sweep()
    assert rows(store)[0].state == "fixed"
    # Active but no longer live is not enough to keep it: it closes, and the floor stays.
    clock.t += 120
    rt.sweep()
    (row,) = rows(store)
    assert row.state == "closed" and row.closed_by is not None and "below 0.13.1" in row.closed_by
    assert held(store, old)
    # An old adapter registering after the close is held by the floor and its hold says which.
    late, late_auth = register(client)
    assert held(store, late)
    # An old adapter showing it again is known broken: it counts on the closed breach and opens nothing.
    register(client, contract={FLAGS: "breach"})
    (row,) = rows(store)
    assert (row.state, row.count) == ("closed", 2)
    send(store, late)
    assert client.post("/api/adapter/claim", headers=late_auth).status_code == 204
    (floor,) = client.get("/api/runtime/floors").json()
    assert (floor["clause"], floor["min_adapter"]) == (FLAGS, "0.13.1")
    assert (
        client.get("/api/adapter/binding", headers=late_auth).json()["runtime_hold"]["floor_id"]
        == floor["id"]
    )
    # The owner drops the floor: both are released.
    assert client.delete(f"/api/runtime/floors/{floor['id']}").status_code == 204
    assert not held(store, late) and not held(store, old)
    assert client.post("/api/adapter/claim", headers=late_auth).status_code == 200


def test_a_registration_without_a_change_opens_no_notices(store: Store, client: TestClient) -> None:
    register(client)
    register(client, adapter_version=None)
    register(client, contract={FLAGS: "pass"})
    with store._read() as db:
        assert store._notices_conversation(db) is None


def test_resumed_is_posted_only_when_no_hold_remains(store: Store, clock: Clock) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)

    def ladder(binding: Binding, hold: bool) -> None:
        with store._write() as db:
            if hold:
                db.execute(
                    "UPDATE session_bindings SET held_at = ?, expiries = 2 WHERE id = ?",
                    (clock.t, binding.id),
                )
            else:
                store._resume(db, binding.id, "the session read")

    a = bind(store)
    ladder(a, True)
    breach = rt.report(a, FLAGS, "breach", {})["breach"]["id"]
    ladder(a, False)  # the ladder lets go, the breach still holds it
    assert notices(store).count("session.resumed") == 0
    rt.close(breach)
    assert notices(store).count("session.resumed") == 1
    # The other order: the breach lets go first while the ladder still holds it.
    b = bind(store, version="0.181.0")
    second = rt.report(b, FLAGS, "breach", {})["breach"]["id"]
    ladder(b, True)
    rt.close(second)
    assert notices(store).count("session.resumed") == 1
    ladder(b, False)
    assert notices(store).count("session.resumed") == 2


# Flagging ----------------------------------------------------------------------------------------------


def test_flag_prefers_the_other_providers_orchestrator(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled, ORCHESTRATORS, "the duplex repository")
    broken = bind(store)
    elsewhere = bind(store, "claude", "2.1.340", workspace="D:/work/other")
    # A session in a worktree of the orchestrator's repository counts as the orchestrator.
    orchestrator = bind(
        store, "claude", "2.1.340", workspace="D:\\work\\ha-management\\.claude\\worktrees\\fix-1"
    )
    same_provider = bind(store, workspace="D:/work/codex-management")
    seen.polls[elsewhere.id] = clock.t  # the newest claim, but not the orchestrator
    seen.polls[orchestrator.id] = clock.t - 30
    seen.streams.add(same_provider.id)
    rt.report(broken, "codex.rollout.turn_events", "breach", {"observed": "thread not found"})
    (breach,) = rows(store)
    assert [f["binding"] for f in breach.flags] == [orchestrator.id]
    record = store.message_record(OWNER, breach.flags[0]["message"])
    assert record.message.client_message_id == f"breach:{breach.id}:{orchestrator.id}:1"
    assert [d.delivery.binding_id for d in record.deliveries] == [orchestrator.id]
    assert store.get_conversation(OWNER, record.message.conversation_id).dm_binding_id == orchestrator.id
    with store._read() as db:
        assert store.notice_of(db, record.message.id)["kind"] == "runtime_breach"
    text = record.message.text
    for part in (
        "Codex 0.180.0",
        "codex.rollout.turn_events",
        "run check",
        "adapter 0.13.0",
        "built against base",
    ):
        assert part in text
    assert "the duplex repository" in text and "thread not found" in text


def test_no_live_recipient_flags_the_owner(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled, ORCHESTRATORS)
    broken = bind(store, "claude", "2.1.340")
    bind(store)  # a Codex session never heard from
    on_hold = bind(store, version="0.172.0")
    seen.polls[on_hold.id] = clock.t
    with store._write() as db:
        db.execute("UPDATE session_bindings SET held_at = ? WHERE id = ?", (clock.t, on_hold.id))
    unwakeable = bind(store, version="0.181.0")
    seen.streams.add(unwakeable.id)
    with store._write() as db:
        db.execute(
            'INSERT INTO runtime_breaches (id, runtime, runtime_version, clause, "check", source,'
            " adapter_version, state, transitions, evidence, first_seen, last_seen, count, bindings,"
            " reporters, flags) VALUES ('w', 'codex', '0.181.0', 'delivery.wake_to_read', 'run',"
            " 'correlation', '0.13.0', 'open', 1, '{}', 0, 0, 1, '[]', '[]', '[]')"
        )
    rt.report(broken, "claude.transcript.turn_end", "breach", {"observed": "no end of turn"})
    (breach,) = [r for r in rows(store) if r.runtime == "claude"]
    assert [f["binding"] for f in breach.flags] == ["owner"]
    record = store.message_record(OWNER, breach.flags[0]["message"])
    with store._read() as db:
        assert record.message.conversation_id == store._notices_conversation(db)
    assert "Claude Code 2.1.340 fails clause claude.transcript.turn_end" in record.message.text


def test_reflag_waits_six_hours_and_stops_after_three(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled, ORCHESTRATORS)
    fixer = bind(store, "claude", "2.1.340", workspace="D:/work/ha-management")

    def later(seconds: float) -> None:
        clock.t += seconds
        seen.polls[fixer.id] = clock.t

    def flags() -> list[dict[str, Any]]:
        (breach,) = rows(store)
        return breach.flags

    later(0)
    affected = bind(store)
    seen.streams.add(affected.id)
    rt.report(affected, "codex.rollout.turn_events", "breach", {})
    assert [f["binding"] for f in flags()] == [fixer.id]
    later(3600)
    assert rt.sweep() == 0 and len(flags()) == 1  # an hour on, its delivery has not failed
    later(5 * 3600)
    assert rt.sweep() == 1 and [f["binding"] for f in flags()] == [fixer.id, fixer.id]
    # The second flag's delivery fails: the third goes out at once.
    for state in ("consumed", "failed"):
        claimed = store.claim_next(fixer.id, fixer.lease_generation)
        assert claimed is not None
        if state == "consumed":
            store.transition(claimed[0].id, fixer.id, fixer.lease_generation, "accepted")
        store.transition(claimed[0].id, fixer.id, fixer.lease_generation, state, reason="the wake failed")
    assert rt.sweep() == 1 and len(flags()) == 3
    later(6 * 3600)
    assert rt.sweep() == 1 and flags()[3]["binding"] == "owner"
    later(6 * 3600)
    assert rt.sweep() == 0 and len(flags()) == 4
    assert sum("still open after 3 flags" in line for line in notices(store)) == 1


def test_unbound_startup_reflags_only_after_another_sighting(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled)
    fixer = bind(store)
    seen.streams.add(fixer.id)
    # A working Claude session on a later version cannot confirm an old startup failure.
    seen.streams.add(bind(store, "claude", "2.1.335").id)
    startup = (
        "claude",
        "2.1.334",
        "0.17.0",
        "claude.inbox.accepts",
        {"observed": "startup had no inbox"},
    )

    rt.unbound(*startup)
    (first,) = rows(store)
    assert first.state == "open"
    assert not first.bindings
    assert [flag["binding"] for flag in first.flags] == [fixer.id]
    notice = store.message_record(OWNER, first.flags[0]["message"]).message.text
    assert "Runtime startup warning" in notice
    assert "before its session registered" in notice
    clock.t += runtime.REFLAG_AFTER
    assert rt.sweep() == 0
    assert rows(store) == [first]

    rt.unbound(*startup)
    assert rt.sweep() == 1
    (repeated,) = rows(store)
    assert repeated.count == 2
    assert len(repeated.flags) == 2
    clock.t += runtime.REFLAG_AFTER
    assert rt.sweep() == 0
    assert rows(store) == [repeated]


def test_departed_session_does_not_reflag_an_old_breach(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled)
    affected, healthy = bind(store), bind(store)
    seen.streams.update({affected.id, healthy.id})
    rt.report(affected, FLAGS, "breach", {})
    (first,) = rows(store)
    assert len(first.flags) == 1
    assert held(store, affected.id)
    assert not held(store, healthy.id)

    seen.streams.remove(affected.id)
    clock.t += runtime.REFLAG_AFTER
    assert rt.sweep() == 0
    assert rows(store) == [first]


def test_unbound_startup_flag_is_retried_when_its_recipient_dies(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled)
    first, fallback = bind(store), bind(store)
    seen.streams.add(first.id)
    rt.unbound("claude", "2.1.334", "0.17.0", "claude.inbox.accepts", {})
    claim = store.claim_next(first.id, first.lease_generation)
    assert claim is not None
    store.transition(claim[0].id, first.id, first.lease_generation, "failed", reason="the wake failed")

    seen.streams.remove(first.id)
    seen.streams.add(fallback.id)
    assert rt.sweep() == 1
    (breach,) = rows(store)
    assert breach.count == 1 and breach.first_seen == clock.t
    assert [flag["binding"] for flag in breach.flags] == [first.id, fallback.id]


# Unbound reports, evidence, the lock and the claim heartbeat ------------------------------------------------


def test_an_unbound_report_with_a_bad_version_is_refused(
    store: Store, clock: Clock, client: TestClient
) -> None:
    on_version, _ = register(client)
    enroll = {"authorization": f"Bearer {ENROLL}"}
    good = {
        "provider": "codex",
        "runtime_version": "0.180.0",
        "adapter_version": "0.13.0-rc.1",
        "clause": "codex.queue.stderr",
        "verdict": "breach",
        "evidence": {"observed": "codex queue printed nothing on stderr"},
    }
    assert client.post("/api/adapter/unbound", json=good).status_code == 401
    for field, bad in (
        ("runtime_version", "0.180.0; rm -rf /"),
        ("runtime_version", "v0.180.0"),
        ("runtime_version", "1" * 41),
        ("adapter_version", "1..2"),
        ("adapter_version", ""),
        ("clause", "codex.task.rejoins"),
        ("clause", "claude.inbox.accepts"),
        ("verdict", "pass"),
    ):
        refused = client.post("/api/adapter/unbound", headers=enroll, json={**good, field: bad})
        assert refused.status_code == 422, (field, bad, refused.text)
    assert rows(store) == []
    first = client.post("/api/adapter/unbound", headers=enroll, json=good).json()
    assert first["counted"] is True
    assert (first["breach"]["check"], first["breach"]["source"], first["breach"]["reporters"]) == (
        "start",
        "probe",
        ["unbound"],
    )
    assert not held(store, on_version)  # it reported nothing itself, and one reporter confirms nothing
    # One report per (provider, version, clause) counts per minute.
    again = client.post("/api/adapter/unbound", headers=enroll, json=good).json()
    assert again["counted"] is False and again["breach"]["count"] == 1
    clock.t += 61
    assert client.post("/api/adapter/unbound", headers=enroll, json=good).json()["breach"]["count"] == 2
    # A session's own start check showing it confirms it: the version is held.
    register(client, contract={"codex.queue.stderr": "breach"})
    assert held(store, on_version)


def test_a_grok_server_with_no_session_id_reports_its_unbound_breach(
    store: Store, client: TestClient
) -> None:
    enroll = {"authorization": f"Bearer {ENROLL}"}
    report = {
        "provider": "grok",
        "runtime_version": "1.0.112",
        "adapter_version": "0.17.2",
        "clause": "grok.mcp.session_env",
        "verdict": "breach",
        "evidence": {"observed": "Grok gave its MCP server no GROK_SESSION_ID"},
    }
    first = client.post("/api/adapter/unbound", headers=enroll, json=report).json()
    assert first["counted"] is True
    assert (first["breach"]["runtime"], first["breach"]["clause"]) == ("grok", "grok.mcp.session_env")
    # A clause of another runtime, or a provider with no clauses, is refused.
    for field, bad in (("clause", "codex.queue.stderr"), ("provider", "gemini")):
        refused = client.post("/api/adapter/unbound", headers=enroll, json={**report, field: bad})
        assert refused.status_code == 422, (field, bad, refused.text)


def test_evidence_with_a_huge_exit_is_bounded(store: Store, client: TestClient) -> None:
    _, auth = register(client)
    huge = {
        "exit": 2**40,
        "text": "word " * 20_000,
        "observed": {"not": "a string"},
        "argv": ["not", "a", "field"],
    }
    kept = runs(client, auth, "breach", clause="codex.rollout.turn_events", evidence=huge)["breach"][
        "evidence"
    ]
    assert kept == {"text": "word " * 60}
    assert runtime.evidence({"exit": True}) == {}  # a boolean is not an exit code
    assert runtime.evidence({"exit": -(2**31)}) == {"exit": -(2**31)}
    secret = "GITHUB_TOKEN=" + "f" * 40
    text = runtime.evidence({"text": f"codex said {secret} and stopped"})["text"]
    assert "f" * 16 not in text and "[redacted:" in text


def test_in_memory_tables_change_only_under_the_lock(store: Store, clock: Clock) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    rt._faults, rt._passes, rt._unbound = Guarded(rt._lock), Guarded(rt._lock), Guarded(rt._lock)
    a, b = bind(store), bind(store)
    rt.report(a, "codex.rollout.turn_events", "fault", {})
    rt.report(b, "codex.rollout.turn_events", "fault", {})  # two sessions: the fault opens a breach
    clock.t += 1
    rt.report(a, "codex.rollout.turn_events", "pass", {})
    assert rt._passes
    rt.report(b, "codex.rollout.turn_events", "pass", {})
    rt.report(a, "codex.rollout.turn_events", "pass", {})  # 3 passes from 2 sessions close it
    assert not rt._passes and rows(store)[0].state == "closed"
    rt.unbound("codex", "0.181.0", "0.13.0", FLAGS, {})
    clock.t += 61
    rt.unbound("codex", "0.181.0", "0.13.0", FLAGS, {})


def test_a_claim_writes_heartbeat_at_at_most_every_five_minutes(
    store: Store, clock: Clock, client: TestClient
) -> None:
    binding_id, auth = register(client)
    clock.t += 299
    assert client.post("/api/adapter/claim", headers=auth).status_code == 204
    assert store.get_binding(binding_id).heartbeat_at == START
    clock.t += 1
    assert client.post("/api/adapter/claim", headers=auth).status_code == 204
    assert store.get_binding(binding_id).heartbeat_at == START + 300


# One rule decides which sighting may move a breach ---------------------------------------------------------


def floors(store: Store) -> list[Any]:
    with store._read() as db:
        return db.execute("SELECT * FROM adapter_floors").fetchall()


def breach_events(store: Store) -> list[tuple[str, dict[str, Any]]]:
    """The owner's `Duplex broker` conversation: each runtime breach event with its payload."""
    with store._read() as db:
        conversation = store._notices_conversation(db)
    assert conversation is not None
    return [
        (e.type, e.payload)
        for e in store.events_after(OWNER, conversation)
        if e.type.startswith("runtime.breach_")
    ]


def sighting(source: str, adapter_version: str, check: str = "run", **extra: Any) -> Observation:
    fields: dict[str, Any] = {
        "runtime": "codex",
        "version": "0.180.0",
        "clause": FLAGS,
        "check": check,
        "source": source,
        "adapter_version": adapter_version,
        "evidence": {},
        "at": START,
        "bindings": (),
    }
    return Observation(**{**fields, **extra})


def test_two_faults_and_a_newer_adapters_pass_close_the_guess_and_set_no_floor(
    store: Store, clock: Clock
) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    a, b = bind(store), bind(store)
    newer = bind(store, adapter_version="0.13.1")
    fault = {"observed": "codex queue exited 2", "exit": 2}
    rt.report(a, FLAGS, "fault", fault)
    clock.t += 60
    rt.report(b, FLAGS, "fault", fault)
    (only,) = rows(store)
    assert (only.source, only.state, only.adapter_version) == ("faults", "open", "0.13.0")
    clock.t += 60
    rt.report(newer, FLAGS, "pass", {})
    (only,) = rows(store)
    # A guess is closed by a certain pass; what it never was cannot be fixed, so no floor holds anyone.
    assert (only.state, only.fixed_in) == ("closed", None)
    assert floors(store) == []
    assert not held(store, a.id) and not held(store, b.id)


def test_a_breach_that_comes_back_after_its_fix_is_a_new_episode_that_confirms_afresh(
    store: Store, client: TestClient
) -> None:
    _, a_auth = register(client)
    runs(client, a_auth, "breach")
    _, fixer_auth = register(client, adapter_version="0.13.1")
    runs(client, fixer_auth, "pass")
    (fixed,) = rows(store)
    assert (fixed.state, fixed.fixed_in, fixed.episode) == ("fixed", "0.13.1", 1)
    c, c_auth = register(client, adapter_version="0.13.1")
    d, _ = register(client, adapter_version="0.13.1")
    runs(client, c_auth, "breach")
    (again,) = rows(store)
    # The first episode's session is not counted for the second: one reporter holds only itself.
    assert (again.state, again.episode, again.reporters, again.bindings) == ("open", 2, [c], [c])
    assert held(store, c) and not held(store, d)
    reopened = [payload for kind, payload in breach_events(store) if kind == "runtime.breach_reopened"]
    assert [p["episode"] for p in reopened] == [2]
    assert [p["episode"] for kind, p in breach_events(store) if kind == "runtime.breach_opened"] == [1]


def test_an_older_adapters_pass_never_fixes_or_closes_a_newer_adapters_breach(
    store: Store, client: TestClient
) -> None:
    # A probe breach shown by 0.13.2; the start check on 0.13.0 passing says nothing of that adapter.
    register(client, adapter_version="0.13.2", contract={FLAGS: {"verdict": "breach"}})
    register(client, adapter_version="0.13.0", contract={FLAGS: "pass"})
    (probe,) = rows(store)
    assert (probe.check, probe.source, probe.state, probe.adapter_version) == (
        "start",
        "probe",
        "open",
        "0.13.2",
    )
    # A run breach from 0.13.2: older adapters' run passes, however many, from however many sessions.
    _, newest_auth = register(client, adapter_version="0.13.2")
    runs(client, newest_auth, "breach")
    old, old_auth = register(client)
    other, other_auth = register(client)
    for auth in (old_auth, other_auth, old_auth, other_auth, old_auth):
        runs(client, auth, "pass")
    by_check = {r.check: r for r in rows(store)}
    assert (by_check["run"].state, by_check["run"].fixed_in) == ("open", None)
    assert by_check["start"].state == "open"
    assert not held(store, old) and not held(store, other), "their passes hold and free no one"


def test_a_guess_never_raises_the_adapter_that_showed_a_breach(
    store: Store, clock: Clock, app: FastAPI
) -> None:
    rt: Runtime = app.state.runtime
    a = bind(store)
    rt.report(a, FLAGS, "breach", {})
    for source in ("faults", "correlation", "stale_busy"):
        with store._write() as db:
            rt._apply(db, sighting(source, "0.13.5", bindings=("elsewhere",), at=clock.t + 1))
    (only,) = rows(store)
    assert (only.adapter_version, only.reporters, only.source, only.count) == ("0.13.0", [a.id], "adapter", 4)
    # The newer adapter that passes it still fixes it: the ceiling stayed where the adapter put it.
    rt.report(bind(store, adapter_version="0.13.1"), FLAGS, "pass", {})
    assert (rows(store)[0].state, rows(store)[0].fixed_in) == ("fixed", "0.13.1")


def test_an_inferred_clauses_breach_is_a_guess_that_one_pass_closes(store: Store, client: TestClient) -> None:
    drains = "codex.queue.drains"
    a, a_auth = register(client)
    b, _ = register(client)
    opened = runs(client, a_auth, "breach", drains)
    # The adapter inferred it from a notice nobody took: advisory, so it confirms and holds no session.
    (only,) = rows(store)
    assert (only.clause, only.source, only.reporters, only.state) == (drains, "faults", [], "open")
    assert opened["breach"]["source"] == "faults"
    assert not held(store, a) and not held(store, b)
    runs(client, a_auth, "breach", drains)
    assert (rows(store)[0].count, rows(store)[0].source, rows(store)[0].reporters) == (2, "faults", [])
    # The same adapter's one pass closes it: three passes from two sessions are not asked of an inference.
    runs(client, a_auth, "pass", drains)
    assert [r.state for r in rows(store)] == ["closed"]
    assert floor_rows(store) == [], "a guess sets no floor"


def test_a_sighting_dominates_a_breach_only_when_certain_of_its_check_and_not_behind_its_reach(
    store: Store,
) -> None:
    rt = Runtime(store, Seen().streaming, Seen().polled)
    rt.report(bind(store, adapter_version="0.13.1"), FLAGS, "breach", {})
    (breach,) = rows(store)
    assert runtime.dominates(sighting("adapter", "0.13.1"), breach)
    assert runtime.dominates(sighting("probe", "0.13.1", "run"), breach)
    assert runtime.dominates(sighting("adapter", "0.13.2"), breach)
    assert not runtime.dominates(sighting("adapter", "0.13.0"), breach), "behind the ceiling"
    assert not runtime.dominates(sighting("faults", "0.13.2"), breach), "a guess"
    assert not runtime.dominates(sighting("correlation", "0.13.2"), breach), "a guess"
    assert not runtime.dominates(sighting("adapter", "0.13.2", "start"), breach), "another check"
    closed = dataclasses.replace(breach, state="closed")
    assert not runtime.dominates(sighting("adapter", "0.13.2"), closed)
    # Once fixed, the reach is the fix: the adapter that fixed it dominates, an older one does not.
    fixed = dataclasses.replace(breach, state="fixed", fixed_in="0.13.3")
    assert runtime.dominates(sighting("adapter", "0.13.3"), fixed)
    assert not runtime.dominates(sighting("adapter", "0.13.2"), fixed)


def test_a_grok_breach_through_the_api_flags_a_live_claude_session_orchestrator_first(
    store: Store, client: TestClient
) -> None:
    elsewhere, elsewhere_auth = register(client, "claude", "2.1.340")
    codex, codex_auth = register(client, "codex")
    grok, grok_auth = register(client, "grok", "0.2.0")
    for auth in (elsewhere_auth, codex_auth):
        client.post("/api/adapter/claim", headers=auth)  # a claim makes it live
    answer = runs(client, grok_auth, "breach", clause="grok.events.turn_events", evidence={"observed": "x"})
    assert answer["breach"]["runtime"] == "grok" and answer["breach"]["clause"] == "grok.events.turn_events"
    (breach,) = rows(store)
    assert (breach.runtime, breach.runtime_version, breach.reporters) == ("grok", "0.2.0", [grok])
    assert breach.flags[0]["binding"] in (elsewhere, codex)  # a live claude or codex session, never the owner
    assert runtime.CLAUSES["grok"] == {"grok.mcp.session_env", "grok.events.turn_events"}
    # A grok session reports its own clauses only.
    r = client.post("/api/adapter/runtime", headers=grok_auth, json={"clause": FLAGS, "verdict": "breach"})
    assert r.status_code == 422


def test_a_grok_breach_goes_to_the_configured_orchestrator_first(store: Store, clock: Clock) -> None:
    seen = Seen()
    rt = Runtime(store, seen.streaming, seen.polled, ORCHESTRATORS)
    grok = bind(store, "grok", "0.2.0")
    newest = bind(store, "claude", "2.1.340", workspace="D:/work/other")
    codex_orchestrator = bind(store, "codex", workspace="D:/work/codex-management")
    seen.polls[newest.id] = clock.t
    seen.polls[codex_orchestrator.id] = clock.t - 30
    rt.report(grok, "grok.mcp.session_env", "breach", {"observed": "no env"})
    (breach,) = rows(store)
    assert [f["binding"] for f in breach.flags] == [codex_orchestrator.id]
