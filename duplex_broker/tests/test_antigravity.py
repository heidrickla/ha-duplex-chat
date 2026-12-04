"""Native provider enrollment preserves the existing ownership and durable-history contract."""

from __future__ import annotations

from contextlib import closing
from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from duplex_broker import store as store_module
from duplex_broker.api import Settings, create_app
from duplex_broker.store import Actor, Store


def snapshot(store: Store) -> dict[str, list[tuple[object, ...]]]:
    with store._read() as db:
        tables = [
            row[0]
            for row in db.execute("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
            if row[0] != "schema_version"
        ]
        return {
            name: [tuple(row) for row in db.execute(f'SELECT * FROM "{name}" ORDER BY rowid')]
            for name in tables
        }


def test_native_antigravity_enrollment_recovery_and_one_controller() -> None:
    with (
        closing(Store(":memory:")) as store,
        TestClient(create_app(store, Settings(enrollment_token="fixture-enrollment"))) as client,
    ):
        headers = {"authorization": "Bearer fixture-enrollment"}
        body = {
            "provider": "antigravity",
            "native_id": "fixture-owned-native-conversation",
            "title": "Antigravity fixture",
            "workspace": "/fixture/workspace",
            "endpoint_ref": "fixture-native-stream",
            "capabilities": {"send_modes": ["auto", "queue"]},
        }
        registered = client.post("/api/adapter/register", headers=headers, json=body)
        assert registered.status_code == 201, registered.text
        record = registered.json()
        assert record["binding"]["provider"] == "antigravity"
        assert record["binding"]["native_id"] == body["native_id"]
        # A provider name never grants a second controller the native session.
        refused = client.post("/api/adapter/register", headers=headers, json=body)
        assert refused.status_code == 409, refused.text
        body["current_token"] = record["token"]
        resumed = client.post("/api/adapter/register", headers=headers, json=body)
        assert resumed.status_code == 201, resumed.text
        assert resumed.json()["binding"]["id"] == record["binding"]["id"]
        recovered = client.post(
            "/api/adapter/recover",
            headers=headers,
            json={"provider": "antigravity", "native_id": body["native_id"]},
        )
        # Recovery is recognized but retains its existing release/ownership requirement.
        assert recovered.status_code == 200, recovered.text
        assert recovered.json()["state"] == "requested"
        assert recovered.json()["notified"] is True
        assert (
            client.post(
                "/api/adapter/claim", headers={"authorization": f"Bearer {resumed.json()['token']}"}
            ).status_code
            == 204
        )
        foreign = client.post("/api/adapter/register", headers=headers, json={**body, "provider": "invented"})
        assert foreign.status_code == 422


def test_schema22_adds_antigravity_without_rewriting_any_history(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "broker.db"
    with monkeypatch.context() as old:
        old.setattr(store_module, "SCHEMA_VERSION", 21)
        with closing(Store(path)) as store:
            binding, _ = store.register_binding(
                "codex", "existing-native", "Existing session", "/fixture", "fixture", {}
            )
            direct = store.open_direct("owner", binding.id)
            store.post_message(Actor.user("owner"), direct.id, "history-fixture", "Preserve this work")
            before = snapshot(store)
    # Step 22 alone: a later step adds columns, which a snapshot would count as rewritten history.
    with monkeypatch.context() as at22:
        at22.setattr(store_module, "SCHEMA_VERSION", 22)
        with closing(Store(path)) as upgraded:
            assert upgraded.schema == 22
            assert snapshot(upgraded) == before
            with upgraded._read() as db:
                assert list(db.execute("PRAGMA foreign_key_check")) == []
            native, _ = upgraded.register_binding(
                "antigravity", "fixture-native", "Antigravity", "/fixture", "fixture", {}
            )
            assert native.provider == "antigravity"
            after = snapshot(upgraded)
        with closing(Store(path)) as repeated:
            assert snapshot(repeated) == after
