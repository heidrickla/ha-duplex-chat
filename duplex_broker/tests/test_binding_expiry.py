from collections.abc import Iterator
from contextlib import closing
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

import duplex_broker.store as store_module
from duplex_broker import handoffs, resume, tasks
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
    settings = Settings(
        pairing_code="pair", enrollment_token="enroll", services={"jobs": "jobs-token"}, stream_ping=0.01
    )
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


def test_age_limit_is_strict_and_background_contact_never_refreshes_it(
    client: TestClient, store: Store, clock: Clock
) -> None:
    csrf = pair(client)
    binding, adapter = register(store, "worker")
    clock.now += 7 * DAY
    assert ids(client, idle=True) == [binding.id]
    assert ids(client, expired=True) == []
    assert client.post("/api/adapter/heartbeat", headers=adapter).status_code == 204
    assert ids(client) == [binding.id]

    clock.now += 1
    idle_claim = {"turn": {"state": "idle", "seq": 1}}
    assert client.post("/api/adapter/claim", headers=adapter, json=idle_claim).status_code == 204
    assert client.get("/api/adapter/binding", headers=adapter).json()["expired"] is True
    assert ids(client) == ids(client, idle=True) == []
    assert ids(client, expired=True, older_than_days=7) == [binding.id]
    [status] = client.get("/api/status").json()["sessions"]
    assert (status["active"], status["idle"], status["expired"]) == (True, False, True)
    assert status["heartbeat_at"] == clock.now - 1
    assert status["last_activity_at"] == START
    assert (
        client.get("/api/service/jobs/sessions", headers={"authorization": "Bearer jobs-token"}).json() == []
    )
    assert client.post(
        "/api/sessions/retire-idle", headers=csrf, json={"days": 7, "binding_ids": [binding.id]}
    ).json() == {"retired": []}

    registration = {
        "provider": binding.provider,
        "native_id": binding.native_id,
        "title": binding.title,
        "workspace": binding.workspace,
        "endpoint_ref": binding.endpoint_ref,
        "capabilities": binding.capabilities,
    }
    endpoint = "/api/adapter/register"
    enrollment = {"authorization": "Bearer enroll"}
    assert client.post(endpoint, headers=enrollment, json=registration).status_code == 409
    registration["current_token"] = adapter["authorization"].removeprefix("Bearer ")
    resumed = client.post(endpoint, headers=enrollment, json=registration)
    assert resumed.status_code == 201
    same = resumed.json()["binding"]
    assert same["id"] == binding.id and same["lease_generation"] == binding.lease_generation + 1
    assert same["last_activity_at"] == clock.now and same["expired"] is False
    assert ids(client) == [binding.id] and ids(client, expired=True) == []
    new_adapter = {"authorization": "Bearer " + resumed.json()["token"]}

    assert client.post(f"/api/sessions/{binding.id}/retire", headers=csrf).status_code == 200
    assert client.post("/api/adapter/claim", headers=new_adapter).status_code == 410
    [status] = client.get("/api/status").json()["sessions"]
    assert (status["active"], status["idle"], status["expired"]) == (False, False, False)


def test_aged_out_direct_and_group_history_survive_and_real_reads_restore_reachability(
    client: TestClient, store: Store, clock: Clock
) -> None:
    csrf = pair(client)
    old, adapter = register(store, "old")
    owner = Actor.user(store.owner)
    group = store.create_group(owner.id, "Group", "user_directed")
    direct = store.open_direct(owner.id, old.id)
    store.add_member(owner, group.id, old.id)
    body = {"client_message_id": "before", "text": "Earlier", "recipients": [old.id]}
    base = f"/api/conversations/{group.id}"
    posted = client.post(f"{base}/messages", headers=csrf, json=body)
    [delivery] = posted.json()["deliveries"]
    assert store.claim_next(old.id, old.lease_generation) is not None
    store.transition(delivery["id"], old.id, old.lease_generation, "accepted")
    store.transition(delivery["id"], old.id, old.lease_generation, "consumed")
    store.post_message(Actor.binding(old.id), direct.id, "old-reply", "Earlier direct message")
    clock.now += 7 * DAY + 1
    current, current_auth = register(store, "current")
    store.add_member(owner, group.id, current.id)
    assert ids(client) == [current.id] and ids(client, expired=True) == [old.id]

    member = next(m for m in client.get(base).json()["members"] if m["id"] == old.id)
    assert (member["active"], member["idle"], member["expired"]) == (False, False, True)
    adapter_base = f"/api/adapter/conversations/{group.id}"
    agent_group = client.get(adapter_base, headers=current_auth).json()
    other = next(m for m in agent_group["members"] if m["id"] == old.id)
    assert (other["active"], other["expired"]) == (False, True)
    assert client.post(f"{base}/messages", headers=csrf, json=body).status_code == 200
    new = client.post(f"{base}/messages", headers=csrf, json={**body, "client_message_id": "new"})
    assert (new.status_code, new.json()["error"]) == (422, "no_recipient")
    service = {"authorization": "Bearer jobs-token"}
    assert (
        client.post(
            "/api/service/jobs/requests",
            headers=service,
            json={"to": old.id, "client_message_id": "new", "text": "request"},
        ).status_code
        == 422
    )
    assert (
        client.post(
            "/api/adapter/tasks",
            headers=current_auth,
            json={"to": "old", "task": "build", "done_when": "built"},
        ).status_code
        == 422
    )
    assert (
        client.post("/api/direct-conversations", headers=csrf, json={"binding_id": old.id}).json()["id"]
        == direct.id
    )
    assert any(
        e["payload"].get("text") == "Earlier direct message"
        for e in client.get(f"/api/conversations/{direct.id}/events").json()
    )
    assert client.get(f"{adapter_base}/events", headers=adapter, params={"after": 1000}).json() == []
    assert ids(client, expired=True) == [old.id]
    assert any(
        e["payload"].get("text") == "Earlier"
        for e in client.get(f"{adapter_base}/events", headers=adapter).json()
    )
    assert set(ids(client)) == {old.id, current.id}
    assert store.get_binding(old.id).last_activity_at == clock.now
    assert (
        client.post(f"{base}/messages", headers=csrf, json={**body, "client_message_id": "new"}).status_code
        == 201
    )


def test_only_new_verified_turn_work_and_messages_extend_activity(
    client: TestClient, store: Store, clock: Clock
) -> None:
    pair(client)
    binding, adapter = register(store, "worker")
    direct = store.open_direct(store.owner, binding.id)
    clock.now += 7 * DAY + 1
    assert ids(client, expired=True) == [binding.id]

    def turn(state: str, seq: int) -> bool:
        result = client.post("/api/adapter/turn", headers=adapter, json={"state": state, "seq": seq})
        assert result.status_code == 200
        return bool(result.json()["applied"])

    assert turn("busy", 1) is True
    was_active = clock.now
    assert ids(client) == [binding.id]
    clock.now += 7 * DAY + 1
    assert turn("idle", 1) is False
    assert turn("busy", 2) is True
    assert store.get_binding(binding.id).last_activity_at == was_active
    assert ids(client, expired=True) == [binding.id]

    message = {"conversation_id": direct.id, "client_message_id": "hello", "text": "I'm back"}
    assert client.post("/api/adapter/messages", headers=adapter, json=message).status_code == 201
    assert store.get_binding(binding.id).last_activity_at == clock.now
    clock.now += 7 * DAY + 1
    assert client.post("/api/adapter/messages", headers=adapter, json=message).status_code == 200
    assert ids(client, expired=True) == [binding.id]


def test_aged_sessions_leave_pending_work_in_broker_custody(store: Store, clock: Clock) -> None:
    owner = Actor.user(store.owner)
    queued, _ = register(store, "queued")
    request, _ = register(store, "request")
    requester, _ = register(store, "requester")
    assignee, _ = register(store, "assignee")
    notice, _ = register(store, "notice")
    planned, _ = register(store, "planned", provider="codex")
    abandoned, _ = register(store, "abandoned")
    direct = store.open_direct(owner.id, queued.id)
    queued_post = store.post_message(owner, direct.id, "mail", "Queued")
    service_request, _ = store.post_request("jobs", request.id, "request", "read without an answer")
    task = tasks.create_task(store, requester, assignee.id, "work", "done", None, "auto")
    for binding in (request, assignee):
        claimed = store.claim_next(binding.id, binding.lease_generation)
        assert claimed is not None
        delivery, _ = claimed
        store.transition(delivery.id, binding.id, binding.lease_generation, "accepted")
        store.transition(delivery.id, binding.id, binding.lease_generation, "consumed")
    store.post_notice("jobs", notice.id, "notice", "Unread notice")
    resume.record_limit(store, planned, "run", "codex-rollout", "limit", clock.now, clock.now + 8 * DAY)

    clock.now += 7 * DAY + 1
    assert store.list_bindings(state="idle") == []
    assert {b.id for b in store.list_bindings(state="expired")} == {
        queued.id,
        request.id,
        requester.id,
        assignee.id,
        notice.id,
        planned.id,
        abandoned.id,
    }
    assert handoffs.sweep(store) == 0
    with store._read() as db:
        # Mail, the two live task duties and a resume. A request past its
        # own deadline stays in the request history and cannot be answered.
        assert handoffs.counts(db) == {"queued": 4, "transferred": 0, "acknowledged": 0}
    assert store.request("jobs", "request")["state"] == "expired"
    assert store.deliveries_for(queued_post.message.id)[0].state == "queued"
    assert store.request("jobs", "request")["message_id"] == service_request["message_id"]
    assert store.request("jobs", "request")["delivery"]["state"] == "consumed"
    assert tasks.get_task(store, assignee, task["id"])["status"] == "working"
    assert store.notice_senders(notice.id)[0]["unread"] == 1
    assert store.read_notices(notice.id, "jobs")["unread"] == 0
    assert store.get_binding(notice.id).last_activity_at == clock.now


def test_upgrade_uses_historical_posts_and_reads_but_ignores_recent_heartbeats(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, clock: Clock
) -> None:
    path = tmp_path / "v24.sqlite"
    with monkeypatch.context() as old:
        old.setattr(store_module, "SCHEMA_VERSION", 24)
        with closing(Store(path, now=clock)) as previous:
            abandoned, _ = register(previous, "abandoned")
            worker, _ = register(previous, "finished turn")
            writer, _ = register(previous, "writer")
            reader, _ = register(previous, "reader")
            direct = previous.open_direct(previous.owner, writer.id)
            inbox = previous.open_direct(previous.owner, reader.id)
            posted = previous.post_message(Actor.user(previous.owner), inbox.id, "mail", "To read")
            clock.now += 2 * DAY
            previous.post_message(Actor.binding(writer.id), direct.id, "posted", "A historical reply")
            clock.now += DAY
            delivery = previous.claim_next(reader.id, reader.lease_generation)
            assert delivery is not None and delivery[1].id == posted.message.id
            previous.transition(delivery[0].id, reader.id, reader.lease_generation, "accepted")
            previous.transition(delivery[0].id, reader.id, reader.lease_generation, "consumed")
            clock.now += 6 * DAY
            previous.heartbeat(abandoned.id)
            tasks.report_turn(previous, abandoned, "idle", None, 1)
            tasks.report_turn(previous, worker, "busy", None, 1)
            tasks.report_turn(previous, worker, "idle", None, 2)

    with closing(Store(path, now=clock)) as current:
        assert current.schema == store_module.SCHEMA_VERSION
        assert [b.id for b in current.list_bindings(state="expired")] == [abandoned.id]
        assert current.get_binding(writer.id).last_activity_at == START + 2 * DAY
        assert current.get_binding(reader.id).last_activity_at == START + 3 * DAY
        assert current.get_binding(worker.id).last_activity_at == clock.now
        assert current.get_binding(abandoned.id).last_activity_at == START
        assert current.get_binding(abandoned.id).heartbeat_at == clock.now
        assert current.deliveries_for(posted.message.id)[0].state == "consumed"
        assert current.open_direct(current.owner, writer.id).id == direct.id

    with closing(Store(path, now=clock)) as reopened:
        assert [b.id for b in reopened.list_bindings(state="expired")] == [abandoned.id]
