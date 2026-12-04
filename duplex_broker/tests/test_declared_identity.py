"""The declared identity (ha-management docs/identity-checkout.md): an adapter sends Estate-Client and
Estate-Orch, the broker records them on the binding, and members and messages show them. It is recorded,
never checked: a request without it is served as before and reads as undeclared."""

from __future__ import annotations

import uuid
from collections.abc import Iterator
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker.api import Settings, create_app
from duplex_broker.store import Store

CODE = "pair-me"
ENROLL = "enroll-me"


@pytest.fixture
def client() -> Iterator[TestClient]:
    store = Store(":memory:")
    with TestClient(create_app(store, Settings(pairing_code=CODE, enrollment_token=ENROLL))) as c:
        yield c
    store.close()


def declaring(client_name: str, orch: str | None = None) -> dict[str, str]:
    return {"estate-client": client_name, **({"estate-orch": orch} if orch is not None else {})}


def register(
    client: TestClient, native: str, headers: dict[str, str] | None = None, current: str = ""
) -> tuple[str, dict[str, str]]:
    r = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}", **(headers or {})},
        json={
            "provider": "claude",
            "native_id": native,
            "title": f"session {native}",
            "workspace": "D:/work/x",
            "endpoint_ref": "local",
            "capabilities": {"receive_messages": "verified"},
            "current_token": current,
        },
    )
    assert r.status_code == 201, r.text
    return r.json()["binding"]["id"], {"authorization": f"Bearer {r.json()['token']}"}


def own(client: TestClient, auth: dict[str, str]) -> Any:
    return client.get("/api/adapter/binding", headers=auth).json()["declared"]


def test_a_registration_records_the_declared_client_and_orchestrator(client: TestClient) -> None:
    _, auth = register(client, "s-1", declaring("claude", "s-1"))
    assert own(client, auth) == {"client": "claude", "orch": "s-1"}


def test_an_undeclared_registration_is_served_and_reads_as_undeclared(client: TestClient) -> None:
    _, auth = register(client, "s-2")
    assert own(client, auth) is None


def test_an_adapter_call_records_a_new_declaration_and_an_undeclared_call_keeps_it(
    client: TestClient,
) -> None:
    _, auth = register(client, "t-1")
    client.get("/api/adapter/binding", headers={**auth, **declaring("codex", "t-1")})
    assert own(client, auth) == {"client": "codex", "orch": "t-1"}
    # No headers say nothing: the recorded declaration stays.
    assert own(client, auth) == {"client": "codex", "orch": "t-1"}
    # A registration again without headers is an adapter that no longer declares.
    _, again = register(client, "t-1", None, auth["authorization"].removeprefix("Bearer "))
    assert own(client, again) is None


def test_declared_values_are_cut_to_the_header_safe_form(client: TestClient) -> None:
    _, auth = register(client, "s-3", declaring(" claude ", "a b;c" + "x" * 300))
    declared = own(client, auth)
    assert declared["client"] == "claude"
    assert declared["orch"].startswith("a_b_c") and len(declared["orch"]) == 128
    _, blank = register(client, "s-4", declaring("  ", "s-4"))
    assert own(client, blank) is None  # an orchestrator with no client is no declaration


def test_members_and_messages_show_the_senders_declared_identity(client: TestClient) -> None:
    csrf = {"x-csrf-token": client.post("/api/pair", json={"code": CODE}).json()["csrf"]}
    claude, claude_auth = register(client, "s-5", declaring("claude", "s-5"))
    codex, codex_auth = register(client, "t-5")
    group = client.post("/api/conversations", json={"title": "g"}, headers=csrf).json()["id"]
    for binding in (claude, codex):
        client.post(f"/api/conversations/{group}/members", json={"binding_id": binding}, headers=csrf)

    members = {
        m["id"]: m
        for m in client.get(f"/api/adapter/conversations/{group}", headers=codex_auth).json()["members"]
    }
    assert members[claude]["declared"] == {"client": "claude", "orch": "s-5"}
    assert members[codex]["declared"] is None

    sent = client.post(
        "/api/adapter/messages",
        headers=claude_auth,
        json={
            "conversation_id": group,
            "client_message_id": uuid.uuid4().hex,
            "text": "hi",
            "recipients": [codex],
        },
    )
    assert sent.status_code == 201, sent.text
    message = client.post("/api/adapter/claim", headers=codex_auth).json()["message"]
    assert message["from"]["declared"] == {"client": "claude", "orch": "s-5"}
    assert "declared" not in message["to"][0]  # an undeclared party carries no key
