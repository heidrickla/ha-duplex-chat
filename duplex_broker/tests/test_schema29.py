"""Schema 29 enrolls Grok, Gemini CLI, Cursor, Pi and Devin sessions through the shared provider registry:
the provider CHECK on session_bindings is widened in place (WIDEN) from the frozen schema-22 list, every
binding, conversation and delivery is kept, and the pull providers may register `on_demand`."""

from __future__ import annotations

from collections.abc import Iterator
from contextlib import closing
from pathlib import Path
from typing import Any, get_args

import pytest
from fastapi.testclient import TestClient

from duplex_broker import store as store_module
from duplex_broker.api import Settings, create_app
from duplex_broker.providers import ADAPTER_PROVIDERS, PROVIDER_SQL, PULL_PROVIDERS, Provider
from duplex_broker.store import Actor, Invalid, Store

OLD = ("claude", "codex", "opencode", "antigravity", "mock")
NEW = ("grok", "gemini", "cursor", "pi", "devin")
ENROLL = "enroll-me"
# What PROVIDER_SQL evaluated to before schema 29.
V22 = "('claude', 'codex', 'opencode', 'antigravity', 'mock', 'model', 'broker', 'chatgpt')"


def provider(name: str) -> Any:
    return name


def test_the_schema_22_list_is_frozen_and_the_registry_is_widened() -> None:
    assert store_module.V22_PROVIDERS == V22
    assert store_module.WIDEN[22] == (store_module.V14_PROVIDERS, V22)
    assert store_module.WIDEN[29] == (V22, PROVIDER_SQL)
    assert all(repr(n) in PROVIDER_SQL for n in (*OLD, *NEW, "model", "broker", "chatgpt"))
    assert store_module.SCHEMA_VERSION == 31
    assert {27, 28, 29, 30, 31} <= set(store_module.MIGRATIONS)
    assert set(NEW) <= set(ADAPTER_PROVIDERS) and set(NEW) <= set(get_args(Provider))
    assert {"antigravity", *NEW} == PULL_PROVIDERS
    assert {"claude", "codex"} == store_module.ORCHESTRATOR_PROVIDERS


def test_a_schema_26_database_migrates_keeps_its_rows_and_takes_each_new_provider(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "schema26.db"
    ids: dict[str, str] = {}
    with monkeypatch.context() as old:
        old.setattr(store_module, "SCHEMA_VERSION", 26)
        with closing(Store(path, owner="owner")) as store:
            assert store.schema == 26
            for name in OLD:
                binding, _ = store.register_binding(provider(name), f"n-{name}", f"old {name}", "/w", "e", {})
                ids[name] = binding.id
                direct = store.open_direct("owner", binding.id)
                store.post_message(Actor.user("owner"), direct.id, f"m-{name}", f"history {name}")
            with store._read() as db:
                assert (
                    "'grok'"
                    not in db.execute(
                        "SELECT sql FROM sqlite_master WHERE name = 'session_bindings'"
                    ).fetchone()[0]
                )
            with pytest.raises(Exception, match=r"CHECK|provider|constraint"):
                store.register_binding(provider("grok"), "n-grok", "grok", "/w", "e", {})
    with closing(Store(path, owner="owner")) as upgraded:
        assert upgraded.schema == store_module.SCHEMA_VERSION
        with upgraded._read() as db:
            rows = {r["provider"]: r["id"] for r in db.execute("SELECT id, provider FROM session_bindings")}
            assert rows == ids
            assert db.execute("SELECT COUNT(*) FROM messages WHERE text LIKE 'history %'").fetchone()[
                0
            ] == len(OLD)
            assert list(db.execute("PRAGMA foreign_key_check")) == []
            assert db.execute("PRAGMA integrity_check").fetchone()[0] == "ok"
        for name in NEW:
            binding, _ = upgraded.register_binding(provider(name), f"n-{name}", f"new {name}", "/w", "e", {})
            assert binding.provider == name


def test_a_fresh_database_takes_each_new_provider() -> None:
    with closing(Store(":memory:")) as store:
        assert store.schema == store_module.SCHEMA_VERSION
        for name in NEW:
            binding, _ = store.register_binding(provider(name), f"n-{name}", f"new {name}", "/w", "e", {})
            assert binding.provider == name


@pytest.mark.parametrize("name", sorted(PULL_PROVIDERS))
def test_a_pull_provider_registers_on_demand(name: str) -> None:
    with closing(Store(":memory:")) as store:
        binding, _ = store.register_binding(
            provider(name), "n", "t", "/w", "e", {"delivery": "on_demand", "send_modes": ["auto"]}
        )
        assert binding.on_demand


@pytest.mark.parametrize("name", ["claude", "codex", "opencode"])
def test_a_wake_provider_refuses_on_demand(name: str) -> None:
    with closing(Store(":memory:")) as store, pytest.raises(Invalid, match="on_demand for a pull runtime"):
        store.register_binding(provider(name), "n", "t", "/w", "e", {"delivery": "on_demand"})


@pytest.fixture
def client() -> Iterator[TestClient]:
    store = Store(":memory:")
    with TestClient(create_app(store, Settings(pairing_code="pair-me", enrollment_token=ENROLL))) as c:
        yield c
    store.close()


def test_a_grok_registration_through_the_api_records_the_declared_client(client: TestClient) -> None:
    r = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}", "estate-client": "grok"},
        json={
            "provider": "grok",
            "native_id": "grok-1",
            "title": "grok one",
            "workspace": "/w",
            "endpoint_ref": "e",
            "capabilities": {"delivery": "on_demand", "send_modes": ["auto"]},
        },
    )
    assert r.status_code == 201, r.text
    auth = {"authorization": f"Bearer {r.json()['token']}"}
    binding = client.get("/api/adapter/binding", headers=auth).json()
    assert binding["declared"] == {"client": "grok", "orch": None}
    csrf = {"x-csrf-token": client.post("/api/pair", json={"code": "pair-me"}).json()["csrf"]}
    group = client.post("/api/conversations", json={"title": "g"}, headers=csrf).json()["id"]
    client.post(
        f"/api/conversations/{group}/members", json={"binding_id": r.json()["binding"]["id"]}, headers=csrf
    )
    members = client.get(f"/api/adapter/conversations/{group}", headers=auth).json()["members"]
    shown = {m["id"]: m for m in members}[r.json()["binding"]["id"]]
    assert shown["declared"] == {"client": "grok", "orch": None}
    assert shown["provider"] == "grok"
