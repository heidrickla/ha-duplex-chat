"""A session renamed in its runtime: `POST /api/adapter/title` renames its binding under its own token,
without a registration, so nothing the binding holds is reset."""

from __future__ import annotations

import re
import unicodedata
import uuid
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker import ids
from duplex_broker.api import Settings, create_app
from duplex_broker.store import Store

CODE = "pair-me"
ENROLL = "enroll-me"
SERVICE = "svc-token"
TITLE = "/api/adapter/title"
Headers = dict[str, str]


@pytest.fixture
def store() -> Iterator[Store]:
    s = Store(":memory:")
    yield s
    s.close()


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    settings = Settings(pairing_code=CODE, enrollment_token=ENROLL, services={"watch": SERVICE})
    with TestClient(create_app(store, settings)) as c:
        yield c


def paired(client: TestClient) -> Headers:
    r = client.post("/api/pair", json={"code": CODE})
    assert r.status_code == 200, r.text
    return {"x-csrf-token": r.json()["csrf"]}


def register(client: TestClient, title: str, native: str | None = None) -> tuple[dict[str, Any], Headers]:
    r = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json={
            "provider": "claude",
            "native_id": native or uuid.uuid4().hex,
            "title": title,
            "workspace": "w",
            "endpoint_ref": "e",
            "capabilities": {"receive_messages": "verified", "send_modes": ["auto"], "tasks": True},
        },
    )
    assert r.status_code == 201, r.text
    return r.json()["binding"], {"authorization": f"Bearer {r.json()['token']}"}


def titles(client: TestClient) -> dict[str, str]:
    """Each session's title as the panel's status and the service listing show it; both must agree."""
    panel = {s["id"]: s["title"] for s in client.get("/api/status").json()["sessions"]}
    listed = client.get("/api/service/watch/sessions", headers={"authorization": f"Bearer {SERVICE}"})
    service = {s["id"]: s["title"] for s in listed.json()}
    assert panel == service
    return panel


def test_a_rename_reaches_the_panel_and_the_listing_and_resets_nothing(client: TestClient) -> None:
    csrf = paired(client)
    binding, auth = register(client, "Builder")
    dm = client.post("/api/direct-conversations", json={"binding_id": binding["id"]}, headers=csrf).json()
    sent = client.post(
        f"/api/conversations/{dm['id']}/messages",
        json={"client_message_id": "c1", "text": "hi"},
        headers=csrf,
    )
    assert sent.status_code == 201
    claimed = client.post("/api/adapter/claim", headers=auth).json()
    before = client.get(f"/api/conversations/{dm['id']}/events").json()

    r = client.post(TITLE, json={"title": "Reviewer"}, headers=auth)

    assert r.status_code == 200, r.text
    assert r.json()["binding"]["title"] == "Reviewer"
    assert r.json()["shared_with"] == []
    assert titles(client)[binding["id"]] == "Reviewer"
    convs = {c["id"]: c for c in client.get("/api/status").json()["conversations"]}
    assert convs[dm["id"]]["title"] == "Reviewer"  # the panel's "Direct: <title>"
    members = client.get(f"/api/conversations/{dm['id']}").json()["members"]
    assert [m["title"] for m in members if m["id"] == binding["id"]] == ["Reviewer"]
    # The same lease and token: the delivery it holds stays in flight, and a claim still works.
    assert r.json()["binding"]["lease_generation"] == binding["lease_generation"]
    deliveries = client.get("/api/adapter/deliveries?state=dispatching", headers=auth).json()
    assert [d["id"] for d in deliveries] == [claimed["delivery"]["id"]]
    assert client.post("/api/adapter/claim", headers=auth).status_code == 204
    # Messages already sent keep the envelope they were written with.
    after = client.get(f"/api/conversations/{dm['id']}/events").json()
    accepted = [e for e in after if e["type"] == "message.accepted"]
    assert accepted == [e for e in before if e["type"] == "message.accepted"]
    assert accepted[0]["payload"]["to"][0]["title"] == "Builder"


def test_only_the_binding_s_own_current_token_renames_it(client: TestClient) -> None:
    csrf = paired(client)
    binding, auth = register(client, "Builder")
    _, other = register(client, "Other")
    assert client.post(TITLE, json={"title": "X"}).status_code == 401
    assert (
        client.post(TITLE, json={"title": "X"}, headers={"authorization": "Bearer nope"}).status_code == 403
    )
    # Another session's token renames that session, never this one.
    assert client.post(TITLE, json={"title": "Elsewhere"}, headers=other).status_code == 200
    assert titles(client)[binding["id"]] == "Builder"
    # A token superseded by a registration or by the owner's release renames nothing.
    _, fresh = register_again(client, binding["native_id"], auth)
    assert client.post(TITLE, json={"title": "Stale"}, headers=auth).status_code == 403
    assert client.post(f"/api/sessions/{binding['id']}/release", headers=csrf).status_code == 200
    assert client.post(TITLE, json={"title": "Released"}, headers=fresh).status_code == 403
    assert titles(client)[binding["id"]] == "Builder"


def register_again(client: TestClient, native: str, auth: Headers) -> tuple[dict[str, Any], Headers]:
    r = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json={
            "provider": "claude",
            "native_id": native,
            "title": "Builder",
            "workspace": "w",
            "endpoint_ref": "e",
            "capabilities": {"receive_messages": "verified"},
            "current_token": auth["authorization"].removeprefix("Bearer "),
        },
    )
    assert r.status_code == 201, r.text
    return r.json()["binding"], {"authorization": f"Bearer {r.json()['token']}"}


@pytest.mark.parametrize(
    ("title", "why"),
    [
        ("My ChatGPT helper", "only the configured ChatGPT connector title may use that name"),
        ("chatgpt", "only the configured ChatGPT connector title may use that name"),
        ("   ", "a session title cannot begin or end with whitespace"),
        ("  Spaced  ", "a session title cannot begin or end with whitespace"),
        ("Reviewer\u3000", "a session title cannot begin or end with whitespace"),
        ("Reviewer\x1f", "a session title cannot hold a control character"),
        ("a\tb", "a session title cannot hold a control character"),
    ],
)
def test_a_title_out_of_its_normal_form_is_refused_by_rename_and_registration_alike(
    client: TestClient, title: str, why: str
) -> None:
    paired(client)
    binding, auth = register(client, "Builder")
    r = client.post(TITLE, json={"title": title}, headers=auth)
    assert r.status_code == 422
    assert r.json()["detail"] == why
    assert titles(client)[binding["id"]] == "Builder"
    # The broker never normalizes: a registration with that title is refused the same way.
    again = client.post(
        "/api/adapter/register", headers={"authorization": f"Bearer {ENROLL}"}, json=body(title)
    )
    assert again.status_code == 422
    assert again.json()["detail"] == why


def body(title: str, native: str | None = None) -> dict[str, Any]:
    return {
        "provider": "claude",
        "native_id": native or uuid.uuid4().hex,
        "title": title,
        "workspace": "w",
        "endpoint_ref": "e",
        "capabilities": {"receive_messages": "verified"},
    }


def test_a_title_that_is_an_active_session_s_id_is_refused_in_either_form(client: TestClient) -> None:
    paired(client)
    target, _ = register(client, "Target")
    binding, auth = register(client, "Builder")
    displayed = str(uuid.UUID(hex=target["id"]))
    for title in (target["id"], displayed):
        r = client.post(TITLE, json={"title": title}, headers=auth)
        assert r.status_code == 422
        assert r.json()["detail"] == "a session title cannot be an active session's id"
        enroll = {"authorization": f"Bearer {ENROLL}"}
        assert client.post("/api/adapter/register", headers=enroll, json=body(title)).status_code == 422
    assert titles(client)[binding["id"]] == "Builder"
    # An id-shaped title that is no session's id is an ordinary title.
    assert client.post(TITLE, json={"title": uuid.uuid4().hex}, headers=auth).status_code == 200


def test_isspace_outside_the_control_characters_is_unicode_white_space() -> None:
    # The broker judges an edge by str.isspace, the adapter by Rust's char::is_whitespace (Unicode
    # White_Space). Outside Cc, which a title never holds, the two are this one set.
    white_space = {0x20, 0xA0, 0x1680, *range(0x2000, 0x200B), 0x2028, 0x2029, 0x202F, 0x205F, 0x3000}
    spaces = {c for c in range(0x110000) if chr(c).isspace() and unicodedata.category(chr(c)) != "Cc"}
    assert spaces == white_space


def test_a_title_out_of_bounds_is_refused(client: TestClient) -> None:
    paired(client)
    binding, auth = register(client, "Builder")
    assert client.post(TITLE, json={"title": ""}, headers=auth).status_code == 422
    assert client.post(TITLE, json={"title": "x" * 201}, headers=auth).status_code == 422
    assert client.post(TITLE, json={"title": "\U0001f600" * 201}, headers=auth).status_code == 422
    # 200 code points, as the adapter counts them, not 200 UTF-16 units or bytes.
    assert client.post(TITLE, json={"title": "\U0001f600" * 200}, headers=auth).status_code == 200
    assert titles(client)[binding["id"]] == "\U0001f600" * 200


def test_a_title_another_session_has_is_taken_and_a_name_for_both_is_refused_as_ambiguous(
    client: TestClient,
) -> None:
    paired(client)
    first, _ = register(client, "Builder")
    second, auth = register(client, "Reviewer")
    _, requester = register(client, "Lead")

    r = client.post(TITLE, json={"title": "Builder"}, headers=auth)

    # Taken as a registration would take it, with the sessions whose title is the same without case.
    assert r.status_code == 200, r.text
    assert r.json()["shared_with"] == [first["id"]]
    assert titles(client)[second["id"]] == "Builder"
    task = {"to": "Builder", "task": "t", "done_when": "d"}
    refused = client.post("/api/adapter/tasks", json=task, headers=requester)
    assert refused.status_code == 422
    assert "names 2 active sessions; use a session id" in refused.json()["detail"]
    by_id = client.post("/api/adapter/tasks", json={**task, "to": second["id"]}, headers=requester)
    assert by_id.status_code == 201
    # `shared_with` compares without case, as `duplex` and the connector resolve a recipient name in a
    # conversation; a task's `to` takes the exact title, so it stays unique when only the case differs.
    assert client.post(TITLE, json={"title": "BUILDER"}, headers=auth).json()["shared_with"] == [first["id"]]
    unique = client.post("/api/adapter/tasks", json=task, headers=requester)
    assert unique.status_code == 201
    assert unique.json()["assignee"]["id"] == first["id"]


def test_the_adapter_s_title_messages_are_the_broker_s() -> None:
    """duplex refuses an opencode.json title with `identity::title_problem`, which names the
    problem in the broker's words."""
    source = (Path(__file__).resolve().parents[2] / "crates/duplex/src/identity.rs").read_text(
        encoding="utf-8"
    )
    body = source[source.index("pub fn title_problem") : source.index("/// The only variables")]
    rust = set(re.findall(r'Some\("([^"]+)"\)', body))
    probes = ["", "x" * 201, "a\tb", "a "]
    assert rust == {ids.title_problem(t) for t in probes}
