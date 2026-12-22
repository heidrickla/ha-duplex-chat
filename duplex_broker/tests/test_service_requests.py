"""Service requests: a service asks one session to act, the session is woken once, and its reply to a request
handed to it is that request's answer, which only the broker records and the service reads by key."""

from __future__ import annotations

import uuid
from collections.abc import Iterator
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker.api import Settings, create_app
from duplex_broker.ids import reply_id
from duplex_broker.ladder import Policy, sweep
from duplex_broker.store import (
    ANSWERABLE,
    DEFAULT_DELIVERY_GONE_HOURS,
    DEFAULT_LADDER_WINDOW,
    REQUEST_ANSWER_WINDOW,
    REQUEST_EXPIRED,
    REQUEST_MAX_OPEN,
    REQUEST_STATE,
    REQUEST_WAKES,
    REQUEST_WINDOW,
    SESSION_EXPIRY_SECONDS,
    Actor,
    NoRecipient,
    Store,
    utc_iso,
)

ENROLL = "enroll-me"
CODE = "pair-me"
SERVICES = {"forge-queue": "fq-test", "forge-review": "fr-test"}
TOOL_PATH = {"tasks": True, "rewake": "verified"}  # what `duplex mcp` declares


class Clock:
    def __init__(self) -> None:
        self.now = 1_800_000_000.0

    def __call__(self) -> float:
        return self.now


@pytest.fixture
def clock() -> Clock:
    return Clock()


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    s = Store(":memory:", now=clock)
    yield s
    s.close()


def test_unrecognized_service_cannot_supply_a_sessions_path(store: Store) -> None:
    with pytest.raises(NoRecipient, match="invalid service name"):
        store.post_request("../other", "absent", "check-service", "check")


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    settings = Settings(
        pairing_code=CODE, enrollment_token=ENROLL, services=SERVICES, owner_name="Sam", stream_ping=0.2
    )
    with TestClient(create_app(store, settings)) as c:
        yield c


def register(
    client: TestClient,
    title: str = "claude session",
    provider: str = "claude",
    capabilities: dict[str, Any] | None = None,
) -> tuple[str, dict[str, str]]:
    answer = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json={
            "provider": provider,
            "native_id": uuid.uuid4().hex,
            "title": title,
            "workspace": "/work",
            "endpoint_ref": "local",
            "capabilities": TOOL_PATH if capabilities is None else capabilities,
            "current_token": "",
        },
    )
    assert answer.status_code == 201, answer.text
    body = answer.json()
    return body["binding"]["id"], {"authorization": f"Bearer {body['token']}"}


def request(
    client: TestClient,
    to: str,
    text: str,
    cid: str | None = None,
    service: str = "forge-queue",
    token: str | None = None,
    *,
    exact: bool = False,
) -> Any:
    address_field = "binding_id" if exact else "to"
    return client.post(
        f"/api/service/{service}/requests",
        json={address_field: to, "client_message_id": cid or uuid.uuid4().hex, "text": text},
        headers={"authorization": f"Bearer {token or SERVICES[service]}"},
    )


def read_request(client: TestClient, cid: str, service: str = "forge-queue") -> dict[str, Any]:
    answer = client.get(
        f"/api/service/{service}/requests/{cid}",
        headers={"authorization": f"Bearer {SERVICES[service]}"},
    )
    assert answer.status_code == 200, answer.text
    body: dict[str, Any] = answer.json()
    return body


def notice(client: TestClient, binding: str, text: str, cid: str) -> Any:
    return client.post(
        "/api/service/forge-queue/notices",
        json={"binding_id": binding, "client_message_id": cid, "text": text},
        headers={"authorization": f"Bearer {SERVICES['forge-queue']}"},
    )


def reply(
    client: TestClient, session: dict[str, str], conversation: str, text: str, parent: str | None = None
) -> Any:
    body: dict[str, Any] = {
        "conversation_id": conversation,
        "client_message_id": uuid.uuid4().hex,
        "text": text,
    }
    if parent is not None:
        body["parent_id"] = parent
    return client.post("/api/adapter/messages", json=body, headers=session)


def state(client: TestClient, session: dict[str, str], delivery: str, to: str, **extra: Any) -> Any:
    return client.post(
        f"/api/adapter/deliveries/{delivery}/state", json={"state": to, **extra}, headers=session
    )


def take(client: TestClient, session: dict[str, str]) -> dict[str, Any]:
    """Claim the next delivery and accept it, as an adapter that handed it to its session."""
    claimed = client.post("/api/adapter/claim", headers=session)
    assert claimed.status_code == 200, claimed.text
    body: dict[str, Any] = claimed.json()
    accepted = state(client, session, body["delivery"]["id"], "accepted")
    assert accepted.status_code == 200, accepted.text
    return body


def paired(client: TestClient) -> dict[str, str]:
    answer = client.post("/api/pair", json={"code": CODE})
    assert answer.status_code == 200, answer.text
    return {"x-csrf-token": answer.json()["csrf"]}


def test_proxy_endpoints_refuse_owner_direct_conversations(client: TestClient, store: Store) -> None:
    binding, _ = register(client, "Proxy", "opencode", {"proxy_only": True, "send_modes": ["auto", "queue"]})
    owner = paired(client)
    direct = client.post("/api/direct-conversations", headers=owner, json={"binding_id": binding})
    assert direct.status_code == 403, direct.text
    queued = request(client, binding, "one service request")
    assert queued.status_code == 201, queued.text
    assert deliveries_to(store, binding) == [("[forge-queue request] one service request", "queued")]


def test_cutover_keeps_the_binding_and_refuses_old_owner_direct_deliveries(
    client: TestClient, store: Store
) -> None:
    binding, old = register(client, "OpenCode", "opencode", {"send_modes": ["auto", "queue"]})
    owner = paired(client)
    direct = client.post("/api/direct-conversations", headers=owner, json={"binding_id": binding})
    assert direct.status_code == 200
    path = f"/api/conversations/{direct.json()['id']}/messages"
    queued = client.post(path, headers=owner, json={"client_message_id": "old", "text": "old direct post"})
    assert queued.status_code == 201, queued.text

    adapted = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json={
            "provider": "opencode",
            "native_id": store.get_binding(binding).native_id,
            "title": "OpenCode",
            "workspace": "/work",
            "endpoint_ref": "opencode-proxy",
            "capabilities": {"proxy_only": True, "send_modes": ["auto", "queue"]},
            "current_token": old["authorization"].removeprefix("Bearer "),
        },
    )
    assert adapted.status_code == 201, adapted.text
    assert adapted.json()["binding"]["id"] == binding
    refused = client.post(path, headers=owner, json={"client_message_id": "new", "text": "new direct post"})
    assert refused.status_code == 403, refused.text
    assert deliveries_to(store, binding) == [("old direct post", "failed")]


def test_proxy_group_answer_and_delivery_commit_once(client: TestClient, store: Store) -> None:
    binding, proxy = register(client, "Proxy", "opencode", {"proxy_only": True})
    owner = paired(client)
    group = client.post("/api/conversations", headers=owner, json={"title": "Group"}).json()["id"]
    member = client.post(f"/api/conversations/{group}/members", headers=owner, json={"binding_id": binding})
    assert member.status_code == 204, member.text
    posted = client.post(
        f"/api/conversations/{group}/messages",
        headers=owner,
        json={"client_message_id": "one", "text": "group question", "recipients": [binding]},
    )
    assert posted.status_code == 201, posted.text
    claimed = take(client, proxy)
    delivery = claimed["delivery"]["id"]
    assert state(client, proxy, delivery, "responded").status_code == 422

    answer = {
        "conversation_id": group,
        "client_message_id": f"reply-{delivery}",
        "text": "group answer",
        "parent_id": claimed["message"]["id"],
    }
    first = client.post("/api/adapter/messages", headers=proxy, json=answer)
    repeated = client.post("/api/adapter/messages", headers=proxy, json=answer)
    another = client.post(
        "/api/adapter/messages", headers=proxy, json={**answer, "client_message_id": "another"}
    )
    assert first.status_code == 201, first.text
    assert repeated.status_code == 200, repeated.text
    assert repeated.json()["message"]["id"] == first.json()["message"]["id"]
    assert another.status_code == 422, another.text
    assert deliveries_to(store, binding) == [("group question", "responded")]
    assert client.post("/api/adapter/claim", headers=proxy).status_code == 204


def deliveries_to(store: Store, binding: str) -> list[tuple[str, str]]:
    with store._read() as db:
        rows = db.execute(
            "SELECT m.text, d.state FROM deliveries d JOIN messages m ON m.id = d.message_id"
            " WHERE d.binding_id = ? ORDER BY d.seq",
            (binding,),
        ).fetchall()
    return [(row["text"], row["state"]) for row in rows]


def all_deliveries(store: Store) -> int:
    with store._read() as db:
        return int(db.execute("SELECT COUNT(*) FROM deliveries").fetchone()[0])


# Delivery, wake and the sender's kind


@pytest.mark.parametrize("exact", [False, True], ids=["legacy", "exact"])
def test_a_request_is_delivered_once_from_a_service_and_wakes_its_session(
    client: TestClient, store: Store, exact: bool
) -> None:
    binding, session = register(client)
    other, _ = register(client, "another session")
    with client.websocket_connect("/api/adapter/stream", headers=session) as ws:
        assert ws.receive_json()["type"] == "ready"
        assert ws.receive_json() == {"type": "nudge"}  # on connect, for anything already waiting
        assert client.post("/api/adapter/claim", headers=session).status_code == 204
        posted = request(client, binding, "subagent 7 requested: review the brief, then spawn", exact=exact)
        assert posted.status_code == 201, posted.text
        assert ws.receive_json() == {"type": "nudge"}
        claimed = client.post("/api/adapter/claim", headers=session)
    assert claimed.status_code == 200, claimed.text
    message = claimed.json()["message"]
    assert message["text"] == "[forge-queue request] subagent 7 requested: review the brief, then spawn"
    # A service is its own kind of sender, never the owner's `user`, on every surface.
    service = {"kind": "service", "id": "forge-queue", "title": "forge-queue"}
    assert message["from"] == service and message["actor"] == {"kind": "service", "id": "forge-queue"}
    # A request is known by its sender's kind alone: it carries no second marker that an older one lacks.
    assert message.get("notice") is None
    assert claimed.json()["conversation"]["service"] == "forge-queue"
    body = posted.json()
    assert (body["kind"], body["binding_id"], body["state"], body["answer"]) == (
        "direct",
        binding,
        "queued",
        None,
    )
    assert deliveries_to(store, binding) == [(message["text"], "dispatching")]
    assert deliveries_to(store, other) == []


def test_registration_names_the_owner_by_id(client: TestClient) -> None:
    answer = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json={
            "provider": "claude",
            "native_id": uuid.uuid4().hex,
            "title": "s",
            "workspace": "/w",
            "endpoint_ref": "local",
            "capabilities": TOOL_PATH,
            "current_token": "",
        },
    )
    assert answer.json()["owner_id"] == "owner"


def test_a_session_whose_adapter_puts_text_into_turns_is_sent_requests(
    client: TestClient, store: Store
) -> None:
    # The Codex app-server adapter and `duplex opencode` declare no task tools: they put text into turns, and
    # name the service as not the owner on the turn's first line (2026-11-28).
    for title, provider in (("App server", "codex"), ("OpenCode", "opencode")):
        binding, _ = register(client, title, provider=provider, capabilities={"turn_state": True})
        assert request(client, title, "review 4 ready").status_code == 201
        assert deliveries_to(store, binding) == [("[forge-queue request] review 4 ready", "queued")]


def test_the_text_is_labelled_and_its_whitespace_collapsed(client: TestClient, store: Store) -> None:
    binding, _ = register(client)
    assert request(client, binding, "  land\trefused:\n\n main   moved  ").status_code == 201
    assert deliveries_to(store, binding) == [("[forge-queue request] land refused: main moved", "queued")]


# Identity: (service, key)


def test_the_same_key_twice_delivers_once(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    first = request(client, binding, "submission 3 asks to submit", "submission:3:review")
    again = request(client, binding, "submission 3 asks to submit", "submission:3:review")
    assert (first.status_code, again.status_code) == (201, 200)
    assert again.json() == first.json()
    take(client, session)
    late = request(client, binding, "submission 3 asks to submit", "submission:3:review")
    assert late.status_code == 200 and late.json()["state"] == "delivered"
    assert len(deliveries_to(store, binding)) == 1
    assert request(client, binding, "different text", "submission:3:review").status_code == 409


def test_a_key_names_one_post_across_notices_and_requests(client: TestClient, store: Store) -> None:
    binding, _ = register(client)
    assert notice(client, binding, "job 1 queued", "shared-1").status_code == 201
    refused = request(client, binding, "job 1 queued", "shared-1")
    assert refused.status_code == 409 and "notice" in refused.json()["detail"]
    assert request(client, binding, "review the fixes", "shared-2").status_code == 201
    assert notice(client, binding, "review the fixes", "shared-2").status_code == 409
    assert deliveries_to(store, binding) == [("[forge-queue request] review the fixes", "queued")]


def test_a_retry_after_a_rename_or_retire_answers_with_the_original(client: TestClient, store: Store) -> None:
    binding, session = register(client, "Builder")
    first = request(client, "Builder", "handoff 4 queued", "handoff:4:queued")
    assert (
        client.post("/api/adapter/title", json={"title": "Builder two"}, headers=session).status_code == 200
    )
    after_rename = request(client, "Builder", "handoff 4 queued", "handoff:4:queued")
    assert after_rename.status_code == 200 and after_rename.json() == first.json()
    csrf = paired(client)
    assert client.post(f"/api/sessions/{binding}/retire", headers=csrf).status_code == 200
    after_retire = request(client, "Builder two", "handoff 4 queued", "handoff:4:queued")
    assert after_retire.status_code == 200
    assert after_retire.json()["message_id"] == first.json()["message_id"]
    assert len(deliveries_to(store, binding)) == 1
    assert request(client, "Builder two", "handoff 5 queued").status_code == 422


# Addressing and auth


def test_a_request_addresses_a_session_by_title_or_either_id_form(client: TestClient, store: Store) -> None:
    binding, _ = register(client, "Builder")
    for to in ("Builder", binding, reply_id(binding)):
        assert request(client, to, f"for {to}").json()["binding_id"] == binding
    assert len(deliveries_to(store, binding)) == 3


def test_a_binding_id_uses_only_the_id_even_when_a_title_matches(client: TestClient, store: Store) -> None:
    original, _ = register(client, "Original")
    collision, _ = register(client, "Collision")
    id_shaped_title = "0123456789abcdef0123456789abcdef"
    title_only, _ = register(client, reply_id(id_shaped_title))
    # A title left by a broker before it checked for matches against active IDs.
    with store._write() as db:
        db.execute("UPDATE session_bindings SET title = ? WHERE id = ?", (reply_id(original), collision))

    legacy = request(client, reply_id(original), "ambiguous")
    assert legacy.status_code == 422 and "names 2 active sessions" in legacy.json()["detail"]
    for address in (original, reply_id(original)):
        posted = request(client, address, "for the original", exact=True)
        assert posted.status_code == 201 and posted.json()["binding_id"] == original
    for address in ("Original", id_shaped_title, reply_id(id_shaped_title)):
        missing = request(client, address, "no title lookup", exact=True)
        assert missing.status_code == 422 and missing.json()["error"] == "no_recipient"
    assert len(deliveries_to(store, original)) == 2
    assert deliveries_to(store, collision) == deliveries_to(store, title_only) == []


@pytest.mark.parametrize("session_end", ["expiry", "retirement"])
def test_binding_retry_uses_the_original_id_after_a_session_leaves(
    client: TestClient, store: Store, clock: Clock, session_end: str
) -> None:
    original, _ = register(client, "Original")
    key = "retained"
    first = request(client, reply_id(original), "recorded text", key, exact=True)
    assert first.status_code == 201
    if session_end == "expiry":
        clock.now += SESSION_EXPIRY_SECONDS + 1
    else:
        assert client.post(f"/api/sessions/{original}/retire", headers=paired(client)).status_code == 200
    replacement, _ = register(client, "Replacement")
    with store._write() as db:
        db.execute("UPDATE session_bindings SET title = ? WHERE id = ?", (reply_id(original), replacement))

    repeat = request(client, original, "recorded   text", key, exact=True)
    assert repeat.status_code == 200
    assert (
        repeat.json()["message_id"] == first.json()["message_id"] and repeat.json()["binding_id"] == original
    )
    assert request(client, original, "changed text", key, exact=True).status_code == 409
    changed_target = request(client, replacement, "recorded text", key, exact=True)
    assert changed_target.status_code == 409 and "different binding" in changed_target.json()["detail"]
    assert request(client, reply_id(original), "new key", exact=True).status_code == 422
    assert all_deliveries(store) == 1
    legacy = request(client, reply_id(original), "legacy title lookup")
    assert legacy.status_code == 201 and legacy.json()["binding_id"] == replacement


def test_an_exact_retry_checks_the_binding_of_a_legacy_request(client: TestClient, store: Store) -> None:
    original, _ = register(client, "Original")
    other, _ = register(client, "Other")
    sent = request(client, "Original", "one request", "shared").json()
    repeat = request(client, reply_id(original), "one request", "shared", exact=True)
    assert repeat.status_code == 200 and repeat.json() == sent
    assert request(client, other, "one request", "shared", exact=True).status_code == 409
    assert all_deliveries(store) == 1


def test_a_service_request_requires_exactly_one_non_null_address(client: TestClient, store: Store) -> None:
    binding, _ = register(client)
    path = "/api/service/forge-queue/requests"
    headers = {"authorization": f"Bearer {SERVICES['forge-queue']}"}
    common = {"client_message_id": "key", "text": "work"}
    for address in (
        {},
        {"to": None},
        {"binding_id": None},
        {"binding_id": ""},
        {"to": binding, "binding_id": binding},
        {"to": None, "binding_id": binding},
        {"to": binding, "binding_id": None},
    ):
        assert client.post(path, json={**common, **address}, headers=headers).status_code == 422
    assert request(client, binding, "work", token=SERVICES["forge-review"], exact=True).status_code == 401
    mock, _ = register(client, "Mock", provider="mock")
    assert request(client, mock, "work", exact=True).status_code == 422
    assert all_deliveries(store) == 0


def test_a_wrong_token_is_refused(client: TestClient, store: Store) -> None:
    binding, _ = register(client)
    assert request(client, binding, "hello", token="nope").status_code == 401
    assert request(client, binding, "hello", token=SERVICES["forge-review"]).status_code == 401
    unknown = client.post(
        "/api/service/nobody/requests",
        json={"to": binding, "client_message_id": "x", "text": "hello"},
        headers={"authorization": f"Bearer {SERVICES['forge-queue']}"},
    )
    assert unknown.status_code == 401
    request(client, binding, "hello", "k")
    wrong_read = client.get("/api/service/forge-queue/requests/k", headers={"authorization": "Bearer nope"})
    assert wrong_read.status_code == 401
    other = client.get(
        "/api/service/forge-review/requests/k",
        headers={"authorization": f"Bearer {SERVICES['forge-review']}"},
    )
    assert other.status_code == 404  # another service's key space is its own
    assert len(deliveries_to(store, binding)) == 1


def test_an_unknown_or_ambiguous_recipient_is_refused_with_a_reason(client: TestClient, store: Store) -> None:
    register(client, "Twin")
    register(client, "Twin")
    register(client, "Mocked", provider="mock")
    missing = request(client, "Nobody", "hello")
    assert missing.status_code == 422 and missing.json()["error"] == "no_recipient"
    assert "no active session is named 'Nobody'" in missing.json()["detail"]
    assert "/api/service/forge-queue/sessions" in missing.json()["detail"]
    twins = request(client, "Twin", "hello")
    assert twins.status_code == 422 and "names 2 active sessions" in twins.json()["detail"]
    assert request(client, "Mocked", "hello").status_code == 422
    with store._read() as db:
        assert db.execute("SELECT COUNT(*) FROM messages WHERE actor_id = 'forge-queue'").fetchone()[0] == 0
    assert all_deliveries(store) == 0


# One request, one wake


def test_a_service_wakes_one_session_a_bounded_number_of_times_an_hour(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    other, _ = register(client, "another session")
    for n in range(REQUEST_WAKES):
        assert request(client, binding, f"request {n}", f"r-{n}").status_code == 201
        clock.now += 1
    for _ in range(3):  # reading and answering frees nothing: each was a wake
        claimed = take(client, session)
        answered = reply(client, session, claimed["conversation"]["id"], "done", claimed["message"]["id"])
        assert answered.status_code == 201, answered.text
    over = request(client, binding, "one more")
    assert over.status_code == 429 and over.json()["error"] == "too_many_requests"
    assert int(over.headers["retry-after"]) == REQUEST_WINDOW - REQUEST_WAKES
    assert request(client, binding, "request 0", "r-0").status_code == 200  # a repeat is no new wake
    assert request(client, other, "for the other session").status_code == 201
    assert request(client, binding, "from the reviewer", service="forge-review").status_code == 201
    clock.now += REQUEST_WINDOW - REQUEST_WAKES
    assert request(client, binding, "one more").status_code == 201
    assert request(client, binding, "and another").status_code == 429


def test_the_ladder_asks_no_rewake_for_a_request(client: TestClient, store: Store, clock: Clock) -> None:
    """The verifier's probe: an unread request was woken three more times, so 20 requests made 80 wakes.
    A request is one wake: no re-wake is asked, and unread at its close time it ends uncertain."""
    binding, session = register(client)
    request(client, binding, "review 1 ready", "review:1")
    assert client.post("/api/adapter/claim", headers=session).status_code == 200
    policy = Policy(wake_timeout=10, rewake_interval=10, rewake_limit=3)
    sweep(store, policy, "owner")
    for _ in range(3):
        clock.now += 10
        sweep(store, policy, "owner")
        assert client.post("/api/adapter/claim", headers=session).status_code == 204  # no re-wake line
    with store._read() as db:
        asked = db.execute("SELECT COUNT(*) FROM events WHERE type = 'delivery.wake_requested'").fetchone()[0]
    assert asked == 0
    clock.now += 10
    sweep(store, policy, "owner")
    assert read_request(client, "review:1")["state"] == "failed"
    assert read_request(client, "review:1")["delivery"]["state"] == "uncertain"


# The answer: only to a request handed over and open, once


def test_an_unparented_reply_answers_the_one_request_handed_over(client: TestClient) -> None:
    """The verifier's probe: A and B queued; the oldest, A, is handed over first, so an unparented reply
    answers A, never B."""
    binding, session = register(client)
    request(client, binding, "A", "a")
    request(client, binding, "B", "b")
    first = take(client, session)
    assert first["message"]["text"] == "[forge-queue request] A"
    conversation = first["conversation"]["id"]
    assert reply(client, session, conversation, "answer to A").status_code == 201
    assert read_request(client, "a")["answer"]["text"] == "answer to A"
    assert read_request(client, "b")["answer"] is None and read_request(client, "b")["state"] == "queued"
    take(client, session)
    assert reply(client, session, conversation, "answer to B").status_code == 201
    assert read_request(client, "b")["answer"]["text"] == "answer to B"
    nobody = reply(client, session, conversation, "anyone?")
    assert nobody.status_code == 422 and nobody.json()["error"] == "no_recipient"


def test_two_open_requests_need_a_reply_to_each(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    request(client, binding, "A", "a")
    request(client, binding, "B", "b")
    a = take(client, session)
    # The adapter hands a second request into the same turn, as a grouping adapter would.
    state(client, session, a["delivery"]["id"], "consumed")
    b = take(client, session)
    conversation = a["conversation"]["id"]
    both = reply(client, session, conversation, "one reply for both")
    assert both.status_code == 422, both.text
    for message in (a["message"], b["message"]):
        assert message["id"] in both.json()["detail"]
    assert reply(client, session, conversation, "B done", b["message"]["id"]).status_code == 201
    assert reply(client, session, conversation, "A done").status_code == 201  # the one left
    assert (read_request(client, "a")["answer"]["text"], read_request(client, "b")["answer"]["text"]) == (
        "A done",
        "B done",
    )


def test_a_reply_to_a_request_not_open_is_refused_and_the_first_answer_stands(
    client: TestClient, store: Store
) -> None:
    binding, session = register(client)
    request(client, binding, "A", "a")
    request(client, binding, "B", "b")
    a = take(client, session)
    conversation = a["conversation"]["id"]
    queued_b = read_request(client, "b")["message_id"]
    not_handed = reply(client, session, conversation, "early", reply_id(queued_b))
    assert not_handed.status_code == 422 and "is queued" in not_handed.json()["detail"]
    assert reply(client, session, conversation, "first", a["message"]["id"]).status_code == 201
    second = reply(client, session, conversation, "second", a["message"]["id"])
    assert second.status_code == 422 and "the first answer stands" in second.json()["detail"]
    assert read_request(client, "a")["answer"]["text"] == "first"
    answer_id = read_request(client, "a")["answer"]["message_id"]
    not_request = reply(client, session, conversation, "x", reply_id(answer_id))
    assert not_request.status_code == 422 and "is not a request" in not_request.json()["detail"]


def test_a_reply_to_a_cancelled_or_failed_request_is_refused(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    request(client, binding, "A", "a")
    a = take(client, session)
    assert (
        state(client, session, a["delivery"]["id"], "failed", reason="the turn ended failed").status_code
        == 200
    )
    refused = reply(client, session, a["conversation"]["id"], "late", a["message"]["id"])
    assert refused.status_code == 422 and "is failed" in refused.json()["detail"]
    assert read_request(client, "a")["answer"] is None


def test_only_the_broker_answers_a_request(client: TestClient, store: Store) -> None:
    """The verifier's probe: a grouping adapter posts one reply under the first request and reports
    responded for all. The second stays delivered and unanswered."""
    binding, session = register(client)
    request(client, binding, "A", "a")
    request(client, binding, "B", "b")
    a = take(client, session)
    state(client, session, a["delivery"]["id"], "consumed")
    b = take(client, session)
    assert reply(client, session, a["conversation"]["id"], "did A", a["message"]["id"]).status_code == 201
    for claimed in (a, b):
        reported = state(client, session, claimed["delivery"]["id"], "responded")
        assert reported.status_code == 200, reported.text
    assert (read_request(client, "a")["state"], read_request(client, "a")["delivery"]["state"]) == (
        "answered",
        "responded",
    )
    assert (read_request(client, "b")["state"], read_request(client, "b")["delivery"]["state"]) == (
        "delivered",
        "consumed",
    )
    assert read_request(client, "b")["answer"] is None
    assert reply(client, session, a["conversation"]["id"], "did B").status_code == 201
    assert read_request(client, "b")["state"] == "answered"
    assert all_deliveries(store) == 2


def test_an_answer_wakes_nobody_and_is_addressed_to_the_service(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    request(client, binding, "subagent 9 requested", "subagent:9:requested")
    claimed = take(client, session)
    answered = reply(client, session, claimed["conversation"]["id"], "spawned it", claimed["message"]["id"])
    assert answered.status_code == 201, answered.text
    assert answered.json()["deliveries"] == []
    assert answered.json()["message"]["to"] == [
        {"kind": "service", "id": "forge-queue", "title": "forge-queue"}
    ]
    repeat = request(client, binding, "subagent 9 requested", "subagent:9:requested").json()
    assert repeat["state"] == "answered" and repeat["answer"]["text"] == "spawned it"
    assert all_deliveries(store) == 1


# The owner stops a service's requests


@pytest.mark.parametrize("exact", [False, True], ids=["legacy", "exact"])
def test_the_owner_stops_and_resumes_a_services_requests(
    client: TestClient, store: Store, exact: bool
) -> None:
    binding, session = register(client)
    sent = request(client, binding, "review 2 ready", "review:2", exact=exact).json()
    request(client, binding, "review 3 ready", "review:3", exact=exact)
    take(client, session)
    csrf = paired(client)
    conversation = sent["conversation_id"]
    listed = [c for c in client.get("/api/conversations").json() if c["id"] == conversation]
    assert len(listed) == 1 and listed[0]["owner"] == "forge-queue"
    assert client.get(f"/api/conversations/{conversation}").json()["service"] == "forge-queue"
    stopped = client.post(f"/api/conversations/{conversation}/control", json={"action": "stop"}, headers=csrf)
    assert stopped.status_code == 200 and stopped.json()["paused"] is True
    # What was in flight fails with the reason, what was queued is cancelled.
    assert read_request(client, "review:2")["delivery"] == {
        **read_request(client, "review:2")["delivery"],
        "state": "failed",
        "reason": "Sam stopped forge-queue's requests",
    }
    assert read_request(client, "review:3")["state"] == "cancelled"
    refused = request(client, binding, "review 4 ready", "review:4", exact=exact)
    assert refused.status_code == 409 and refused.json()["error"] == "stopped"
    answer = reply(client, session, reply_id(conversation), "done", sent["message_id"])
    assert answer.status_code == 409
    owner_post = client.post(
        f"/api/conversations/{conversation}/messages",
        json={"client_message_id": "owner-1", "text": "from Sam"},
        headers=csrf,
    )
    assert owner_post.status_code == 403
    resumed = client.post(
        f"/api/conversations/{conversation}/control", json={"action": "resume"}, headers=csrf
    )
    assert resumed.status_code == 200 and resumed.json()["paused"] is False
    assert request(client, binding, "review 4 ready", "review:4", exact=exact).status_code == 201
    assert read_request(client, "review:4")["state"] == "queued"


# Notices are unchanged


def test_a_notice_still_creates_no_delivery_and_no_nudge(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    with client.websocket_connect("/api/adapter/stream", headers=session) as ws:
        assert ws.receive_json()["type"] == "ready"
        assert ws.receive_json() == {"type": "nudge"}
        for route in ("notices", "notify"):
            posted = client.post(
                f"/api/service/forge-queue/{route}",
                json={"binding_id": binding, "client_message_id": uuid.uuid4().hex, "text": "job queued"},
                headers={"authorization": f"Bearer {SERVICES['forge-queue']}"},
            )
            assert posted.status_code == 201 and posted.json()["kind"] == "notices"
        assert ws.receive_json() == {"type": "ping"}
    assert deliveries_to(store, binding) == []
    assert client.post("/api/adapter/claim", headers=session).status_code == 204
    refused = reply(client, session, reply_id(posted.json()["conversation_id"]), "thanks")
    assert refused.status_code == 422 and refused.json()["error"] == "no_recipient"


def test_a_request_reads_delivered_exactly_while_it_takes_an_answer() -> None:
    """The record's state and the answer rule are one fact: delivered is the answerable set."""
    assert {state for state, shown in REQUEST_STATE.items() if shown == "delivered"} == set(ANSWERABLE)


def test_a_request_being_handed_over_reads_queued_and_its_refusal_says_so(client: TestClient) -> None:
    binding, session = register(client)
    posted = request(client, binding, "review 4", cid="r-1")
    claimed = client.post("/api/adapter/claim", headers=session)
    assert claimed.status_code == 200, claimed.text
    assert claimed.json()["delivery"]["state"] == "dispatching"
    assert read_request(client, "r-1")["state"] == "queued"
    refused = reply(
        client, session, posted.json()["conversation_id"], "done", parent=posted.json()["message_id"]
    )
    assert refused.status_code == 422
    assert "is queued" in refused.json()["detail"]


# Every request ends: a read request that is never answered settles with a reason


def read_unanswered(client: TestClient, session: dict[str, str], cid: str) -> dict[str, Any]:
    """Hand a request to the session and report it read, as Claude Code's adapter does."""
    claimed = take(client, session)
    assert state(client, session, claimed["delivery"]["id"], "consumed").status_code == 200
    assert read_request(client, cid)["delivery"]["state"] == "consumed"
    return claimed


def test_a_read_request_ends_at_its_deadline_not_by_when_it_was_read(clock: Clock) -> None:
    """The deadline is the one clock on a read, unanswered request: a short delivery window ends nothing,
    and an extension holds, so the deadline extend answers is the one that ends it."""
    store = Store(":memory:", now=clock, delivery_gone_hours=3)
    settings = Settings(enrollment_token=ENROLL, services=SERVICES, owner_name="Sam")
    with TestClient(create_app(store, settings)) as client:
        binding, session = register(client)
        request(client, binding, "review 6 ready", "review:6")
        claimed = read_unanswered(client, session, "review:6")
        clock.now += 20 * 3600
        store.heartbeat(binding)
        extended = client.post(f"/api/adapter/deliveries/{claimed['delivery']['id']}/extend", headers=session)
        assert extended.status_code == 200, extended.text
        assert extended.json()["answer_by"] == read_request(client, "review:6")["answer_by"]
        held = answer_by(store, "review:6")
        assert held == clock.now + REQUEST_ANSWER_WINDOW
        clock.now = held - 1
        store.heartbeat(binding)
        assert store.close_gone_deliveries() == 0 and store.expire_requests() == 0
        assert read_request(client, "review:6")["state"] == "delivered"
        clock.now = held
        store.heartbeat(binding)
        assert store.close_gone_deliveries() == 0 and store.expire_requests() == 1
        record = read_request(client, "review:6")
        assert (record["state"], record["delivery"]["state"]) == ("expired", "failed")
        assert record["delivery"]["reason"].endswith("it was read by the session and not answered")
        late = reply(client, session, claimed["conversation"]["id"], "late", claimed["message"]["id"])
        assert late.status_code == 422 and "is expired" in late.json()["detail"]
        store.close()


def test_a_read_message_that_is_not_a_request_is_left_read(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """A read message that takes no answer is finished, so the sweep leaves it read."""
    binding, session = register(client)
    direct = store.open_direct(store.owner, binding)
    store.post_message(Actor.user(store.owner), direct.id, "owner-read", "fyi", None)
    claimed = take(client, session)
    assert state(client, session, claimed["delivery"]["id"], "consumed").status_code == 200
    clock.now += DEFAULT_DELIVERY_GONE_HOURS * 3600 * 2
    assert store.close_gone_deliveries() == 0
    assert deliveries_to(store, binding) == [("fyi", "consumed")]


def test_a_read_request_fails_when_the_owner_retires_its_session(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    request(client, binding, "review 7 ready", "review:7")
    read_unanswered(client, session, "review:7")
    assert client.post(f"/api/sessions/{binding}/retire", headers=paired(client)).status_code == 200
    record = read_request(client, "review:7")
    assert (record["state"], record["delivery"]["state"]) == ("failed", "failed")
    assert record["delivery"]["reason"] == "the owner retired the session"


def test_a_read_request_fails_when_its_idle_session_is_retired(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    request(client, binding, "review 8 ready", "review:8")
    read_unanswered(client, session, "review:8")
    clock.now += 2 * 24 * 3600
    assert store.list_bindings(state="idle") == [store.get_binding(binding)]
    owner = Actor.user(store.owner)
    assert store.retire_idle_bindings(owner, [binding], 1) == [binding]
    record = read_request(client, "review:8")
    assert (record["state"], record["delivery"]["reason"]) == ("failed", "the owner retired the session")


def test_stopping_a_services_requests_fails_one_already_read(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    sent = request(client, binding, "review 9 ready", "review:9").json()
    read_unanswered(client, session, "review:9")
    stopped = client.post(
        f"/api/conversations/{sent['conversation_id']}/control",
        json={"action": "stop"},
        headers=paired(client),
    )
    assert stopped.status_code == 200
    record = read_request(client, "review:9")
    assert (record["state"], record["delivery"]["reason"]) == ("failed", "Sam stopped forge-queue's requests")


# A request's answer deadline: set once at admission, ended by the sweep whatever its state or its session's

APP_SERVER = {"turn_state": True, "send_modes": ["auto", "queue", "steer", "restart"]}  # no rewake


def answer_by(store: Store, cid: str) -> float:
    with store._read() as db:
        row = db.execute(
            "SELECT d.answer_by FROM deliveries d JOIN messages m ON m.id = d.message_id"
            " WHERE m.client_message_id = ?",
            (cid,),
        ).fetchone()
    return float(row["answer_by"])


def test_a_hung_request_to_a_live_session_without_rewake_ends_at_its_deadline_and_the_queue_moves(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 10 ready", "review:10")
    hung = take(client, session)
    clock.now += 3600
    request(client, binding, "review 11 ready", "review:11")
    assert answer_by(store, "review:10") == start + REQUEST_ANSWER_WINDOW
    clock.now = start + REQUEST_ANSWER_WINDOW - 1
    store.heartbeat(binding)
    # Nothing else ends it: the ladder skips a session without rewake, the gone sweep a live one.
    assert sweep(store, Policy(), store.owner) == 0
    assert store.close_gone_deliveries() == 0 and store.expire_requests() == 0
    assert client.post("/api/adapter/claim", headers=session).status_code == 204
    clock.now += 1
    store.heartbeat(binding)
    assert store.expire_requests() == 1
    record = read_request(client, "review:10")
    assert (record["state"], record["delivery"]["state"]) == ("expired", "uncertain")
    assert record["delivery"]["reason"] == (
        f"{REQUEST_EXPIRED} ({record['answer_by']}): it was with the session,"
        " unread or in a turn that did not end"
    )
    late = reply(client, session, hung["conversation"]["id"], "late", hung["message"]["id"])
    assert late.status_code == 422 and "is expired" in late.json()["detail"]
    nxt = client.post("/api/adapter/claim", headers=session)
    assert nxt.status_code == 200 and nxt.json()["message"]["text"] == "[forge-queue request] review 11 ready"


def test_a_queued_request_to_a_held_live_session_ends_at_its_deadline(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, _ = register(client)
    with store._write() as db:
        db.execute("UPDATE session_bindings SET held_at = ? WHERE id = ?", (clock.now, binding))
    request(client, binding, "review 12 ready", "review:12")
    clock.now += REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    assert store.close_gone_deliveries() == 0
    assert store.expire_requests() == 1
    record = read_request(client, "review:12")
    assert (record["state"], record["delivery"]["state"]) == ("expired", "failed")
    assert record["delivery"]["reason"].endswith("it was still queued, never handed to the session")


def test_a_claim_ends_an_overdue_request_before_handing_anything_out(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    request(client, binding, "review 13 ready", "review:13")
    clock.now += REQUEST_ANSWER_WINDOW
    assert client.post("/api/adapter/claim", headers=session).status_code == 204
    assert read_request(client, "review:13")["delivery"]["state"] == "failed"


def test_requeue_cycles_do_not_move_a_requests_deadline(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    start = clock.now
    request(client, binding, "review 14 ready", "review:14")
    for _ in range(3):
        claimed = take(client, session)
        assert state(client, session, claimed["delivery"]["id"], "consumed").status_code == 200
        clock.now += 4 * 3600
        with store._write() as db:
            assert store.requeue_unanswered(db, claimed["delivery"]["id"], "the run ended unanswered")
        assert answer_by(store, "review:14") == start + REQUEST_ANSWER_WINDOW
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    assert store.expire_requests() == 1
    assert read_request(client, "review:14")["state"] == "expired"


def test_a_request_its_service_reads_as_failed_is_never_queued_again(
    client: TestClient, store: Store
) -> None:
    """A re-registration ends a request in flight `uncertain`, which its service reads as failed and may
    send again under a new key; no later return to the queue (a waker's run, a runtime breach) reopens it."""
    native = uuid.uuid4().hex
    body = {
        "provider": "claude",
        "native_id": native,
        "title": "claude session",
        "workspace": "/work",
        "endpoint_ref": "local",
        "capabilities": TOOL_PATH,
        "current_token": "",
    }
    enroll = {"authorization": f"Bearer {ENROLL}"}
    first = client.post("/api/adapter/register", headers=enroll, json=body).json()
    binding, session = first["binding"]["id"], {"authorization": f"Bearer {first['token']}"}
    request(client, binding, "review 30 ready", "review:30")
    claimed = take(client, session)
    again = client.post(
        "/api/adapter/register", headers=enroll, json={**body, "current_token": first["token"]}
    )
    assert again.status_code == 201, again.text
    assert read_request(client, "review:30")["state"] == "failed"
    with store._write() as db:
        assert not store.requeue_unanswered(db, claimed["delivery"]["id"], "the waker's run ended")
    assert read_request(client, "review:30")["state"] == "failed"
    # Any other message the old lease held unread goes back to the queue at the re-registration itself.
    direct = store.open_direct(store.owner, binding)
    store.post_message(Actor.user(store.owner), direct.id, "owner-30", "fyi", None)
    fresh = {"authorization": f"Bearer {again.json()['token']}"}
    owners = take(client, fresh)
    third = client.post(
        "/api/adapter/register", headers=enroll, json={**body, "current_token": again.json()["token"]}
    )
    assert third.status_code == 201, third.text
    with store._read() as db:
        assert store._delivery(db, owners["delivery"]["id"]).state == "queued"


def test_an_extension_moves_only_the_named_requests_deadline(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    start = clock.now
    request(client, binding, "review 15 ready", "review:15")
    working = read_unanswered(client, session, "review:15")
    request(client, binding, "review 16 ready", "review:16")
    queued = read_request(client, "review:16")["delivery"]["id"]
    clock.now += 20 * 3600
    extended = client.post(f"/api/adapter/deliveries/{working['delivery']['id']}/extend", headers=session)
    assert extended.status_code == 200, extended.text
    assert answer_by(store, "review:15") == clock.now + REQUEST_ANSWER_WINDOW
    assert answer_by(store, "review:16") == start + REQUEST_ANSWER_WINDOW
    # A queued request has no turn working on it, so it is refused and keeps its deadline.
    refused = client.post(f"/api/adapter/deliveries/{queued}/extend", headers=session)
    assert refused.status_code == 409
    assert answer_by(store, "review:16") == start + REQUEST_ANSWER_WINDOW
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    assert store.expire_requests() == 1
    assert read_request(client, "review:15")["state"] == "delivered"
    assert read_request(client, "review:16")["state"] == "expired"
    assert (
        reply(client, session, working["conversation"]["id"], "done", working["message"]["id"]).status_code
        == 201
    )
    assert read_request(client, "review:15")["state"] == "answered"


def test_extensions_never_keep_a_request_open_past_its_longest_life(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    admitted = clock.now
    request(client, binding, "review 31 ready", "review:31")
    working = read_unanswered(client, session, "review:31")
    path = f"/api/adapter/deliveries/{working['delivery']['id']}/extend"
    last = admitted + REQUEST_MAX_OPEN
    granted: list[float] = []
    while True:
        clock.now = answer_by(store, "review:31") - 3600  # the turn asks an hour before each deadline
        store.heartbeat(binding)
        extended = client.post(path, headers=session)
        if extended.status_code != 200:
            break
        granted.append(answer_by(store, "review:31"))
        assert len(granted) < 10, "the extensions never stopped"
    assert extended.status_code == 409 and "longest" in extended.json()["detail"], extended.text
    assert granted[-1] == last and all(at <= last for at in granted)
    clock.now = last
    store.heartbeat(binding)
    assert store.expire_requests() == 1
    assert read_request(client, "review:31")["state"] == "expired"


def test_only_a_request_has_a_deadline_to_extend(client: TestClient, store: Store) -> None:
    binding, session = register(client)
    direct = store.open_direct(store.owner, binding)
    store.post_message(Actor.user(store.owner), direct.id, "owner-x", "fyi", None)
    claimed = take(client, session)
    refused = client.post(f"/api/adapter/deliveries/{claimed['delivery']['id']}/extend", headers=session)
    assert refused.status_code == 422


def test_an_answer_after_the_deadline_is_refused_and_the_service_reads_expired(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client)
    request(client, binding, "review 17 ready", "review:17")
    claimed = read_unanswered(client, session, "review:17")
    clock.now += REQUEST_ANSWER_WINDOW
    # Past the deadline, before any sweep: the record and the answer rule already agree.
    assert read_request(client, "review:17")["state"] == "expired"
    for parent in (claimed["message"]["id"], None):
        late = reply(client, session, claimed["conversation"]["id"], "late", parent)
        assert late.status_code == 422
        assert "is expired, so it takes no answer (its deadline was" in late.json()["detail"]
    assert store.expire_requests() == 1
    record = read_request(client, "review:17")
    assert (record["state"], record["delivery"]["state"], record["answer"]) == ("expired", "failed", None)
    assert record["delivery"]["reason"].endswith("it was read by the session and not answered")


def test_the_ladder_window_a_request_reads_is_the_ladders() -> None:
    assert Policy().window == DEFAULT_LADDER_WINDOW


def test_an_unread_request_the_ladder_closes_first_keeps_its_deadline_and_shows_the_close(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """Handed to a session that declares `rewake` and not read, a request ends at the ladder's close: its
    record shows that time, the ladder ends it then, and extend refuses rather than answer a later one."""
    binding, session = register(client)
    request(client, binding, "review 40 ready", "review:40")
    claimed = take(client, session)
    shown = read_request(client, "review:40")["answer_by"]
    close = clock.now + Policy().window
    assert shown == utc_iso(close)
    refused = client.post(f"/api/adapter/deliveries/{claimed['delivery']['id']}/extend", headers=session)
    assert refused.status_code == 409 and "the wake ladder closes it at" in refused.json()["detail"]
    assert answer_by(store, "review:40") < clock.now + REQUEST_ANSWER_WINDOW + 1
    assert sweep(store, Policy(), store.owner) == 0  # fixes the close where the record said
    assert read_request(client, "review:40")["answer_by"] == shown
    clock.now = close - 1
    assert sweep(store, Policy(), store.owner) == 0
    clock.now = close
    assert sweep(store, Policy(), store.owner) == 1
    assert read_request(client, "review:40")["delivery"]["state"] == "uncertain"


def turn_request(store: Store, binding: str) -> str | None:
    """The request whose turn the session's reading is, as stored."""
    with store._read() as db:
        row = db.execute("SELECT turn_request FROM session_bindings WHERE id = ?", (binding,)).fetchone()
    return None if row["turn_request"] is None else str(row["turn_request"])


def turn(seq: int, state: str) -> dict[str, Any]:
    return {"turn": {"state": state, "waiting_for": None, "seq": seq}}


def claim_as(client: TestClient, session: dict[str, str], seq: int, reading: str) -> Any:
    """A claim carrying the adapter's turn reading, as every adapter that reports turn state sends."""
    return client.post("/api/adapter/claim", headers=session, json=turn(seq, reading))


def test_a_requests_turn_that_outlives_its_deadline_holds_the_queue_no_longer(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """The turn a request was handed into is the request's. One that never ends (busy on every claim)
    holds the requests behind it until that request's deadline, then the next one goes out instead of
    expiring in the queue."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 41 ready", "review:41")
    claimed = claim_as(client, session, 1, "idle")
    assert claimed.status_code == 200
    assert state(client, session, claimed.json()["delivery"]["id"], "accepted").status_code == 200
    assert claim_as(client, session, 2, "busy").status_code == 204
    clock.now += 3600
    request(client, binding, "review 42 ready", "review:42")
    clock.now = start + REQUEST_ANSWER_WINDOW - 1
    store.heartbeat(binding)
    assert claim_as(client, session, 3, "busy").status_code == 204
    clock.now += 1
    store.heartbeat(binding)
    assert store.expire_requests() == 1
    released = [
        e
        for e in store.events_after(
            Actor.user(store.owner), read_request(client, "review:42")["conversation_id"]
        )
        if e.type == "delivery.released"
    ]
    assert released, "the session was not told its queue moves"
    nxt = claim_as(client, session, 4, "busy")
    assert nxt.status_code == 200, nxt.text
    assert nxt.json()["message"]["text"] == "[forge-queue request] review 42 ready"
    assert state(client, session, nxt.json()["delivery"]["id"], "accepted").status_code == 200
    assert read_request(client, "review:42")["state"] == "delivered"


def test_an_answered_requests_turn_holds_the_queue_until_it_ends_or_the_deadline(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """An answer does not end the turn that wrote it, so the next request waits for that turn: until it
    reads idle, or at the latest the answered request's deadline."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 43 ready", "review:43")
    claimed = claim_as(client, session, 1, "idle").json()
    assert state(client, session, claimed["delivery"]["id"], "accepted").status_code == 200
    assert claim_as(client, session, 2, "busy").status_code == 204
    answered = reply(client, session, claimed["conversation"]["id"], "done", claimed["message"]["id"])
    assert answered.status_code == 201, answered.text
    clock.now += 3600
    request(client, binding, "review 44 ready", "review:44")
    assert claim_as(client, session, 3, "busy").status_code == 204
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    nxt = claim_as(client, session, 4, "busy")
    assert nxt.status_code == 200 and nxt.json()["message"]["text"] == "[forge-queue request] review 44 ready"


def test_a_turn_no_request_began_holds_the_queue_past_any_deadline(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """A turn that began with no request open is the session's own: a request waits for it to end, and
    one that waits past its deadline expires queued, as before."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    assert claim_as(client, session, 1, "busy").status_code == 204
    request(client, binding, "review 45 ready", "review:45")
    clock.now += REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    assert claim_as(client, session, 2, "busy").status_code == 204
    record = read_request(client, "review:45")
    assert (record["state"], record["delivery"]["state"]) == ("expired", "failed")
    assert turn_request(store, binding) is None


def test_a_turn_that_ends_and_begins_again_is_no_longer_the_requests(
    client: TestClient, store: Store, clock: Clock
) -> None:
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    request(client, binding, "review 46 ready", "review:46")
    claimed = claim_as(client, session, 1, "idle").json()
    assert state(client, session, claimed["delivery"]["id"], "accepted").status_code == 200
    assert claim_as(client, session, 2, "busy").status_code == 204
    assert turn_request(store, binding) == claimed["delivery"]["id"]
    assert claim_as(client, session, 3, "waiting").status_code == 204  # still the same turn
    assert turn_request(store, binding) == claimed["delivery"]["id"]
    assert (
        reply(client, session, claimed["conversation"]["id"], "done", claimed["message"]["id"]).status_code
        == 201
    )
    assert claim_as(client, session, 4, "idle").status_code == 204
    assert turn_request(store, binding) is None
    assert claim_as(client, session, 5, "busy").status_code == 204
    assert turn_request(store, binding) is None


# A request's turn starts at its hand-over (the verify's probes P1, P1b, P2, P3, M-h, M-i)

CLAUDE_TURNS = {**TOOL_PATH, "turn_state": True}  # `duplex mcp` for a Claude session: rewake and turn state


def handed(client: TestClient, session: dict[str, str], seq: int, *states: str) -> dict[str, Any]:
    """Claim the head with an idle reading and report it through `states`, as its adapter does."""
    claimed = claim_as(client, session, seq, "idle")
    assert claimed.status_code == 200, claimed.text
    body: dict[str, Any] = claimed.json()
    for to in states:
        assert state(client, session, body["delivery"]["id"], to).status_code == 200
    return body


def reading(client: TestClient, session: dict[str, str], seq: int, to: str) -> None:
    """A turn reading on its own, as `POST /api/adapter/turn` sends it: no claim, no sweep."""
    answer = client.post(
        "/api/adapter/turn", headers=session, json={"state": to, "waiting_for": None, "seq": seq}
    )
    assert answer.status_code == 200 and answer.json()["applied"], answer.text


def test_a_turn_the_session_starts_after_reading_idle_is_its_own(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """P1: a request read and left unanswered does not own the turn the session starts after its own turn
    ended; that turn holds the request behind it past the first one's deadline."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 50 ready", "review:50")
    handed(client, session, 1, "accepted", "consumed")
    reading(client, session, 2, "busy")
    reading(client, session, 3, "idle")
    reading(client, session, 4, "busy")  # a turn of the session's own, with review:50 still open
    clock.now += 3600
    request(client, binding, "review 51 ready", "review:51")
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    assert claim_as(client, session, 5, "busy").status_code == 204
    assert read_request(client, "review:50")["state"] == "expired"
    assert read_request(client, "review:51")["state"] == "queued"


def test_a_turn_started_after_a_requests_deadline_before_the_sweep_is_the_sessions_own(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """P1b: past the deadline of a request read and unanswered, before any sweep has ended it, the session
    starts a turn of its own; the request behind waits for that turn."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 52 ready", "review:52")
    handed(client, session, 1, "accepted", "consumed")
    reading(client, session, 2, "busy")
    reading(client, session, 3, "idle")
    clock.now += 3600
    request(client, binding, "review 53 ready", "review:53")
    clock.now = start + REQUEST_ANSWER_WINDOW + 1
    store.heartbeat(binding)
    reading(client, session, 4, "busy")
    assert claim_as(client, session, 5, "busy").status_code == 204
    assert read_request(client, "review:53")["state"] == "queued"


def test_a_registration_mid_turn_keeps_the_requests_turn(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """P2: the adapter of a session still in a request's turn registers again (same session); the turn is
    still the request's, so it stops holding the queue at that request's deadline."""
    body = {
        "provider": "codex",
        "native_id": uuid.uuid4().hex,
        "title": "App server",
        "workspace": "/work",
        "endpoint_ref": "local",
        "capabilities": APP_SERVER,
        "current_token": "",
    }
    enroll = {"authorization": f"Bearer {ENROLL}"}
    first = client.post("/api/adapter/register", headers=enroll, json=body).json()
    binding, session = first["binding"]["id"], {"authorization": f"Bearer {first['token']}"}
    start = clock.now
    request(client, binding, "review 54 ready", "review:54")
    handed(client, session, 1, "accepted")
    assert claim_as(client, session, 2, "busy").status_code == 204
    clock.now += 3600
    request(client, binding, "review 55 ready", "review:55")
    again = client.post(
        "/api/adapter/register", headers=enroll, json={**body, "current_token": first["token"]}
    )
    assert again.status_code == 201, again.text
    session = {"authorization": f"Bearer {again.json()['token']}"}
    assert claim_as(client, session, 1, "busy").status_code == 204
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    nxt = claim_as(client, session, 2, "busy")
    assert nxt.status_code == 200 and nxt.json()["message"]["text"] == "[forge-queue request] review 55 ready"


def test_a_requests_turn_ends_at_the_ladders_close_the_record_shows(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """P3: on a session that declares `rewake`, the ladder closes a request it never read; the turn it was
    handed into holds the queue until that close, the deadline its record shows, not a day later."""
    binding, session = register(client, capabilities=CLAUDE_TURNS)
    request(client, binding, "review 56 ready", "review:56")
    handed(client, session, 1, "accepted")
    assert claim_as(client, session, 2, "busy").status_code == 204
    request(client, binding, "review 57 ready", "review:57")
    close = read_request(client, "review:56")["answer_by"]
    clock.now += Policy().window
    assert sweep(store, Policy(), store.owner) == 1
    ended = read_request(client, "review:56")
    assert (ended["state"], ended["answer_by"]) == ("failed", close)
    nxt = claim_as(client, session, 3, "busy")
    assert nxt.status_code == 200 and nxt.json()["message"]["text"] == "[forge-queue request] review 57 ready"


def test_with_two_requests_open_the_turn_is_the_one_handed_over_last(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """M-h: a first request read and unanswered without its turn ever reading busy, then a second handed
    over and read starts the turn that hangs. The turn is the second's: the first's deadline releases
    nothing, the second's releases the third."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 58 ready", "review:58")
    handed(client, session, 1, "accepted", "consumed")
    clock.now += 3600
    request(client, binding, "review 59 ready", "review:59")
    handed(client, session, 2, "accepted", "consumed")
    reading(client, session, 3, "busy")
    clock.now += 3600
    request(client, binding, "review 60 ready", "review:60")
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    assert claim_as(client, session, 4, "busy").status_code == 204
    assert read_request(client, "review:58")["state"] == "expired"
    clock.now = start + 3600 + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    nxt = claim_as(client, session, 5, "busy")
    assert nxt.status_code == 200 and nxt.json()["message"]["text"] == "[forge-queue request] review 60 ready"


def test_a_session_that_reads_and_answers_before_its_busy_reading_lands_is_in_the_requests_turn(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """M-i: a Claude session reads the request and answers it while its record still read idle, then its
    busy reading lands and the turn hangs; the turn is still the request's, so its deadline releases it."""
    binding, session = register(client, capabilities=CLAUDE_TURNS)
    start = clock.now
    request(client, binding, "review 61 ready", "review:61")
    claimed = handed(client, session, 1, "accepted", "consumed")
    answered = reply(client, session, claimed["conversation"]["id"], "done", claimed["message"]["id"])
    assert answered.status_code == 201, answered.text
    assert claim_as(client, session, 2, "idle").status_code == 204  # the record has not caught up
    assert claim_as(client, session, 3, "busy").status_code == 204
    clock.now += 3600
    request(client, binding, "review 62 ready", "review:62")
    assert claim_as(client, session, 4, "busy").status_code == 204
    clock.now = start + REQUEST_ANSWER_WINDOW
    store.heartbeat(binding)
    nxt = claim_as(client, session, 5, "busy")
    assert nxt.status_code == 200 and nxt.json()["message"]["text"] == "[forge-queue request] review 62 ready"


def test_the_sweep_tells_the_session_once_when_an_answered_requests_turn_passes_its_deadline(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """A request's turn that outlives its deadline after an answer (no expiry happens) is announced by the
    sweep, once, naming the request."""
    binding, session = register(client, "App server", provider="codex", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 63 ready", "review:63")
    claimed = handed(client, session, 1, "accepted")
    assert claim_as(client, session, 2, "busy").status_code == 204
    assert (
        reply(client, session, claimed["conversation"]["id"], "done", claimed["message"]["id"]).status_code
        == 201
    )
    clock.now += 3600
    request(client, binding, "review 64 ready", "review:64")
    conversation = read_request(client, "review:64")["conversation_id"]

    def released() -> list[Any]:
        events = store.events_after(Actor.user(store.owner), conversation)
        return [e for e in events if e.type == "delivery.released"]

    clock.now = start + REQUEST_ANSWER_WINDOW - 1
    store.heartbeat(binding)
    assert store.expire_requests() == 0 and released() == []
    clock.now += 1
    assert store.expire_requests() == 0
    store.expire_requests()
    told = released()
    assert len(told) == 1 and told[0].payload["turn_request"] == claimed["delivery"]["id"]


# A request's turn once seen running ends at the next idle, whatever came between (the verify's P3a, P3b)


def test_a_requests_turn_seen_running_ends_at_idle_after_a_registration(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """P3a: the session's adapter registers again after the request's turn ran, so the next reading follows
    `unknown`; the idle that ends the turn still ends the request's, and the turn the session then starts
    is its own, holding the request behind it past the first one's deadline."""
    body = {
        "provider": "codex",
        "native_id": uuid.uuid4().hex,
        "title": "App server",
        "workspace": "/work",
        "endpoint_ref": "local",
        "capabilities": APP_SERVER,
        "current_token": "",
    }
    enroll = {"authorization": f"Bearer {ENROLL}"}
    first = client.post("/api/adapter/register", headers=enroll, json=body).json()
    binding, session = first["binding"]["id"], {"authorization": f"Bearer {first['token']}"}
    start = clock.now
    request(client, binding, "review 70 ready", "review:70")
    claimed = handed(client, session, 1, "accepted")
    reading(client, session, 2, "busy")
    answered = reply(client, session, claimed["conversation"]["id"], "done", claimed["message"]["id"])
    assert answered.status_code == 201, answered.text
    again = client.post(
        "/api/adapter/register", headers=enroll, json={**body, "current_token": first["token"]}
    )
    assert again.status_code == 201, again.text
    session = {"authorization": f"Bearer {again.json()['token']}"}
    reading(client, session, 1, "idle")
    assert turn_request(store, binding) is None
    reading(client, session, 2, "busy")  # a turn of the session's own
    clock.now += 3600
    request(client, binding, "review 71 ready", "review:71")
    clock.now = start + REQUEST_ANSWER_WINDOW + 1
    store.heartbeat(binding)
    assert claim_as(client, session, 3, "busy").status_code == 204
    assert read_request(client, "review:71")["state"] == "queued"


def test_a_requests_turn_seen_running_ends_at_idle_after_an_unknown_reading(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """P3b: `duplex opencode` reads `unknown` while OpenCode is away and idle once it is back; that idle
    ends the request's turn, so the session's next turn is its own. An idle before the turn ran (the session
    not yet woken) keeps the request's."""
    binding, session = register(client, "OpenCode", provider="opencode", capabilities=APP_SERVER)
    start = clock.now
    request(client, binding, "review 72 ready", "review:72")
    claimed = handed(client, session, 1, "accepted")
    reading(client, session, 2, "idle")  # not yet woken
    assert turn_request(store, binding) == claimed["delivery"]["id"]
    reading(client, session, 3, "busy")
    reading(client, session, 4, "unknown")
    assert turn_request(store, binding) == claimed["delivery"]["id"]
    reading(client, session, 5, "idle")
    assert turn_request(store, binding) is None
    reading(client, session, 6, "busy")  # a turn of the session's own
    clock.now += 3600
    request(client, binding, "review 73 ready", "review:73")
    clock.now = start + REQUEST_ANSWER_WINDOW + 1
    store.heartbeat(binding)
    assert claim_as(client, session, 7, "busy").status_code == 204
    assert read_request(client, "review:73")["state"] == "queued"


def test_a_new_hand_over_starts_a_turn_not_yet_seen_running(
    client: TestClient, store: Store, clock: Clock
) -> None:
    """A request handed over while the session reads `unknown` after an earlier request's turn ran starts
    a turn of its own that has not run yet, so an idle before the session wakes for it keeps it."""
    binding, session = register(client, "OpenCode", provider="opencode", capabilities=APP_SERVER)
    request(client, binding, "review 74 ready", "review:74")
    first = handed(client, session, 1, "accepted")
    reading(client, session, 2, "busy")
    assert (
        reply(client, session, first["conversation"]["id"], "done", first["message"]["id"]).status_code == 201
    )
    request(client, binding, "review 75 ready", "review:75")
    second = claim_as(client, session, 3, "unknown")
    assert second.status_code == 200, second.text
    assert state(client, session, second.json()["delivery"]["id"], "accepted").status_code == 200
    reading(client, session, 4, "idle")  # not yet woken for the second
    assert turn_request(store, binding) == second.json()["delivery"]["id"]
