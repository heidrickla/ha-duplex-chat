"""Spawned workers: a session or the owner asks a host's waker for a new headless session (spawns.py)."""

from __future__ import annotations

import sqlite3
import time
import uuid
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

import duplex_broker.store as store_module
from duplex_broker.api import Settings, create_app
from duplex_broker.store import Store

CODE = "pair-me"
ENROLL = "enroll-me"
WAKER = {"authorization": "Bearer waker-secret"}
HOST = "workstation"
START = 2_000_000.0
Headers = dict[str, str]


class Clock:
    def __init__(self) -> None:
        self.t = START

    def __call__(self) -> float:
        return self.t


@pytest.fixture
def clock(monkeypatch: pytest.MonkeyPatch) -> Clock:
    c = Clock()
    monkeypatch.setattr(time, "time", c)
    return c


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    s = Store(":memory:", now=clock)
    yield s
    s.close()


def app_client(store: Store, **settings: Any) -> TestClient:
    return TestClient(
        create_app(
            store,
            Settings(pairing_code=CODE, enrollment_token=ENROLL, waker_token="waker-secret", **settings),
        )
    )


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    with app_client(store) as c:
        yield c


def register(
    client: TestClient,
    title: str,
    *,
    bearer: str = ENROLL,
    native: str | None = None,
    provider: str = "claude",
    token: str = "",
) -> tuple[str, Headers]:
    r = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {bearer}"},
        json={
            "provider": provider,
            "native_id": native or uuid.uuid4().hex,
            "title": title,
            "workspace": "w",
            "endpoint_ref": "e",
            "capabilities": {"receive_messages": "verified", "send_modes": ["auto"], "tasks": True},
            "current_token": token,
        },
    )
    assert r.status_code == 201, r.text
    body = r.json()
    return body["binding"]["id"], {"authorization": f"Bearer {body['token']}"}


def owner(client: TestClient) -> Headers:
    return {"x-csrf-token": client.post("/api/pair", json={"code": CODE}).json()["csrf"]}


def poll(client: TestClient, host: str = HOST) -> dict[str, Any]:
    r = client.post(
        "/api/waker/spawns/poll", headers=WAKER, json={"host": host, "policy": {"runtimes": ["claude"]}}
    )
    assert r.status_code == 200, r.text
    body: dict[str, Any] = r.json()
    return body


def ask(client: TestClient, headers: Headers, **extra: Any) -> Any:
    body = {
        "host": HOST,
        "runtime": "claude",
        "workspace": "/work/scratch",
        "task": "say the nonce N-1",
        **extra,
    }
    return client.post("/api/adapter/spawns", headers=headers, json=body)


def claim(client: TestClient, spawn_id: str, host: str = HOST) -> Any:
    return client.post(f"/api/waker/spawns/{spawn_id}/claim", headers=WAKER, json={"host": host})


def test_a_session_spawns_a_worker_that_gets_its_task_and_is_released(
    client: TestClient, store: Store
) -> None:
    boss, boss_h = register(client, "boss")
    refused = ask(client, boss_h)
    assert refused.status_code == 422 and "no waker on workstation" in refused.json()["detail"]
    assert poll(client) == {"requests": [], "running": []}

    spawn = ask(client, boss_h, model="haiku", title="Nonce worker")
    assert spawn.status_code == 201, spawn.text
    view = spawn.json()
    assert (
        view["state"] == "requested" and view["requester"]["id"] == boss and view["title"] == "Nonce worker"
    )
    sid = view["id"].replace("-", "")
    listed = poll(client)
    assert [r["id"] for r in listed["requests"]] == [sid] and listed["running"] == []
    assert listed["requests"][0] | {"binding_id": None} == {
        "id": sid,
        "runtime": "claude",
        "workspace": "/work/scratch",
        "model": "haiku",
        "title": "Nonce worker",
        "state": "requested",
        "binding_id": None,
    }

    # Another host's waker can neither claim it nor see it.
    assert poll(client, "otherhost")["requests"] == []
    assert claim(client, sid, "otherhost").status_code == 403
    taken = claim(client, sid)
    assert taken.status_code == 200 and taken.json()["state"] == "claimed"
    token = taken.json()["token"]
    assert token.startswith("dsp_") and claim(client, sid).status_code == 409
    started = client.post(f"/api/waker/spawns/{sid}/started", headers=WAKER, json={"host": HOST, "pid": 4242})
    assert started.json()["state"] == "starting"

    # The worker's MCP server registers with the spawn token, only as the spawn's runtime.
    native = uuid.uuid4().hex
    wrong = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {token}"},
        json={
            "provider": "codex",
            "native_id": native,
            "title": "w",
            "workspace": "w",
            "endpoint_ref": "e",
            "capabilities": {},
        },
    )
    assert wrong.status_code == 403
    worker, worker_h = register(client, "Nonce worker", bearer=token, native=native)
    mine = client.get(f"/api/adapter/spawns/{sid}", headers=boss_h).json()
    assert mine["state"] == "registered" and mine["binding_id"] == worker and mine["task_id"]
    # The token registers that one session again, never another.
    again, worker_h = register(
        client, "Nonce worker", bearer=token, native=native, token=worker_h["authorization"][7:]
    )
    assert again == worker
    with pytest.raises(AssertionError):
        register(client, "Intruder", bearer=token)

    # The initial text is a delegated task from the requester, read by the worker like any task.
    claimed = client.post("/api/adapter/claim", headers=worker_h).json()
    assert (
        claimed["message"]["text"].startswith("Task ") and "say the nonce N-1" in claimed["message"]["text"]
    )
    task_id = mine["task_id"]
    # A spawned worker cannot itself ask for workers.
    nested = ask(client, worker_h)
    assert nested.status_code == 403 and "spawned worker" in nested.json()["detail"]
    reported = client.post(
        f"/api/adapter/tasks/{task_id}/report", headers=worker_h, json={"outcome": "done", "result": "N-1"}
    )
    assert reported.status_code == 200, reported.text
    assert client.get(f"/api/adapter/tasks/{task_id}", headers=boss_h).json()["result"] == "N-1"

    # Release: the waker sees it, stops the worker and reports; the binding is retired and the token dead.
    released = client.post(f"/api/adapter/spawns/{sid}/release", headers=boss_h, json={"reason": "done"})
    assert released.json()["state"] == "registered" and released.json()["release_requested"] is True
    assert poll(client)["running"][0]["release"] is True
    end = client.post(f"/api/waker/spawns/{sid}/ended", headers=WAKER, json={"host": HOST, "how": "released"})
    assert end.json()["state"] == "released"
    final = client.get(f"/api/adapter/spawns/{sid}", headers=boss_h).json()
    assert final["state"] == "released" and final["reason"] == "released: done" and final["ended_at"]
    assert store.get_binding(worker).active is False
    assert poll(client) == {"requests": [], "running": []}
    gone = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {token}"},
        json={
            "provider": "claude",
            "native_id": native,
            "title": "w",
            "workspace": "w",
            "endpoint_ref": "e",
            "capabilities": {},
        },
    )
    assert gone.status_code == 401
    # A repeat end report changes nothing.
    repeat = client.post(
        f"/api/waker/spawns/{sid}/ended", headers=WAKER, json={"host": HOST, "how": "exited"}
    )
    assert repeat.json()["state"] == "released"


def test_a_refusal_by_the_waker_fails_the_request_before_any_token(client: TestClient) -> None:
    _, boss_h = register(client, "boss")
    poll(client)
    sid = ask(client, boss_h, workspace="/etc").json()["id"].replace("-", "")
    failed = client.post(
        f"/api/waker/spawns/{sid}/failed",
        headers=WAKER,
        json={"host": HOST, "reason": "workspace /etc is outside the policy's workspace roots"},
    )
    assert failed.json()["state"] == "failed"
    view = client.get(f"/api/adapter/spawns/{sid}", headers=boss_h).json()
    assert view["state"] == "failed" and "outside the policy" in view["reason"]
    assert claim(client, sid).status_code == 409
    assert client.get("/api/adapter/spawns?open=1", headers=boss_h).json() == []


def test_a_worker_that_ends_with_its_task_open_fails_the_task(client: TestClient, store: Store) -> None:
    _, boss_h = register(client, "boss")
    poll(client)
    sid = ask(client, boss_h).json()["id"].replace("-", "")
    token = claim(client, sid).json()["token"]
    worker, _ = register(client, "w1", bearer=token)
    task_id = client.get(f"/api/adapter/spawns/{sid}", headers=boss_h).json()["task_id"]
    ending = client.post(
        f"/api/waker/spawns/{sid}/ended",
        headers=WAKER,
        json={"host": HOST, "how": "idle", "detail": "idle 30 min"},
    )
    assert ending.json()["state"] == "expired"
    task = client.get(f"/api/adapter/tasks/{task_id}", headers=boss_h).json()
    assert task["status"] == "failed" and "spawned worker ended" in task["result"]
    assert store.get_binding(worker).active is False


def test_requests_expire_unclaimed_and_claims_fail_unregistered(client: TestClient, clock: Clock) -> None:
    _, boss_h = register(client, "boss")
    poll(client)
    first = ask(client, boss_h).json()["id"]
    clock.t += 601
    poll(client)
    view = client.get(f"/api/adapter/spawns/{first}", headers=boss_h).json()
    assert view["state"] == "expired" and "no waker on workstation claimed it" in view["reason"]
    second = ask(client, boss_h).json()["id"].replace("-", "")
    claim(client, second)
    clock.t += 301
    assert poll(client)["running"] == []
    view = client.get(f"/api/adapter/spawns/{second}", headers=boss_h).json()
    assert view["state"] == "failed" and "did not register" in view["reason"]
    # A host whose waker went quiet takes no new request.
    clock.t += 121
    assert "no waker on workstation takes spawns now" in ask(client, boss_h).json()["detail"]


def test_spawn_requires_owner_holds_a_session_request_until_approved(store: Store) -> None:
    with app_client(store, spawn_requires_owner=True) as client:
        _, boss_h = register(client, "boss")
        poll(client)
        held = ask(client, boss_h).json()
        sid = held["id"].replace("-", "")
        assert held["state"] == "awaiting_approval" and poll(client)["requests"] == []
        h = owner(client)
        notices = [
            c for c in client.get("/api/conversations", headers=h).json() if c["title"] == "Duplex broker"
        ]
        assert notices, "the owner is told a spawn waits for approval"
        listed = client.get("/api/spawns?open=1", headers=h).json()
        assert [s["id"] for s in listed] == [sid]
        approved = client.post(f"/api/spawns/{sid}/approve", headers=h)
        assert approved.json()["state"] == "requested"
        assert [r["id"] for r in poll(client)["requests"]] == [sid]
        assert client.post(f"/api/spawns/{sid}/approve", headers=h).status_code == 409
        # The owner's own request never waits, and a release before any start ends it at once.
        mine = client.post(
            "/api/spawns", headers=h, json={"host": HOST, "runtime": "codex", "workspace": "/w", "task": "t"}
        ).json()
        assert mine["state"] == "requested" and mine["requester"] == {
            "kind": "user",
            "id": "owner",
            "title": "owner",
        }
        gone = client.post(f"/api/spawns/{mine['id']}/release", headers=h).json()
        assert gone["state"] == "released" and gone["reason"] == "released before a worker started"


def test_an_owner_spawn_sends_its_task_as_a_direct_message(client: TestClient) -> None:
    h = owner(client)
    poll(client)
    sid = client.post(
        "/api/spawns",
        headers=h,
        json={"host": HOST, "runtime": "claude", "workspace": "/w", "task": "count to 3"},
    ).json()["id"]
    token = claim(client, sid).json()["token"]
    _, worker_h = register(client, "w2", bearer=token)
    (view,) = [s for s in client.get("/api/spawns", headers=h).json() if s["id"] == sid]
    assert view["state"] == "registered" and view["conversation_id"] and view["task_id"] is None
    claimed = client.post("/api/adapter/claim", headers=worker_h).json()
    assert claimed["message"]["text"].startswith("count to 3")
    hosts = client.get("/api/spawn-hosts", headers=h).json()
    assert (
        hosts[0]["host"] == HOST
        and hosts[0]["taking"] is True
        and hosts[0]["policy"] == {"runtimes": ["claude"]}
    )


@pytest.mark.parametrize("model", ["claude-opus-5-6", "claude-sonnet-5-6", "claude-opus-5-6[1m]"])
def test_a_spawn_keeps_the_model_name_it_was_asked_for(client: TestClient, model: str) -> None:
    _, boss_h = register(client, "boss")
    h = owner(client)
    poll(client)
    body = {"host": HOST, "runtime": "claude", "workspace": "/w", "task": "t", "model": model}
    asked = [ask(client, boss_h, model=model), client.post("/api/spawns", headers=h, json=body)]
    assert [(r.status_code, r.json()["model"]) for r in asked] == [(201, model)] * 2
    assert [r["model"] for r in poll(client)["requests"]] == [model] * 2
    assert [claim(client, r.json()["id"]).json()["model"] for r in asked] == [model] * 2
    assert [s["model"] for s in client.get("/api/spawns", headers=h).json()] == [model] * 2


def test_only_the_requester_or_the_owner_reads_or_releases_a_spawn(client: TestClient) -> None:
    _, boss_h = register(client, "boss")
    _, other_h = register(client, "other")
    poll(client)
    sid = ask(client, boss_h).json()["id"]
    assert client.get(f"/api/adapter/spawns/{sid}", headers=other_h).status_code == 403
    assert client.post(f"/api/adapter/spawns/{sid}/release", headers=other_h).status_code == 403
    assert client.get("/api/adapter/spawns", headers=other_h).json() == []
    assert ask(client, boss_h, host="Bad Host").status_code == 422
    assert ask(client, boss_h, model="--dangerous").status_code == 422
    assert ask(client, boss_h, runtime="opencode").status_code == 422
    no_waker = client.post("/api/waker/spawns/poll", json={"host": HOST})
    assert no_waker.status_code == 401


def test_a_schema_26_database_upgrades_through_flows_and_spawns_to_the_current_schema(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "v26.db"
    with monkeypatch.context() as old:
        old.setattr(store_module, "SCHEMA_VERSION", 26)
        Store(path).close()
    upgraded = Store(path)
    try:
        assert upgraded.schema == store_module.SCHEMA_VERSION
    finally:
        upgraded.close()
    check = sqlite3.connect(path)
    try:
        tables = {r[0] for r in check.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
    finally:
        check.close()
    assert {"flow_definitions", "flow_runs", "spawns", "spawn_hosts"} <= tables
