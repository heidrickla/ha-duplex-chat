from collections.abc import Iterator
from contextlib import closing
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker.__main__ import settings_from_env
from duplex_broker.api import Settings, create_app
from duplex_broker.connector import Connector
from duplex_broker.store import Actor, Binding, Provider, Store

HOUR = 3600
DAY = 24 * HOUR
START = 1_000_000


class Clock:
    now = float(START)

    def __call__(self) -> float:
        return self.now


@pytest.fixture
def clock() -> Clock:
    return Clock()


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    with closing(Store(":memory:", now=clock, binding_idle_hours=1)) as store:
        yield store


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    settings = Settings(pairing_code="pair", services={"jobs": "jobs-token"}, stream_ping=0.01)
    with TestClient(create_app(store, settings)) as client:
        yield client


def pair(client: TestClient) -> dict[str, str]:
    response = client.post("/api/pair", json={"code": "pair"})
    assert response.status_code == 200
    return {"x-csrf-token": response.json()["csrf"]}


def register(
    store: Store, title: str, version: str = "1.0.0", provider: Provider = "claude"
) -> tuple[Binding, dict[str, str]]:
    binding, token = store.register_binding(
        provider,
        title,
        title,
        "work",
        "local",
        {"send_modes": ["auto", "queue"], "tasks": True},
        adapter={"version": version},
    )
    return binding, {"authorization": f"Bearer {token}"}


def ids(client: TestClient, headers: dict[str, str] | None = None, **query: Any) -> list[str]:
    response = client.get("/api/sessions", headers=headers, params=query)
    assert response.status_code == 200
    return [binding["id"] for binding in response.json()]


def test_sessions_disappear_at_the_window_and_return_after_one_claim(
    client: TestClient, store: Store, clock: Clock
) -> None:
    pair(client)
    device = client.post("/api/device/enroll", json={"pairing_code": "pair", "device_name": "cli"})
    assert device.status_code == 201
    owner = {"authorization": "Bearer " + device.json()["token"]}
    service = {"authorization": "Bearer jobs-token"}
    binding, adapter = register(store, "worker")
    clock.now += HOUR - 1
    assert ids(client) == ids(client, owner) == [binding.id]
    clock.now += 1
    assert ids(client) == ids(client, owner) == []
    assert client.get("/api/service/jobs/sessions", headers=service).json() == []
    assert ids(client, owner, idle=True) == [binding.id]
    status = client.get("/api/status").json()["sessions"]
    assert [(s["id"], s["active"], s["idle"]) for s in status] == [(binding.id, True, True)]

    assert client.post("/api/adapter/claim", headers=adapter).status_code == 204
    assert ids(client) == ids(client, owner) == [binding.id]
    assert ids(client, owner, idle=True) == []
    assert [s["id"] for s in client.get("/api/service/jobs/sessions", headers=service).json()] == [binding.id]


def test_a_binding_with_only_registration_time_can_expire_and_register_again(
    client: TestClient, store: Store, clock: Clock
) -> None:
    pair(client)
    binding, adapter = register(store, "worker")
    with store._write() as db:
        db.execute("UPDATE session_bindings SET heartbeat_at = NULL WHERE id = ?", (binding.id,))
    assert ids(client) == [binding.id]
    clock.now += HOUR
    assert ids(client) == []
    same, _ = store.register_binding(
        binding.provider,
        binding.native_id,
        binding.title,
        binding.workspace,
        binding.endpoint_ref,
        binding.capabilities,
        current_token=adapter["authorization"].removeprefix("Bearer "),
    )
    assert same.id == binding.id
    assert ids(client) == [binding.id]


def test_idle_authenticates_and_retired_gets_gone(client: TestClient, store: Store, clock: Clock) -> None:
    csrf = pair(client)
    binding, adapter = register(store, "worker")
    clock.now += HOUR
    assert client.get("/api/adapter/binding", headers=adapter).status_code == 200
    assert client.post(f"/api/sessions/{binding.id}/retire", headers=csrf).status_code == 200
    assert client.get("/api/adapter/binding", headers=adapter).status_code == 410
    assert client.post("/api/adapter/claim", headers=adapter).status_code == 410
    assert ids(client, idle=True) == []


def test_a_chat_keeps_the_idle_member_its_history_and_its_queue(
    client: TestClient, store: Store, clock: Clock
) -> None:
    csrf = pair(client)
    binding, token = register(store, "sleeping member")
    owner = Actor.user(store.owner)
    group = store.create_group(owner.id, "Group", "user_directed")
    store.add_member(owner, group.id, binding.id)
    store.post_message(owner, group.id, "before", "Earlier", [binding.id])
    clock.now += HOUR
    caller, adapter = register(store, "still here")
    store.add_member(owner, group.id, caller.id)

    path = f"/api/conversations/{group.id}"
    for member_view in (
        client.get(path),
        client.get(f"/api/adapter/conversations/{group.id}", headers=adapter),
    ):
        assert member_view.status_code == 200
        member = next(m for m in member_view.json()["members"] if m["id"] == binding.id)
        assert member["active"] is True and member["idle"] is True and member["title"] == binding.title

    posted = client.post(
        f"{path}/messages",
        headers=csrf,
        json={"client_message_id": "after", "text": "While idle", "recipients": [binding.id]},
    )
    assert posted.status_code == 201
    assert [d["state"] for d in posted.json()["deliveries"]] == ["queued"]
    events = client.get(f"{path}/events").json()
    assert [e["payload"]["text"] for e in events if e["type"] == "message.accepted"] == [
        "Earlier",
        "While idle",
    ]
    claimed = client.post("/api/adapter/claim", headers=token)
    assert claimed.status_code == 200 and claimed.json()["message"]["text"] == "Earlier"


def test_an_idle_adapter_does_not_set_the_highest_version(
    client: TestClient, store: Store, clock: Clock
) -> None:
    newest, adapter = register(store, "newest", "2.0.0")
    clock.now += HOUR
    older, old_adapter = register(store, "older")
    assert store.highest_adapter_version() == "1.0.0"
    assert client.get("/api/adapter/binding", headers=old_adapter).json()["adapter_behind"] is False
    assert client.post("/api/adapter/claim", headers=adapter).status_code == 204
    assert store.highest_adapter_version() == "2.0.0"
    assert client.get("/api/adapter/binding", headers=old_adapter).json()["adapter_behind"] is True
    assert store.get_binding(newest.id).active and store.get_binding(older.id).active


def test_bulk_retirement_rechecks_the_confirmed_ids_and_preserves_history(
    client: TestClient, store: Store, clock: Clock
) -> None:
    expired, expired_token = register(store, "old")
    returning, returning_token = register(store, "came back")
    unconfirmed, _ = register(store, "not in confirmation")
    owner = Actor.user(store.owner)
    convo = store.open_direct(owner.id, expired.id)
    posted = store.post_message(owner, convo.id, "hello", "Queued", None)
    clock.now += 2 * DAY
    younger, _ = register(store, "still too young")
    clock.now += 2 * HOUR
    live, _ = register(store, "live")

    body = {"days": 1, "binding_ids": [expired.id, returning.id, younger.id, live.id]}
    path = "/api/sessions/retire-idle"
    assert client.post(path, json=body, headers=expired_token).status_code == 401
    csrf = pair(client)
    candidates = ids(client, idle=True, older_than_days=1)
    assert set(candidates) == {expired.id, returning.id, unconfirmed.id}
    assert client.post("/api/adapter/claim", headers=returning_token).status_code == 204
    assert client.post(path, json=body).status_code == 403
    retired = client.post(path, json=body, headers=csrf)
    assert retired.status_code == 200 and retired.json() == {"retired": [expired.id]}
    assert client.post(path, json=body, headers=csrf).json() == {"retired": []}
    assert set(ids(client, idle=True)) == {younger.id, unconfirmed.id}
    assert store.deliveries_for(posted.message.id)[0].state == "cancelled"
    assert client.post("/api/adapter/claim", headers=expired_token).status_code == 410
    assert any(
        e["payload"].get("text") == "Queued"
        for e in client.get(f"/api/conversations/{convo.id}/events").json()
    )


def test_the_model_uses_its_heartbeat_and_the_connector_uses_its_subscription(
    store: Store, clock: Clock
) -> None:
    model, _ = register(store, "model member", provider="model")
    connector = Connector(
        store, "https://connector.example", store.owner, lambda *_: None, lambda _: None, lambda _: {}
    )
    chatgpt = connector.binding()
    clock.now += HOUR
    assert store.list_bindings(state="live") == []
    with store._write() as db:
        db.execute(
            "INSERT INTO connector_subscriptions"
            " (id, name, arguments, url, secret, refresh_before, created_at)"
            " VALUES ('sub', 'events', '{}', 'https://example.com', 'test', ?, ?)",
            (clock.now + HOUR, clock.now),
        )
    store.heartbeat(model.id)
    assert {b.id for b in store.list_bindings(state="live")} == {model.id, chatgpt.id}
    clock.now += HOUR
    assert connector.live_subscriptions() == [] and store.list_bindings(state="live") == []
    connector._heard()
    assert [b.id for b in store.list_bindings(state="live")] == [chatgpt.id]


def test_connector_directory_and_new_task_targets_exclude_idle_sessions(
    client: TestClient, store: Store, clock: Clock
) -> None:
    connector = Connector(
        store, "https://connector.example", store.owner, lambda *_: None, lambda _: None, lambda _: {}
    )
    _, worker = register(store, "worker")
    clock.now += HOUR
    _, boss = register(store, "boss")
    task = {"to": "worker", "task": "build", "done_when": "built"}
    assert [b["title"] for b in connector.sessions()["sessions"]] == ["boss"]
    response = client.post("/api/adapter/tasks", json=task, headers=boss)
    assert response.status_code == 422 and "no active" in response.json()["detail"]
    assert client.post("/api/adapter/claim", headers=worker).status_code == 204
    assert {b["title"] for b in connector.sessions()["sessions"]} == {"boss", "worker"}
    assert client.post("/api/adapter/tasks", json=task, headers=boss).status_code == 201


def test_an_open_adapter_stream_refreshes_the_persisted_heartbeat(
    client: TestClient, store: Store, clock: Clock
) -> None:
    pair(client)
    binding, token = register(store, "streaming")
    with client.websocket_connect("/api/adapter/stream", headers=token) as stream:
        assert stream.receive_json()["type"] == "ready"
        clock.now += HOUR - 60
        for _ in range(4):
            stream.receive_json()
        assert store.get_binding(binding.id).heartbeat_at == clock.now
        clock.now += 61
        assert ids(client) == [binding.id]


def test_binding_idle_hours_is_configurable(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("DUPLEX_BINDING_IDLE_HOURS", raising=False)
    assert settings_from_env().binding_idle_hours == 6
    monkeypatch.setenv("DUPLEX_BINDING_IDLE_HOURS", "2")
    assert settings_from_env().binding_idle_hours == 2
