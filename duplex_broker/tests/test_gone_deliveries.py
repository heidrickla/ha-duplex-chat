"""Non-session endpoints use the delivery window. Native work survives until custody."""

import time
from collections.abc import Iterator
from contextlib import closing

import pytest
from fastapi.testclient import TestClient

from duplex_broker import handoffs, tasks
from duplex_broker.__main__ import open_store, settings_from_env
from duplex_broker.api import Settings, create_app
from duplex_broker.connector import Connector
from duplex_broker.store import Actor, Binding, Provider, Store

HOUR = 3600
WINDOW = 24 * HOUR


class Clock:
    now = 1_000_000.0

    def __call__(self) -> float:
        return self.now


@pytest.fixture
def clock() -> Clock:
    return Clock()


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    with closing(Store(":memory:", now=clock, binding_idle_hours=6, delivery_gone_hours=24)) as store:
        yield store


def register(store: Store, title: str, provider: Provider = "claude") -> Binding:
    binding, _ = store.register_binding(
        provider,
        title,
        title,
        "work",
        "local",
        {"send_modes": ["auto", "queue"], "tasks": True},
        adapter={"version": "1.0.0"},
    )
    return binding


def group_with(store: Store, *members: Binding) -> str:
    owner = Actor.user(store.owner)
    group = store.create_group(owner.id, "Group", "user_directed")
    for member in members:
        store.add_member(owner, group.id, member.id)
    return group.id


def state_of(store: Store, delivery_id: str) -> tuple[str, str | None]:
    with store._read() as db:
        row = db.execute("SELECT state, reason FROM deliveries WHERE id = ?", (delivery_id,)).fetchone()
    return row["state"], row["reason"]


def open_ids(store: Store) -> list[str]:
    return [o["delivery_id"] for o in store.status(0)["open"]]


def owner_post(store: Store, group: str, to: Binding, text: str = "hello") -> str:
    posted = store.post_message(Actor.user(store.owner), group, text, text, [to.id])
    return posted.deliveries[0].id


def test_a_queued_delivery_to_a_gone_session_ends_failed_and_leaves_the_open_list(
    store: Store, clock: Clock
) -> None:
    gone = register(store, "gone", provider="model")
    delivery = owner_post(store, group_with(store, gone), gone)
    clock.now += WINDOW - 1
    assert store.close_gone_deliveries() == 0 and open_ids(store) == [delivery]
    clock.now += 1
    assert store.close_gone_deliveries() == 1
    state, reason = state_of(store, delivery)
    assert state == "failed"
    assert reason is not None and reason.startswith("the session has not been seen for 24 hours")
    assert open_ids(store) == []


def test_a_delivery_in_flight_to_a_gone_session_ends_uncertain(store: Store, clock: Clock) -> None:
    gone = register(store, "gone", provider="model")
    delivery = owner_post(store, group_with(store, gone), gone)
    claimed = store.claim_next(gone.id, gone.lease_generation)
    assert claimed is not None and claimed[0].id == delivery
    clock.now += WINDOW
    assert store.close_gone_deliveries() == 1
    assert state_of(store, delivery)[0] == "uncertain"


def test_a_session_seen_within_the_window_keeps_its_delivery(store: Store, clock: Clock) -> None:
    alive = register(store, "alive")
    delivery = owner_post(store, group_with(store, alive), alive)
    clock.now += WINDOW - 7 * HOUR
    store.heartbeat(alive.id)
    clock.now += 7 * HOUR
    assert store.list_bindings(state="idle") == [store.get_binding(alive.id)]
    assert store.close_gone_deliveries() == 0
    assert state_of(store, delivery)[0] == "queued"


def test_a_new_message_to_a_long_gone_session_gets_the_whole_window(store: Store, clock: Clock) -> None:
    sleeper = register(store, "sleeper", provider="model")
    older = register(store, "older", provider="chatgpt")
    group = group_with(store, sleeper, older)
    clock.now += 6 * WINDOW
    old = owner_post(store, group, older, "old")
    clock.now += WINDOW
    delivery = owner_post(store, group, sleeper)
    clock.now += WINDOW - 1
    assert store.close_gone_deliveries() == 1  # the older one, which has waited its whole window
    assert state_of(store, old)[0] == "failed" and state_of(store, delivery)[0] == "queued"
    clock.now += 1
    assert store.close_gone_deliveries() == 1


def test_the_connector_with_a_live_subscription_is_not_gone(store: Store, clock: Clock) -> None:
    connector = Connector(
        store, "https://connector.example", store.owner, lambda *_: None, lambda _: None, lambda _: {}
    )
    chatgpt = connector.binding()
    delivery = owner_post(store, group_with(store, chatgpt), chatgpt)
    clock.now += WINDOW
    with store._write() as db:
        db.execute(
            "INSERT INTO connector_subscriptions"
            " (id, name, arguments, url, secret, refresh_before, created_at)"
            " VALUES ('sub', 'events', '{}', 'https://example.com', 'test', ?, ?)",
            (clock.now + HOUR, clock.now),
        )
    assert store.close_gone_deliveries() == 0
    assert state_of(store, delivery)[0] == "queued"


def test_native_work_survives_the_delivery_window_and_expires_exactly_once(
    store: Store, clock: Clock
) -> None:
    sender = register(store, "sender")
    gone = register(store, "gone")
    group = group_with(store, sender, gone)
    posted = store.post_message(Actor.binding(sender.id), group, "ask", "are you there", [gone.id])
    task = tasks.create_task(store, sender, gone.id, "do it", "done", None, "auto")
    clock.now += WINDOW
    assert store.close_gone_deliveries() == 0
    assert state_of(store, posted.deliveries[0].id)[0] == "queued"
    assert tasks.get_task(store, sender, task["id"])["status"] == "working"
    clock.now += 6 * WINDOW
    receiver = register(store, "receiver")
    store.assign_orchestrator_role(Actor.user(store.owner), receiver.id)
    assert store.close_gone_deliveries() == handoffs.sweep(store) == 0
    clock.now += 1
    assert handoffs.sweep(store) == 2
    assert store.close_gone_deliveries() == handoffs.sweep(store) == 0
    assert tasks.get_task(store, sender, task["id"])["assignee"]["id"] == receiver.id


def test_a_sender_still_hears_about_a_gone_endpoint(store: Store, clock: Clock) -> None:
    sender = register(store, "sender")
    endpoint = register(store, "gone", provider="chatgpt")
    group = group_with(store, sender, endpoint)
    posted = store.post_message(Actor.binding(sender.id), group, "ask", "are you there", [endpoint.id])
    clock.now += WINDOW
    store.heartbeat(sender.id)
    assert store.close_gone_deliveries() == 1
    assert state_of(store, posted.deliveries[0].id)[0] == "failed"
    with store._read() as db:
        told = db.execute(
            "SELECT m.text FROM messages m JOIN deliveries d ON d.message_id = m.id"
            " WHERE d.binding_id = ? AND m.text LIKE 'Delivery of your message%'",
            (sender.id,),
        ).fetchall()
    assert any("has not been seen for 24 hours" in row["text"] for row in told)


def test_delivery_gone_hours_is_configurable(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("DUPLEX_DELIVERY_GONE_HOURS", raising=False)
    assert settings_from_env().delivery_gone_hours == 24
    monkeypatch.setenv("DUPLEX_DELIVERY_GONE_HOURS", "3")
    assert settings_from_env().delivery_gone_hours == 3
    monkeypatch.setenv("DUPLEX_DELIVERY_GONE_HOURS", "0")
    with pytest.raises(SystemExit):
        settings_from_env()


def test_the_broker_store_takes_the_window_from_the_options(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("DUPLEX_DELIVERY_GONE_HOURS", "3")
    with closing(open_store(":memory:", settings_from_env())) as opened:
        assert opened._delivery_gone_seconds == 3 * HOUR


def test_the_app_sweep_closes_deliveries_to_gone_sessions(store: Store, clock: Clock) -> None:
    gone = register(store, "gone", provider="model")
    delivery = owner_post(store, group_with(store, gone), gone)
    clock.now += WINDOW
    settings = Settings(pairing_code="pair", collaboration_sweep=0.01)
    with TestClient(create_app(store, settings)):
        deadline = time.monotonic() + 5
        while state_of(store, delivery)[0] == "queued" and time.monotonic() < deadline:
            time.sleep(0.02)
    assert state_of(store, delivery)[0] == "failed"
