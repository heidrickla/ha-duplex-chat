"""The broker assigns a live Claude or Codex binding to the orchestrator role, by the owner or the holder."""

from __future__ import annotations

import uuid
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

import pytest
from fastapi.testclient import TestClient

import duplex_broker.store as store_module
from duplex_broker.api import Settings, create_app
from duplex_broker.store import ORCHESTRATOR_ROLE, SCHEMA_VERSION, Forbidden, Store

ROLE_PATH = f"/api/roles/{ORCHESTRATOR_ROLE}"
TRANSFER_PATH = f"/api/adapter/roles/{ORCHESTRATOR_ROLE}/transfer"
RESOLVE_PATH = f"/api/service/forge-review/roles/{ORCHESTRATOR_ROLE}"
REVIEW = {"authorization": "Bearer review-fixture"}
SETTINGS = Settings(
    pairing_code="pair-fixture",
    enrollment_token="register-fixture",
    services={"forge-review": "review-fixture"},
)


class Clock:
    now: float = 1_800_000_000

    def __call__(self) -> float:
        return self.now


@pytest.fixture
def clock() -> Clock:
    return Clock()


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    broker = Store(":memory:", now=clock, binding_idle_hours=1)
    yield broker
    broker.close()


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    with TestClient(create_app(store, SETTINGS)) as connection:
        yield connection


def register(client: TestClient, provider: str = "claude") -> tuple[str, dict[str, str]]:
    answer = client.post(
        "/api/adapter/register",
        headers={"authorization": "Bearer register-fixture"},
        json={
            "provider": provider,
            "native_id": uuid.uuid4().hex,
            "title": "Orchestrator fixture",
            "workspace": "/work",
            "endpoint_ref": "local",
            "capabilities": {"tasks": True},
        },
    )
    assert answer.status_code == 201
    body = answer.json()
    return body["binding"]["id"], {"authorization": f"Bearer {body['token']}"}


def pair(client: TestClient) -> dict[str, str]:
    answer = client.post("/api/pair", json={"code": "pair-fixture"})
    assert answer.status_code == 200
    return {"x-csrf-token": answer.json()["csrf"]}


def view(state: str, binding_id: str | None = None) -> dict[str, Any]:
    return {"role": ORCHESTRATOR_ROLE, "state": state, "binding_id": binding_id}


def test_the_owner_can_assign_override_and_clear_the_role(client: TestClient) -> None:
    first, _ = register(client)
    second, successor = register(client)
    codex, _ = register(client, "codex")
    opencode, _ = register(client, "opencode")
    assert client.get(ROLE_PATH).status_code == 401
    assert client.get(RESOLVE_PATH).status_code == 401
    assert client.get(RESOLVE_PATH, headers=REVIEW).json() == view("unassigned")
    owner = pair(client)
    assert client.post(ROLE_PATH, json={"binding_id": first}).status_code == 403
    assert client.post(ROLE_PATH, headers=REVIEW, json={"binding_id": first}).status_code == 403
    assert client.post(ROLE_PATH, headers=successor, json={"binding_id": first}).status_code == 403
    assert client.post(ROLE_PATH, headers=owner, json={}).status_code == 422
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": opencode}).status_code == 422
    assert (
        client.post(ROLE_PATH, headers=owner, json={"binding_id": first, "role": "forged"}).status_code == 422
    )
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": first}).json() == view("active", first)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": second}).json() == view("active", second)
    assert client.get(RESOLVE_PATH, headers=REVIEW).json() == view("active", second)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": codex}).json() == view("active", codex)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": None}).json() == view("unassigned")
    assert client.get(ROLE_PATH).json() == view("unassigned")
    assert client.get(RESOLVE_PATH, headers=REVIEW).json() == view("unassigned")


def test_only_the_live_holder_can_pass_the_role(client: TestClient) -> None:
    first, holder = register(client)
    second, successor = register(client)
    third, _ = register(client)
    owner = pair(client)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": first}).status_code == 200
    assert client.post(TRANSFER_PATH, headers=REVIEW, json={"binding_id": third}).status_code == 403
    assert (
        client.post(
            TRANSFER_PATH,
            headers={**successor, "Estate-Client": "claude", "Estate-Orch": first},
            json={"binding_id": third},
        ).status_code
        == 403
    )
    assert client.post(TRANSFER_PATH, headers=holder, json={"binding_id": second}).json() == view(
        "active", second
    )
    assert client.post(TRANSFER_PATH, headers=holder, json={"binding_id": third}).status_code == 403
    assert client.post(TRANSFER_PATH, headers=successor, json={"binding_id": third}).json() == view(
        "active", third
    )


def test_the_role_passes_to_codex_and_back_but_not_to_other_providers(
    client: TestClient, clock: Clock
) -> None:
    first, holder = register(client)
    codex, codex_holder = register(client, "codex")
    stale, _ = register(client, "codex")
    others = [register(client, name)[0] for name in ("antigravity", "opencode")]
    owner = pair(client)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": first}).status_code == 200
    for target in others:
        refused = client.post(TRANSFER_PATH, headers=holder, json={"binding_id": target})
        assert refused.status_code == 422
        assert "live Claude or Codex session" in refused.text
    assert client.get(RESOLVE_PATH, headers=REVIEW).json() == view("active", first)
    assert client.post(TRANSFER_PATH, headers=holder, json={"binding_id": codex}).json() == view(
        "active", codex
    )
    back, _ = register(client)
    assert client.post(TRANSFER_PATH, headers=codex_holder, json={"binding_id": back}).json() == view(
        "active", back
    )
    clock.now += 3601
    fresh, _ = register(client, "codex")
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": stale}).status_code == 422
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": fresh}).json() == view("active", fresh)


@pytest.mark.parametrize("reason", ["idle", "released", "retired"])
def test_inactive_binding_is_not_routed_and_cannot_pass_the_role(
    client: TestClient, store: Store, clock: Clock, reason: str
) -> None:
    first, holder = register(client)
    authenticated = store.get_binding(first)
    owner = pair(client)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": first}).status_code == 200
    if reason == "idle":
        clock.now += 3601
    else:
        action = "release" if reason == "released" else "retire"
        assert client.post(f"/api/sessions/{first}/{action}", headers=owner).status_code == 200
    second, _ = register(client)
    assert client.get(RESOLVE_PATH, headers=REVIEW).json() == view("inactive")
    assert client.post(TRANSFER_PATH, headers=holder, json={"binding_id": second}).status_code in (403, 410)
    with pytest.raises(Forbidden):
        store.transfer_orchestrator_role(authenticated, second)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": first}).status_code == 422
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": second}).json() == view("active", second)


def test_two_transfers_from_one_holder_cannot_both_take_the_role(client: TestClient) -> None:
    first, holder = register(client)
    second, _ = register(client)
    third, _ = register(client)
    owner = pair(client)
    assert client.post(ROLE_PATH, headers=owner, json={"binding_id": first}).status_code == 200

    def transfer(target: str) -> tuple[int, str]:
        answer = client.post(TRANSFER_PATH, headers=holder, json={"binding_id": target})
        return answer.status_code, target

    with ThreadPoolExecutor(max_workers=2) as pool:
        transfers = sorted(pool.map(transfer, (second, third)))
    assert [status for status, _ in transfers] == [200, 403]
    assert client.get(RESOLVE_PATH, headers=REVIEW).json() == view("active", transfers[0][1])


def test_schema_23_upgrades_unassigned_and_keeps_the_assignment_across_restart(
    tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "duplex.sqlite"
    with monkeypatch.context() as old:
        old.setattr(store_module, "SCHEMA_VERSION", 23)
        broker = Store(path, now=clock)
        with TestClient(create_app(broker, SETTINGS)) as connection:
            first, _ = register(connection)
        broker.close()

    broker = Store(path, now=clock)
    assert broker.schema == SCHEMA_VERSION == 24
    with TestClient(create_app(broker, SETTINGS)) as connection:
        assert connection.get(RESOLVE_PATH, headers=REVIEW).json() == view("unassigned")
        owner = pair(connection)
        assert connection.post(ROLE_PATH, headers=owner, json={"binding_id": first}).json() == view(
            "active", first
        )
    broker.close()

    reopened = Store(path, now=clock)
    try:
        with TestClient(create_app(reopened, SETTINGS)) as connection:
            assert connection.get(RESOLVE_PATH, headers=REVIEW).json() == view("active", first)
    finally:
        reopened.close()
