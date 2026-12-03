"""GUI deliveries stay queued until their own conversation calls the broker."""

from __future__ import annotations

from fastapi.testclient import TestClient

from duplex_broker.api import Settings, create_app
from duplex_broker.store import REQUEST_ANSWER_WINDOW, Store


def register(
    client: TestClient, native_id: str, capabilities: dict[str, object]
) -> tuple[str, dict[str, str]]:
    response = client.post(
        "/api/adapter/register",
        headers={"authorization": "Bearer enroll"},
        json={
            "provider": "antigravity",
            "native_id": native_id,
            "title": f"GUI {native_id}",
            "workspace": "/workspace",
            "endpoint_ref": "antigravity-gui-mcp",
            "capabilities": capabilities,
        },
    )
    assert response.status_code == 201, response.text
    body = response.json()
    return body["binding"]["id"], {"authorization": f"Bearer {body['token']}"}


def test_gui_claims_are_explicit_and_scoped_to_their_binding() -> None:
    store = Store(":memory:")
    with TestClient(create_app(store, Settings(pairing_code="pair", enrollment_token="enroll"))) as client:
        csrf = {"x-csrf-token": client.post("/api/pair", json={"code": "pair"}).json()["csrf"]}
        a, auth_a = register(client, "gui-a", {"send_modes": ["auto"], "delivery": "on_demand"})
        b, auth_b = register(client, "gui-b", {"send_modes": ["auto"], "delivery": "on_demand"})
        direct_a = client.post("/api/direct-conversations", json={"binding_id": a}, headers=csrf).json()
        direct_b = client.post("/api/direct-conversations", json={"binding_id": b}, headers=csrf).json()
        for direct, text in ((direct_a, "for A"), (direct_b, "for B")):
            sent = client.post(
                f"/api/conversations/{direct['id']}/messages",
                json={"client_message_id": text.replace(" ", "-"), "text": text},
                headers=csrf,
            )
            assert sent.status_code == 201, sent.text

        # A live MCP process does not imply a GUI conversation was prompted.
        assert client.post("/api/adapter/claim", headers=auth_a).status_code == 422
        assert client.post("/api/adapter/claim", headers=auth_b, json={}).status_code == 422
        assert store.open_deliveries(a)[1] == 1
        assert store.open_deliveries(b)[1] == 1

        taken_a = client.post("/api/adapter/claim", headers=auth_a, json={"pull": True})
        assert taken_a.status_code == 200
        assert taken_a.json()["message"]["text"] == "for A"
        assert store.open_deliveries(b)[1] == 1
        assert client.post("/api/adapter/claim", headers=auth_a, json={"pull": True}).status_code == 204
        taken_b = client.post("/api/adapter/claim", headers=auth_b, json={"pull": True})
        assert taken_b.status_code == 200
        assert taken_b.json()["message"]["text"] == "for B"
    store.close()


def test_on_demand_registration_rejects_wake_claims_and_other_providers() -> None:
    store = Store(":memory:")
    with TestClient(create_app(store, Settings(enrollment_token="enroll"))) as client:
        for capabilities in (
            {"delivery": "on_demand", "rewake": "verified"},
            {"delivery": "unverified"},
        ):
            response = client.post(
                "/api/adapter/register",
                headers={"authorization": "Bearer enroll"},
                json={
                    "provider": "antigravity",
                    "native_id": "bad",
                    "title": "bad",
                    "workspace": "/w",
                    "endpoint_ref": "gui",
                    "capabilities": capabilities,
                },
            )
            assert response.status_code == 422
        for provider in ("claude", "codex", "opencode"):
            response = client.post(
                "/api/adapter/register",
                headers={"authorization": "Bearer enroll"},
                json={
                    "provider": provider,
                    "native_id": provider,
                    "title": provider,
                    "workspace": "/w",
                    "endpoint_ref": "gui",
                    "capabilities": {"delivery": "on_demand"},
                },
            )
            assert response.status_code == 422
        _, wake_auth = register(client, "native", {"send_modes": ["auto"]})
        assert client.post("/api/adapter/claim", headers=wake_auth, json={"pull": True}).status_code == 422
        assert client.post("/api/adapter/claim", headers=wake_auth).status_code == 204
    store.close()


def test_gui_claim_is_not_retried_silently_after_an_adapter_restart() -> None:
    store = Store(":memory:")
    with TestClient(create_app(store, Settings(pairing_code="pair", enrollment_token="enroll"))) as client:
        csrf = {"x-csrf-token": client.post("/api/pair", json={"code": "pair"}).json()["csrf"]}
        binding, auth = register(client, "gui-restart", {"send_modes": ["auto"], "delivery": "on_demand"})
        direct = client.post("/api/direct-conversations", json={"binding_id": binding}, headers=csrf).json()
        for i in (1, 2):
            assert (
                client.post(
                    f"/api/conversations/{direct['id']}/messages",
                    json={"client_message_id": f"restart-{i}", "text": f"message {i}"},
                    headers=csrf,
                ).status_code
                == 201
            )
        first = client.post("/api/adapter/claim", headers=auth, json={"pull": True})
        assert first.status_code == 200
        first_id = first.json()["delivery"]["id"]
        assert client.post("/api/adapter/claim", headers=auth, json={"pull": True}).status_code == 204
        restart = client.post(
            "/api/adapter/register",
            headers={"authorization": "Bearer enroll"},
            json={
                "provider": "antigravity",
                "native_id": "gui-restart",
                "title": "GUI gui-restart",
                "workspace": "/workspace",
                "endpoint_ref": "antigravity-gui-mcp",
                "capabilities": {"send_modes": ["auto"], "delivery": "on_demand"},
                "current_token": auth["authorization"].removeprefix("Bearer "),
            },
        )
        assert restart.status_code == 201, restart.text
        new_auth = {"authorization": f"Bearer {restart.json()['token']}"}
        assert client.post("/api/adapter/claim", headers=auth, json={"pull": True}).status_code == 403
        second = client.post("/api/adapter/claim", headers=new_auth, json={"pull": True})
        assert second.status_code == 200
        assert second.json()["message"]["text"] == "message 2"
        with store._read() as db:
            row = db.execute("SELECT state FROM deliveries WHERE id = ?", (first_id,)).fetchone()
        assert row["state"] == "uncertain"
    store.close()


def test_gui_request_expires_while_queued_and_later_request_waits_for_pull() -> None:
    class Clock:
        now = 1_800_000_000.0

        def __call__(self) -> float:
            return self.now

    clock = Clock()
    store = Store(":memory:", now=clock)
    settings = Settings(enrollment_token="enroll", services={"forge-queue": "service"})
    with TestClient(create_app(store, settings)) as client:
        binding, auth = register(client, "gui-requests", {"send_modes": ["auto"], "delivery": "on_demand"})
        for i in (1, 2):
            response = client.post(
                "/api/service/forge-queue/requests",
                json={
                    "to": binding,
                    "client_message_id": f"gui-request-{i}",
                    "text": f"request {i}",
                },
                headers={"authorization": "Bearer service"},
            )
            assert response.status_code == 201, response.text
            if i == 1:
                clock.now += REQUEST_ANSWER_WINDOW
        first = client.get(
            "/api/service/forge-queue/requests/gui-request-1", headers={"authorization": "Bearer service"}
        )
        assert first.status_code == 200
        assert first.json()["state"] == "expired"
        assert store.open_deliveries(binding)[1] == 2
        claimed = client.post("/api/adapter/claim", headers=auth, json={"pull": True})
        assert claimed.status_code == 200
        assert claimed.json()["message"]["text"].endswith("request 2")
        assert store.open_deliveries(binding)[1] == 0
    store.close()
