"""Notices conversations, a session post that would reach nobody, and a lost adapter token's recovery."""

from __future__ import annotations

import sqlite3
import uuid
from collections.abc import Iterator
from contextlib import closing
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker import store as store_module
from duplex_broker.api import Settings, create_app
from duplex_broker.ids import reply_id
from duplex_broker.store import NOTICE_DELIVERED_BEFORE, NOTICE_NOT_DELIVERED, Actor, NoRecipient, Store

ENROLL = "enroll-me"
CODE = "pair-me"
SERVICES = {"forge-queue": "fq-test", "forge-review": "fr-test"}


@pytest.fixture
def store() -> Iterator[Store]:
    s = Store(":memory:")
    yield s
    s.close()


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    settings = Settings(pairing_code=CODE, enrollment_token=ENROLL, services=SERVICES, owner_name="Sam")
    with TestClient(create_app(store, settings)) as c:
        yield c


def registration(native: str, title: str = "claude session", token: str = "") -> dict[str, Any]:
    return {
        "provider": "claude",
        "native_id": native,
        "title": title,
        "workspace": "/work",
        "endpoint_ref": "local",
        "capabilities": {"tasks": True},
        "current_token": token,
    }


def register(
    client: TestClient, native: str | None = None, title: str = "claude session"
) -> tuple[str, dict[str, str]]:
    answer = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json=registration(native or uuid.uuid4().hex, title),
    )
    assert answer.status_code == 201, answer.text
    body = answer.json()
    return body["binding"]["id"], {"authorization": f"Bearer {body['token']}"}


def notice(client: TestClient, service: str, binding: str, text: str, cid: str | None = None) -> Any:
    return client.post(
        f"/api/service/{service}/notices",
        json={"binding_id": binding, "client_message_id": cid or uuid.uuid4().hex, "text": text},
        headers={"authorization": f"Bearer {SERVICES[service]}"},
    )


def paired(client: TestClient) -> dict[str, str]:
    answer = client.post("/api/pair", json={"code": CODE})
    assert answer.status_code == 200, answer.text
    return {"x-csrf-token": answer.json()["csrf"]}


# Notices conversations


def test_a_notice_wakes_nobody_and_is_read_on_demand(client: TestClient) -> None:
    binding, session = register(client)
    first = notice(client, "forge-queue", binding, "job 1 queued", "job-1")
    assert first.status_code == 201 and first.json()["kind"] == "notices"
    again = notice(client, "forge-queue", binding, "job 1 queued", "job-1")
    assert again.status_code == 200 and again.json()["message_id"] == first.json()["message_id"]
    for n in (2, 3):
        assert notice(client, "forge-queue", binding, f"job {n} queued").status_code == 201
    assert client.post("/api/adapter/claim", headers=session).status_code == 204

    [listed] = client.get("/api/adapter/notices", headers=session).json()["senders"]
    assert (listed["sender"], listed["notices"], listed["unread"]) == ("forge-queue", 3, 3)
    page = client.get("/api/adapter/notices/forge-queue?limit=2", headers=session).json()
    assert [n["text"] for n in page["notices"]] == [
        "[forge-queue status data] job 1 queued",
        "[forge-queue status data] job 2 queued",
    ]
    assert page["unread"] == 1 and page["next_after"] == page["notices"][-1]["seq"]
    rest = client.get("/api/adapter/notices/forge-queue", headers=session).json()
    assert [n["text"] for n in rest["notices"]] == ["[forge-queue status data] job 3 queued"]
    assert rest["unread"] == 0 and rest["next_after"] is None
    # An earlier page read again leaves the read mark where it is.
    earlier = client.get("/api/adapter/notices/forge-queue?after=0&limit=1", headers=session).json()
    assert len(earlier["notices"]) == 1 and earlier["unread"] == 0
    assert client.get("/api/adapter/notices", headers=session).json()["senders"][0]["unread"] == 0
    assert client.get("/api/adapter/notices/forge-review", headers=session).status_code == 404


def test_each_sender_and_session_has_its_own_notices_conversation(client: TestClient) -> None:
    one, session = register(client)
    two, _ = register(client)
    a = notice(client, "forge-queue", one, "a").json()["conversation_id"]
    b = notice(client, "forge-review", one, "b").json()["conversation_id"]
    c = notice(client, "forge-queue", two, "c").json()["conversation_id"]
    assert len({a, b, c}) == 3
    assert notice(client, "forge-queue", one, "a2").json()["conversation_id"] == a
    senders = client.get("/api/adapter/notices", headers=session).json()["senders"]
    assert sorted(s["sender"] for s in senders) == ["forge-queue", "forge-review"]
    conversation = client.get(f"/api/adapter/conversations/{a}", headers=session).json()
    assert conversation["kind"] == "notices"


def test_the_old_notify_route_writes_the_same_notices_conversation(client: TestClient) -> None:
    binding, session = register(client)
    old = client.post(
        "/api/service/forge-queue/notify",
        json={"binding_id": binding, "client_message_id": "x", "text": "via notify"},
        headers={"authorization": "Bearer fq-test"},
    )
    assert old.status_code == 201
    assert old.json()["deprecated"] == "use POST /api/service/forge-queue/notices"
    new = notice(client, "forge-queue", binding, "via notices")
    assert new.json()["conversation_id"] == old.json()["conversation_id"]
    assert client.post("/api/adapter/claim", headers=session).status_code == 204
    texts = [
        n["text"] for n in client.get("/api/adapter/notices/forge-queue", headers=session).json()["notices"]
    ]
    assert texts == ["[forge-queue status data] via notify", "[forge-queue status data] via notices"]


def test_a_service_reaches_only_its_own_notices(client: TestClient) -> None:
    binding, _ = register(client)
    assert (
        client.post(
            "/api/service/forge-queue/notices",
            json={"binding_id": binding, "client_message_id": "x", "text": "t"},
            headers={"authorization": "Bearer fr-test"},
        ).status_code
        == 401
    )
    assert client.get("/api/adapter/notices", headers={"authorization": "Bearer fq-test"}).status_code == 403


# A post that reaches nobody


def test_a_session_post_into_its_notices_is_refused_naming_who_it_can_address(
    client: TestClient,
) -> None:
    binding, session = register(client)
    conversation = notice(client, "forge-queue", binding, "done").json()["conversation_id"]
    refused = client.post(
        "/api/adapter/messages",
        json={"conversation_id": conversation, "client_message_id": "r1", "text": "thanks"},
        headers=session,
    )
    assert refused.status_code == 422, refused.text
    assert refused.json()["error"] == "no_recipient"
    detail = refused.json()["detail"]
    assert "forge-queue reads nothing in its notices" in detail
    assert "Sessions you can address here: none" in detail
    assert "Sam has no direct conversation open with this session" in detail
    csrf = paired(client)
    direct = client.post("/api/direct-conversations", json={"binding_id": binding}, headers=csrf).json()
    again = client.post(
        "/api/adapter/messages",
        json={"conversation_id": conversation, "client_message_id": "r2", "text": "thanks"},
        headers=session,
    )
    assert f"write in your direct conversation with Sam, {reply_id(direct['id'])}" in again.json()["detail"]
    # The owner's direct conversation still takes a reply without `to`.
    replied = client.post(
        "/api/adapter/messages",
        json={"conversation_id": direct["id"], "client_message_id": "r3", "text": "hello Sam"},
        headers=session,
    )
    assert replied.status_code == 201, replied.text


def test_a_task_conversation_post_without_to_is_refused_and_with_to_goes(client: TestClient) -> None:
    requester, asking = register(client, title="Builder")
    assignee, _ = register(client, title="Reviewer")
    task = client.post(
        "/api/adapter/tasks",
        json={"to": assignee, "task": "review it", "done_when": "reviewed"},
        headers=asking,
    ).json()
    refused = client.post(
        "/api/adapter/messages",
        json={"conversation_id": task["conversation_id"], "client_message_id": "t1", "text": "any news?"},
        headers=asking,
    )
    assert refused.status_code == 422 and refused.json()["error"] == "no_recipient"
    assert "nobody reads a task's conversation" in refused.json()["detail"]
    assert f"Sessions you can address here: Reviewer ({reply_id(assignee)})" in refused.json()["detail"]
    sent = client.post(
        "/api/adapter/messages",
        json={
            "conversation_id": task["conversation_id"],
            "client_message_id": "t2",
            "text": "any news?",
            "recipients": [assignee],
        },
        headers=asking,
    )
    assert sent.status_code == 201, sent.text
    assert [r["binding_id"] for r in sent.json()["recipients_seen"]] == [assignee]
    assert requester != assignee


def test_a_group_reply_without_to_still_reaches_the_owner(store: Store) -> None:
    one, _ = store.register_binding("claude", "n1", "One", "w", "e", {})
    two, _ = store.register_binding("codex", "n2", "Two", "w", "e", {})
    group = store.create_group(store.owner, "g").id
    for member in (one, two):
        store.add_member(Actor.user(store.owner), group, member.id)
    peer = store.post_message(Actor.binding(two.id), group, "p", "hi", [one.id]).message
    reply = store.post_message(Actor.binding(one.id), group, "r", "noted", parent_id=peer.id)
    assert reply.deliveries == ()
    assert store.envelope(reply.message)["to"] == [{"kind": "user", "id": store.owner, "title": store.owner}]


def test_the_store_refuses_a_post_into_notices_with_no_recipient(store: Store) -> None:
    binding, _ = store.register_binding("claude", "n", "One", "w", "e", {})
    conversation, _ = store.post_notice("ci", binding.id, "c", "built")
    with pytest.raises(NoRecipient):
        store.post_message(Actor.binding(binding.id), conversation.id, "x", "thanks")
    with pytest.raises(store_module.Invalid, match="no recipients"):
        store.post_message(Actor.service("ci"), conversation.id, "y", "z", [binding.id])


# Schema 16


def test_schema16_turns_each_service_direct_conversation_into_its_notices(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "schema15.db"
    monkeypatch.setattr(store_module, "SCHEMA_VERSION", 15)
    # Before schema 17 a service was stored as a user other than the owner.
    monkeypatch.setattr(Store, "_owner_actor", lambda self, owner: Actor.user(owner))
    old = Store(path, owner="owner")
    binding, _ = old.register_binding("claude", "n", "Session One", "w", "e", {})
    service_dm = old.open_direct("forge-queue", binding.id)
    read = old.post_message(
        Actor.user("forge-queue"), service_dm.id, "n1", "[forge-queue status data] a", [binding.id]
    )
    queued = old.post_message(
        Actor.user("forge-queue"), service_dm.id, "n2", "[forge-queue status data] b", [binding.id]
    )
    owner_dm = old.open_direct("owner", binding.id)
    owners = old.post_message(Actor.user("owner"), owner_dm.id, "o1", "from the owner")
    with old._write() as db:  # the first notice was handed over and read before the upgrade
        for state in ("dispatching", "accepted", "consumed"):
            old._set_state(db, read.deliveries[0].id, state, None, Actor.binding(binding.id))
    old.close()
    monkeypatch.undo()

    upgraded = Store(path, owner="owner")
    assert upgraded.schema == store_module.SCHEMA_VERSION
    # Schema 17: the service is a service everywhere it was stored, and the owner stays the user.
    with upgraded._read() as db:
        kinds = {
            (r["actor_kind"], r["actor_id"])
            for r in db.execute("SELECT actor_kind, actor_id FROM messages WHERE actor_id != 'broker'")
        }
        members = {
            (r["member_kind"], r["member_id"])
            for r in db.execute("SELECT member_kind, member_id FROM conversation_members")
        }
    assert kinds == {("service", "forge-queue"), ("user", "owner")}
    assert ("service", "forge-queue") in members and ("user", "owner") in members
    assert ("user", "forge-queue") not in members
    envelope = upgraded.envelope(read.message)
    assert envelope["from"] == {"kind": "service", "id": "forge-queue", "title": "forge-queue"}
    converted = upgraded.get_conversation(Actor.binding(binding.id), service_dm.id)
    assert (converted.kind, converted.title) == ("notices", "Notices from forge-queue")
    assert upgraded.get_conversation(Actor.binding(binding.id), owner_dm.id).kind == "direct"
    with upgraded._read() as db:
        states = {
            r["id"]: (r["state"], r["reason"])
            for r in db.execute("SELECT id, state, reason FROM deliveries").fetchall()
        }
    assert states[queued.deliveries[0].id] == ("cancelled", NOTICE_NOT_DELIVERED)
    # Schema 19: the notice handed over and read before schema 16 is no request, so its delivery ends.
    assert states[read.deliveries[0].id] == ("responded", NOTICE_DELIVERED_BEFORE)
    assert states[owners.deliveries[0].id][0] == "queued"
    # What came before the upgrade counts as read; a new notice lands in the same conversation.
    assert upgraded.notice_senders(binding.id)[0]["unread"] == 0
    again, posted = upgraded.post_notice("forge-queue", binding.id, "n3", "[forge-queue status data] c")
    assert again.id == service_dm.id and posted.deliveries == ()
    assert [n["text"] for n in upgraded.read_notices(binding.id, "forge-queue")["notices"]] == [
        "[forge-queue status data] c"
    ]
    upgraded.close()
    with closing(sqlite3.connect(path)) as db, db:
        assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        with pytest.raises(sqlite3.IntegrityError):
            db.execute(
                "INSERT INTO conversations (id, kind, title, owner, mode, created_at)"
                " VALUES ('x', 'notices', 't', 'o', 'user_directed', 1)"
            )
        with pytest.raises(sqlite3.IntegrityError):
            db.execute(
                "INSERT INTO conversations (id, kind, title, owner, mode, dm_binding_id, created_at)"
                " VALUES ('y', 'bogus', 't', 'o', 'user_directed', ?, 1)",
                (binding.id,),
            )


# A lost adapter token


def test_a_lost_token_asks_the_owner_and_moves_nothing_until_release(client: TestClient) -> None:
    binding, session = register(client, native="lost-1")
    enroll = {"authorization": f"Bearer {ENROLL}"}
    lost = client.post("/api/adapter/register", headers=enroll, json=registration("lost-1"))
    assert lost.status_code == 409
    assert (
        client.post("/api/adapter/recover", json={"provider": "claude", "native_id": "lost-1"}).status_code
        == 401
    )
    asked = client.post(
        "/api/adapter/recover", headers=enroll, json={"provider": "claude", "native_id": "lost-1"}
    )
    assert asked.status_code == 200, asked.text
    assert asked.json() == {
        "binding_id": binding,
        "state": "requested",
        "notified": True,
        "holder_live": False,
        "owner_name": "Sam",
    }
    repeat = client.post(
        "/api/adapter/recover", headers=enroll, json={"provider": "claude", "native_id": "lost-1"}
    )
    assert repeat.json()["notified"] is False
    # Asking moved nothing: the holder's token still works and a tokenless registration is still refused.
    assert client.post("/api/adapter/claim", headers=session).status_code == 204
    assert (
        client.post(
            "/api/adapter/recover", headers=enroll, json={"provider": "claude", "native_id": "lost-1"}
        ).json()["holder_live"]
        is True
    )
    assert (
        client.post("/api/adapter/register", headers=enroll, json=registration("lost-1")).status_code == 409
    )
    csrf = paired(client)
    [broker] = [
        c for c in client.get("/api/conversations", headers=csrf).json() if c["title"] == "Duplex broker"
    ]
    events = client.get(f"/api/conversations/{broker['id']}/events", headers=csrf).json()
    told = [
        e
        for e in events
        if e["type"] == "message.accepted" and "lost its adapter token" in e["payload"]["text"]
    ]
    assert len(told) == 1 and f"duplex owner release {reply_id(binding)}" in told[0]["payload"]["text"]
    # The owner's release is what lets the session back in, under the same binding.
    assert client.post(f"/api/sessions/{binding}/release", headers=csrf).status_code == 200
    back = client.post("/api/adapter/register", headers=enroll, json=registration("lost-1"))
    assert back.status_code == 201 and back.json()["binding"]["id"] == binding
    assert client.post("/api/adapter/claim", headers=session).status_code == 403


def test_recovery_names_only_an_active_binding(client: TestClient) -> None:
    enroll = {"authorization": f"Bearer {ENROLL}"}
    unknown = client.post(
        "/api/adapter/recover", headers=enroll, json={"provider": "claude", "native_id": "none"}
    )
    assert unknown.status_code == 404
    binding, _ = register(client, native="r-2")
    csrf = paired(client)
    assert client.post(f"/api/sessions/{binding}/release", headers=csrf).status_code == 200
    released = client.post(
        "/api/adapter/recover", headers=enroll, json={"provider": "claude", "native_id": "r-2"}
    )
    assert released.json() == {
        "binding_id": binding,
        "state": "released",
        "notified": False,
        "owner_name": "Sam",
    }
