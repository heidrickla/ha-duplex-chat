"""The owner can find an old call without exposing a session-only conversation."""

from collections.abc import Iterator
from contextlib import closing
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker.api import Settings, create_app
from duplex_broker.ids import reply_id
from duplex_broker.store import Actor, Store

OWNER = Actor.user("owner")
SEARCH = "/api/messages/search"


@pytest.fixture(params=["memory", "wal"])
def history(request: pytest.FixtureRequest, tmp_path: Path) -> Iterator[tuple[Store, TestClient, str]]:
    path = ":memory:" if request.param == "memory" else str(tmp_path / "call history #1.sqlite")
    with closing(Store(path, now=lambda: 1000.0)) as store:
        binding, _ = store.register_binding(
            "claude",
            "session",
            "Ridge runner",
            "work",
            "local",
            {"receive_messages": "verified", "send_modes": ["auto", "queue"]},
        )
        with TestClient(create_app(store, Settings(pairing_code="test"))) as client:
            assert client.post(SEARCH, json={"q": "hello"}).status_code == 401
            token = client.post("/api/pair", json={"code": "test"}).json()["csrf"]
            assert client.post(SEARCH, json={"q": "hello"}).status_code == 403
            client.headers["x-csrf-token"] = token
            yield store, client, binding.id


def results(client: TestClient, **query: Any) -> dict[str, Any]:
    response = client.post(SEARCH, json=query)
    assert response.status_code == 200, response.text
    return dict(response.json())


def test_search_and_jump(history: tuple[Store, TestClient, str]) -> None:
    store, client, target = history
    conv = store.open_direct(store.owner, target)
    text = "Å" * 401 + "Straße 100%_real" + "ñ" * 401
    post = store.post_message(Actor.binding(target), conv.id, "msg", text)
    store.post_message(OWNER, conv.id, "decoy", "strasse 100XXreal")
    events = f"/api/conversations/{conv.id}"
    last = client.get(events + "/events").json()[-1]["seq"]
    store.retire_binding(OWNER, target)
    [hit] = results(client, q="STRASSE 100%_real")["results"]
    assert "Straße 100%_real" in hit["text"] and len(hit["text"]) <= 360
    assert (hit["message_id"], hit["sender"], hit["conversation_id"]) == (
        post.message.id,
        "Ridge runner",
        conv.id,
    )
    assert hit["created_at"] == 1000.0
    assert client.get(events).json()["last_event_seq"] >= last
    matched = client.get(events + "/events", params={"after": hit["seq"] - 1, "limit": 1}).json()
    assert matched[0]["message_id"] == post.message.id
    assert any(h["message_id"] == post.message.id for h in results(client, q="runner")["results"])
    assert [h["message_id"] for h in results(client, q=post.message.id)["results"]] == [post.message.id]
    assert results(client, q=reply_id(post.message.id))["results"][0]["seq"] == hit["seq"]


def test_search_service_request_does_not_read_it(history: tuple[Store, TestClient, str]) -> None:
    store, client, target = history
    store.post_request("worklog", target, "delivery1", "Need the bookend report")
    with store._read() as db:
        before = [tuple(row) for row in db.execute("SELECT * FROM deliveries")]
        old = [tuple(row) for row in db.execute("SELECT read_seq FROM conversations ORDER BY id")]
    [hit] = results(client, q="bookend")["results"]
    assert hit["text"] == "Need the bookend report"
    assert results(client, q="bookend", conversation_id=hit["conversation_id"])["results"] == [hit]
    with store._read() as db:
        assert before and before == [tuple(row) for row in db.execute("SELECT * FROM deliveries")]
        assert old == [tuple(row) for row in db.execute("SELECT read_seq FROM conversations ORDER BY id")]


def test_search_paging_and_visibility(history: tuple[Store, TestClient, str]) -> None:
    store, client, target = history
    group = store.create_group(store.owner, "Planning board")
    store.add_member(OWNER, group.id, target)
    for i in range(5):
        store.post_message(Actor.binding(target), group.id, str(i), f"needle-{i}")
    store.set_archived(OWNER, group.id, True)
    notices, _ = store.post_notice("worklog", target, "notice", "needle-private")
    dm = store.open_direct(store.owner, target)
    store.post_message(Actor.binding(target), dm.id, "dm", "needle-direct")
    page = results(client, q="needle", limit=2)
    assert [m["text"] for m in page["results"]] == ["needle-direct", "needle-4"]
    store.post_message(Actor.binding(target), dm.id, "new", "needle-latest")
    older = results(client, q="needle", limit=4, before=page["next_before"])
    assert [m["text"] for m in older["results"]] == [f"needle-{i}" for i in (3, 2, 1, 0)]
    assert older["next_before"] is None
    # Archiving adds an owner-visible broker message as well as the five original messages.
    by_title = results(client, q="planning board")["results"]
    assert sum(hit["sender"] == "Ridge runner" for hit in by_title) == 5
    assert any("reopens" in hit["text"] for hit in by_title)
    assert len(results(client, q="needle", conversation_id=dm.id)["results"]) == 2
    assert client.post(SEARCH, json={"q": "needle", "conversation_id": notices.id}).status_code == 403
    assert not results(client, q="needle-private")["results"]
    assert len(results(client, since=1000, until=1001)["results"]) == len(by_title) + 2
    assert not results(client, since=999, until=1000)["results"]


def test_bad_filters(history: tuple[Store, TestClient, str]) -> None:
    _, client, _ = history
    for query in [
        {},
        {"q": "  "},
        {"q": "x" * 201},
        {"q": "all", "limit": 101},
        {"q": "all", "limit": 0},
        {"q": "all", "before": "malformed"},
        {"since": 20, "until": 10},
    ]:
        assert client.post(SEARCH, json=query).status_code in (400, 422)
