from collections.abc import Iterator
from contextlib import closing
from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from duplex_broker import handoffs, resume, tasks
from duplex_broker.api import Settings, create_app
from duplex_broker.store import (
    MAX_MESSAGE_BYTES,
    Actor,
    Binding,
    Conflict,
    Forbidden,
    Invalid,
    Message,
    Provider,
    Store,
)

DAY = 86400
OWNER = Actor.user("owner")


class Clock:
    now: float = 1_000_000

    def __call__(self) -> float:
        return self.now


@pytest.fixture
def clock() -> Clock:
    return Clock()


@pytest.fixture
def store(clock: Clock) -> Iterator[Store]:
    with closing(Store(":memory:", now=clock, binding_idle_hours=1)) as instance:
        yield instance


def register(store: Store, name: str, provider: Provider = "claude") -> tuple[Binding, str]:
    return store.register_binding(
        provider, name, name, "workspace", "local", {"tasks": True, "send_modes": ["auto", "queue"]}
    )


def elect(store: Store, name: str) -> Binding:
    binding, _ = register(store, name)
    assert store.assign_orchestrator_role(OWNER, binding.id).binding_id == binding.id
    return binding


def receive(store: Store, binding: Binding) -> list[Message]:
    messages = []
    while claimed := store.claim_next(binding.id, binding.lease_generation):
        delivery, message = claimed
        store.transition(delivery.id, binding.id, binding.lease_generation, "accepted")
        store.transition(delivery.id, binding.id, binding.lease_generation, "consumed")
        messages.append(message)
    return messages


def counts(store: Store) -> dict[str, int]:
    with store._read() as db:
        return handoffs.counts(db)


def test_requester_and_assignee_work_move_in_place_even_if_the_source_returns(
    store: Store, clock: Clock
) -> None:
    expired, token = register(store, "old")
    peer, _ = register(store, "peer")
    root = tasks.create_task(store, peer, expired.id, "parent request", "parent done", None, "auto")
    child = tasks.create_task(store, expired, peer.id, "child request", "child done", root["id"], "auto")
    question = tasks.ask(store, peer, child["id"], "child question")
    private = store.open_direct(store.owner, expired.id)
    mail = store.post_message(OWNER, private.id, "old-mail", "original owner mail")
    with store._write() as db:
        db.execute("UPDATE session_bindings SET held_at = ? WHERE id = ?", (clock.now, expired.id))

    clock.now += 7 * DAY
    assert not store.binding_expired(store.get_binding(expired.id))
    assert handoffs.sweep(store) == 0
    tasks.get_task(store, peer, root["id"])
    clock.now += 1
    assert store.binding_expired(store.get_binding(expired.id))
    assert handoffs.sweep(store) == 0
    assert counts(store) == {"queued": 3, "transferred": 0, "acknowledged": 0}
    assert store.get_binding(expired.id).held_at is not None
    assert store.claim_next(expired.id, expired.lease_generation) is None

    resumed, _ = store.register_binding(
        expired.provider,
        expired.native_id,
        expired.title,
        expired.workspace,
        expired.endpoint_ref,
        expired.capabilities,
        current_token=token,
    )
    assert resumed.id == expired.id and not store.binding_expired(resumed)
    assert store.claim_next(resumed.id, resumed.lease_generation) is None
    assert store.deliveries_in_states(resumed.id, ("queued", "accepted", "dispatching")) == []
    assert tasks.list_tasks(store, resumed, "both", True) == []
    with pytest.raises(Conflict, match="expiry handoff"):
        tasks.report(store, resumed, root["id"], "done", "old report")
    with pytest.raises(Conflict, match="expiry handoff"):
        tasks.answer(store, resumed, question["id"], "old answer")

    successor = elect(store, "new orchestrator")
    assert handoffs.sweep(store) == 3 and handoffs.sweep(store) == 0
    assert counts(store) == {"queued": 0, "transferred": 3, "acknowledged": 0}
    assert store.cancel_pending(OWNER, private.id) == []
    with pytest.raises(Conflict, match="expiry handoff"):
        store.redirect(OWNER, mail.deliveries[0].id, peer.id, "queued")
    with pytest.raises(Conflict, match="read the assigned expiry handoff"):
        tasks.report(store, successor, root["id"], "done", "unacknowledged report")
    assert {row["id"] for row in tasks.list_tasks(store, successor, "both", True)} == {
        root["id"],
        child["id"],
    }
    inherited = tasks.get_task(store, successor, root["id"])
    assert inherited["assignee"]["id"] == successor.id and inherited["assignment_read_at"] is None
    assert tasks.get_task(store, successor, child["id"])["requester"]["id"] == successor.id

    offers = receive(store, successor)
    assert sum("original owner mail" in offer.text for offer in offers) == 1
    assert len(offers) == 3
    assert counts(store) == {"queued": 0, "transferred": 0, "acknowledged": 3}
    assert tasks.get_task(store, successor, root["id"])["assignment_read_at"] is not None
    assert receive(store, successor) == []
    assert store.deliveries_for(mail.message.id)[0].id == mail.deliveries[0].id
    assert store.deliveries_for(mail.message.id)[0].state == "queued"
    with pytest.raises(Forbidden):
        store.get_conversation(Actor.binding(successor.id), private.id)
    assert store.events_after(OWNER, private.id)[0].payload["text"] == "original owner mail"

    assert tasks.answer(store, successor, question["id"], "successor answer")["state"] == "answered"
    assert (
        tasks.report(store, successor, root["id"], "done", "parent result")["status"]
        == "waiting_for_children"
    )
    assert tasks.report(store, peer, child["id"], "done", "child result")["status"] == "result_available"
    assert tasks.get_task(store, successor, child["id"])["result"] == "child result"
    assert tasks.get_task(store, peer, root["id"])["result"] == "parent result"
    assert len(tasks.owner_tasks(store, False)) == 2


def test_unfinished_work_reaches_a_second_orchestrator_and_read_mail_stays_delivered(
    store: Store, clock: Clock
) -> None:
    old, _ = register(store, "old")
    peer, _ = register(store, "peer")
    task = tasks.create_task(store, old, peer.id, "keep working", "finish", None, "auto")
    private = store.open_direct(store.owner, old.id)
    store.post_message(OWNER, private.id, "mail", "read once")
    clock.now += 7 * DAY
    tasks.get_task(store, peer, task["id"])
    clock.now += 1
    first = elect(store, "first role holder")
    assert handoffs.sweep(store) == 2
    assert len(receive(store, first)) == 2

    clock.now += 7 * DAY - 1
    tasks.get_task(store, peer, task["id"])
    clock.now += 2
    assert store.orchestrator_role().state == "inactive"
    assert handoffs.sweep(store) == 0
    assert counts(store) == {"queued": 1, "transferred": 0, "acknowledged": 1}
    second = elect(store, "second role holder")
    assert handoffs.sweep(store) == 1 and handoffs.sweep(store) == 0
    offers = receive(store, second)
    assert len(offers) == 1 and "keep working" in offers[0].text and "read once" not in offers[0].text
    assert tasks.get_task(store, second, task["id"])["requester"]["id"] == second.id
    with pytest.raises(Forbidden):
        tasks.cancel(store, Actor.binding(first.id), task["id"], "stale owner")
    assert len(tasks.owner_tasks(store, False)) == 1


def test_service_answer_keeps_original_request_and_private_conversation(store: Store, clock: Clock) -> None:
    old, _ = register(store, "old request receiver")
    clock.now += 7 * DAY
    requested, _ = store.post_request("jobs", old.id, "key", "service work in progress")
    later, _ = store.post_request("jobs", old.id, "later", "time constrained service work")
    claim = store.claim_next(old.id, old.lease_generation)
    assert claim is not None and claim[0].id == requested["delivery"]["id"]
    store.transition(claim[0].id, old.id, old.lease_generation, "accepted")

    clock.now += 1
    orchestrator = elect(store, "service orchestrator")
    assert handoffs.sweep(store) == 2
    offers = receive(store, orchestrator)
    open_offer = next(offer for offer in offers if "service work in progress" in offer.text)
    time_offer = next(offer for offer in offers if "time constrained service work" in offer.text)
    assert "Reconcile any actions already started" in open_offer.text
    opening = requested["conversation_id"]
    with pytest.raises(Forbidden):
        store.get_conversation(Actor.binding(orchestrator.id), opening)
    with pytest.raises(Conflict):
        store.post_message(
            Actor.binding(old.id), opening, "old-answer", "old answer", parent_id=requested["message_id"]
        )
    actor = Actor.binding(orchestrator.id)
    for expected in (True, False):
        response = store.post_message(
            actor, open_offer.conversation_id, "new-answer", "completed", parent_id=open_offer.id
        )
        assert response.created == expected
    result = store.request("jobs", "key")
    assert result["answer"]["text"] == "completed"
    assert (result["message_id"], result["conversation_id"], result["answer_by"]) == (
        requested["message_id"],
        opening,
        requested["answer_by"],
    )
    assert result["state"] == "answered"
    assert store.post_request("jobs", orchestrator.id, "key", "service work in progress") == (result, False)
    assert store.message_record(OWNER, result["answer"]["message_id"]).message.actor == actor

    clock.now += DAY
    store.expire_requests()
    assert store.request("jobs", "later")["state"] == "expired"
    assert store.request("jobs", "later")["answer_by"] == later["answer_by"]
    with pytest.raises(Invalid, match="closed"):
        store.post_message(actor, time_offer.conversation_id, "late-answer", "late", parent_id=time_offer.id)
    assert store.request("jobs", "later")["answer"] is None


def test_armed_resume_waits_for_a_live_role_and_service_notices_stay_in_history(
    store: Store, clock: Clock
) -> None:
    old, _ = register(store, "old codex", provider="codex")
    scheduled, _ = resume.record_limit(
        store, old, "run", "codex-rollout", "limit", clock.now, clock.now + 8 * DAY
    )
    store.post_notice("jobs", old.id, "notice", "unread status data")
    clock.now += 6 * DAY
    role = elect(store, "idle role holder")
    clock.now += 2 * DAY
    assert store.orchestrator_role().state == "inactive"
    assert handoffs.sweep(store) == 0 and resume.sweep(store) == 0
    assert counts(store)["queued"] == 1
    assert resume.list_resumes(store)[0]["state"] == "armed"
    with pytest.raises(Conflict, match="expiry handoff"):
        resume.skip(store, old, scheduled["id"], "late original report")
    store.heartbeat(role.id)
    assert handoffs.sweep(store) == 1
    [offer] = receive(store, role)
    assert offer.mode == "queue"
    assert "unread status data" not in offer.text and "codex-rollout" in offer.text
    assert store.notice_senders(old.id)[0]["notices"] == 1


def test_status_and_inbox_expose_automatic_handoff_under_existing_auth(store: Store, clock: Clock) -> None:
    old, _ = register(store, "old")
    dm = store.open_direct(store.owner, old.id)
    store.post_message(OWNER, dm.id, "mine", "automatic transfer")
    clock.now += 7 * DAY + 1
    target, token = register(store, "role")
    store.assign_orchestrator_role(OWNER, target.id)
    settings = Settings(pairing_code="pair", collaboration_sweep=0.01, stream_ping=0.01)
    with TestClient(create_app(store, settings)) as client:
        assert client.post("/api/pair", json={"code": "pair"}).status_code == 200
        headers = {"authorization": "Bearer " + token}
        with client.websocket_connect("/api/adapter/stream", headers=headers) as ws:
            assert ws.receive_json()["type"] == "ready"
            for _ in range(30):
                ws.receive_json()
                if client.get("/api/status").json()["session_handoffs"]["transferred"] == 1:
                    break
        status = client.get("/api/status").json()
        assert status["session_handoffs"] == {"queued": 0, "transferred": 1, "acknowledged": 0}
        expired = {r["id"]: r["expired"] for r in status["sessions"]}
        assert expired[old.id] is True and expired[target.id] is False
        claim = client.post("/api/adapter/claim", headers=headers).json()
        assert "automatic transfer" in claim["message"]["text"]
        delivery = claim["delivery"]["id"]
        for state in ("accepted", "consumed"):
            response = client.post(
                f"/api/adapter/deliveries/{delivery}/state", headers=headers, json={"state": state}
            )
            assert response.status_code == 200
        assert client.get("/api/status").json()["session_handoffs"]["acknowledged"] == 1


def test_queued_handoff_and_role_change_survive_broker_restart(tmp_path: Path, clock: Clock) -> None:
    path = tmp_path / "handoff.db"
    with closing(Store(path, now=clock)) as first:
        old, _ = register(first, "old")
        dm = first.open_direct(first.owner, old.id)
        original = first.post_message(OWNER, dm.id, "mine", "recover this work")
        clock.now += 7 * DAY + 1
        assert handoffs.sweep(first) == 0
        assert counts(first)["queued"] == 1

    with closing(Store(path, now=clock)) as second:
        first_holder = elect(second, "first role holder")
        assert handoffs.sweep(second) == 1
        claimed = second.claim_next(first_holder.id, first_holder.lease_generation)
        assert claimed is not None
        delivery, message = claimed
        second.transition(delivery.id, first_holder.id, first_holder.lease_generation, "accepted")
        replacement = elect(second, "second role holder")
        assert handoffs.sweep(second) == 1 and handoffs.sweep(second) == 0
        assert second.deliveries_for(message.id)[0].state == "uncertain"
        with pytest.raises(Invalid, match="uncertain"):
            second.transition(delivery.id, first_holder.id, first_holder.lease_generation, "consumed")
        [replacement_offer] = receive(second, replacement)
        assert (
            second.envelope(replacement_offer)["notice"]["handoff_id"]
            == (second.envelope(message)["notice"]["handoff_id"])
        )

    with closing(Store(path, now=clock)) as reopened:
        assert handoffs.sweep(reopened) == 0
        assert counts(reopened) == {"queued": 0, "transferred": 0, "acknowledged": 1}
        assert receive(reopened, replacement) == []
        assert reopened.deliveries_for(original.message.id)[0].id == original.deliveries[0].id


@pytest.mark.parametrize("both_expire", [False, True])
def test_the_orchestrator_can_finish_a_task_when_it_owns_both_sides(
    store: Store, clock: Clock, both_expire: bool
) -> None:
    old, _ = register(store, "assignee")
    requester, _ = register(store, "requester")
    task = tasks.create_task(store, requester, old.id, "work", "done", None, "auto")
    clock.now += 7 * DAY
    if not both_expire:
        tasks.get_task(store, requester, task["id"])
    clock.now += 1
    if both_expire:
        successor = elect(store, "new task owner")
    else:
        successor = requester
        store.assign_orchestrator_role(OWNER, successor.id)
    assert handoffs.sweep(store) == (2 if both_expire else 1)
    assert len(receive(store, successor)) == (2 if both_expire else 1)
    report = tasks.report(store, successor, task["id"], "done", "finished")
    assert report["assignee"]["id"] == report["requester"]["id"] == successor.id
    assert tasks.get_task(store, successor, task["id"])["result"] == "finished"
    assert receive(store, successor) == []
    assert len(tasks.owner_tasks(store, False)) == 1


def test_maximum_size_context_remains_readable_without_delivering_partial_actions(
    store: Store, clock: Clock
) -> None:
    old, _ = register(store, "old")
    peer, _ = register(store, "peer")
    task_text = "\U00010348" * 20_000
    task = tasks.create_task(store, peer, old.id, task_text, "\U00010348" * 2_000, None, "auto")
    original = "\U00010348" * (MAX_MESSAGE_BYTES // 4)
    dm = store.open_direct(store.owner, old.id)
    store.post_message(OWNER, dm.id, "long", original)
    store.post_message(OWNER, dm.id, "short", "small source item")
    clock.now += 7 * DAY
    tasks.get_task(store, peer, task["id"])
    clock.now += 1
    successor = elect(store, "orchestrator")
    assert handoffs.sweep(store) == 3
    offers = receive(store, successor)
    assert len(offers) == 3
    assert any("small source item" in offer.text for offer in offers)
    assert all(len(offer.text.encode()) <= MAX_MESSAGE_BYTES for offer in offers)
    conversation = offers[0].conversation_id
    fragments = [
        e.payload["text"]
        for e in store.events_after(Actor.binding(successor.id), conversation)
        if e.type == "message.accepted"
        and (e.payload.get("notice") or {}).get("kind") == handoffs.CONTEXT_NOTICE
    ]
    assert fragments and all(len(fragment.encode()) <= MAX_MESSAGE_BYTES for fragment in fragments)
    assert original in "".join(fragment.split("\n", 1)[1] for fragment in fragments)
    assert tasks.get_task(store, successor, task["id"])["task"] == task_text


def test_retired_requesters_pass_only_unread_results_to_the_orchestrator(store: Store, clock: Clock) -> None:
    retired, _ = register(store, "retired requester")
    assignee, _ = register(store, "future orchestrator")
    task = tasks.create_task(store, retired, assignee.id, "recorded work", "done", None, "auto")
    assert len(receive(store, assignee)) == 1
    tasks.report(store, assignee, task["id"], "done", "recorded result")
    store.post_notice("jobs", retired.id, "old notice", "passive historical notice")
    direct = store.open_direct(store.owner, retired.id)
    store.post_message(OWNER, direct.id, "old mail", "historical retired delivery")
    store.retire_binding(OWNER, retired.id)
    clock.now += 7 * DAY
    tasks.get_task(store, assignee, task["id"])
    store.assign_orchestrator_role(OWNER, assignee.id)
    assert handoffs.sweep(store) == 0
    clock.now += 1
    assert handoffs.sweep(store) == 1 and handoffs.sweep(store) == 0
    [offer] = receive(store, assignee)
    assert "recorded result" in offer.text and "historical" not in offer.text
    accepted = tasks.get_task(store, assignee, task["id"])
    assert accepted["requester"]["id"] == accepted["assignee"]["id"] == assignee.id
    assert accepted["delivered_at"] is not None and accepted["result"] == "recorded result"
    assert store.notice_senders(retired.id)[0]["unread"] == 1


def test_offer_batch_waits_for_receipt_before_sending_remaining_work(store: Store, clock: Clock) -> None:
    source, _ = register(store, "old")
    direct = store.open_direct(store.owner, source.id)
    for index in range(handoffs.OFFER_BATCH + 1):
        store.post_message(OWNER, direct.id, f"work-{index}", f"work {index}")
    clock.now += 7 * DAY + 1
    successor = elect(store, "orchestrator")
    assert handoffs.sweep(store) == handoffs.OFFER_BATCH
    assert counts(store)["queued"] == 1 and handoffs.sweep(store) == 0
    assert len(receive(store, successor)) == handoffs.OFFER_BATCH
    assert handoffs.sweep(store) == 1 and len(receive(store, successor)) == 1


def test_a_session_returning_before_the_sweep_leaves_its_old_work_in_custody(
    store: Store, clock: Clock
) -> None:
    source, token = register(store, "old")
    direct = store.open_direct(store.owner, source.id)
    store.post_message(OWNER, direct.id, "work", "work left at expiry")
    clock.now += 7 * DAY + 1
    resumed, _ = store.register_binding(
        source.provider,
        source.native_id,
        source.title,
        source.workspace,
        source.endpoint_ref,
        source.capabilities,
        current_token=token,
    )
    assert not store.binding_expired(resumed)
    assert counts(store)["queued"] == 1
    assert store.claim_next(resumed.id, resumed.lease_generation) is None


def test_an_orchestrator_turn_reading_keeps_an_inherited_approval_wait(store: Store, clock: Clock) -> None:
    old, token = register(store, "waiting worker")
    requester, _ = register(store, "requester")
    task = tasks.create_task(store, requester, old.id, "wait for approval", "approved", None, "auto")
    tasks.report_turn(store, old, "waiting", "approval", 1)
    [question] = tasks.get_task(store, requester, task["id"])["questions"]
    assert question["kind"] == "observed"
    clock.now += 7 * DAY
    tasks.get_task(store, requester, task["id"])
    clock.now += 1
    resumed, _ = store.register_binding(
        old.provider,
        old.native_id,
        old.title,
        old.workspace,
        old.endpoint_ref,
        old.capabilities,
        current_token=token,
    )
    tasks.sync_observed(store, resumed.id)
    assert tasks.get_task(store, requester, task["id"])["questions"] == [question]
    successor = elect(store, "orchestrator")
    assert handoffs.sweep(store) == 1 and len(receive(store, successor)) == 1
    tasks.report_turn(store, successor, "idle", None, 1)
    assert tasks.get_task(store, successor, task["id"])["questions"] == [question]


def test_idle_role_keeps_accepted_offer_until_receipt(store: Store, clock: Clock) -> None:
    old, _ = register(store, "old")
    dm = store.open_direct(store.owner, old.id)
    store.post_message(OWNER, dm.id, "mail", "pending")
    clock.now += 7 * DAY + 1
    target = elect(store, "target")
    assert handoffs.sweep(store) == 1
    claim = store.claim_next(target.id, target.lease_generation)
    assert claim is not None
    delivery, offer = claim
    store.transition(delivery.id, target.id, target.lease_generation, "accepted")
    clock.now += 3601
    assert store.orchestrator_role().state == "inactive"
    assert handoffs.sweep(store) == 0
    assert store.deliveries_for(offer.id)[0].state == "accepted"
    store.heartbeat(target.id)
    assert handoffs.sweep(store) == 0
    store.transition(delivery.id, target.id, target.lease_generation, "consumed")
    assert counts(store)["acknowledged"] == 1


def test_cancelled_offers_free_capacity_and_wait_for_another_orchestrator(store: Store, clock: Clock) -> None:
    old, _ = register(store, "old")
    dm = store.open_direct(store.owner, old.id)
    for index in range(handoffs.OFFER_BATCH + 1):
        store.post_message(OWNER, dm.id, f"work-{index}", f"work {index}")
    clock.now += 7 * DAY + 1
    first = elect(store, "first")
    assert handoffs.sweep(store) == handoffs.OFFER_BATCH
    offers = store.open_direct(store.owner, first.id)
    assert len(store.cancel_pending(OWNER, offers.id)) == handoffs.OFFER_BATCH
    assert handoffs.sweep(store) == 1 and len(receive(store, first)) == 1
    assert handoffs.sweep(store) == 0
    assert counts(store)["queued"] == handoffs.OFFER_BATCH
    second = elect(store, "second")
    assert handoffs.sweep(store) == handoffs.OFFER_BATCH
    assert len(receive(store, second)) == handoffs.OFFER_BATCH
    assert handoffs.sweep(store) == 0


def test_returning_requester_owns_new_work_after_expiry(store: Store, clock: Clock) -> None:
    requester, _ = register(store, "returning")
    clock.now += 7 * DAY + 1
    worker, _ = register(store, "worker")
    elect(store, "target")
    task = tasks.create_task(store, requester, worker.id, "new work", "done", None, "auto")
    assert not store.binding_expired(store.get_binding(requester.id))
    assert handoffs.sweep(store) == 0
    assert tasks.get_task(store, requester, task["id"])["requester"]["id"] == requester.id


def test_a_delegation_key_never_reveals_or_recreates_a_transferred_task(store: Store, clock: Clock) -> None:
    _, requester_token = register(store, "requester")
    worker, _ = register(store, "worker")
    endpoint = "/api/adapter/tasks/keyed"
    headers = {"authorization": f"Bearer {requester_token}"}
    request = {"to": worker.id, "task": "work", "done_when": "done", "idempotency_key": "carry"}
    with TestClient(create_app(store, Settings())) as client:
        created = client.post(endpoint, json=request, headers=headers)
        assert created.status_code == 201
        tid = created.json()["id"]
        clock.now += 6 * DAY
        tasks.get_task(store, worker, tid)
        clock.now += DAY + 1
        assert client.post(endpoint, json=request, headers=headers).status_code == 409
        target = elect(store, "target")
        handoffs.sweep(store)
        assert len(receive(store, target)) >= 1
        assert tasks.get_task(store, target, tid)["requester"]["id"] == target.id
        tasks.report(store, store.get_binding(worker.id), tid, "done", "successor's result")
        replay = client.post(endpoint, json=request, headers=headers)
        assert replay.status_code == 403 and "successor's result" not in replay.text
        assert len(tasks.owner_tasks(store, False)) == 1


def test_late_result_follows_the_current_offer_only(store: Store, clock: Clock) -> None:
    requester, _ = register(store, "requester")
    worker, _ = register(store, "worker")
    task = tasks.create_task(store, requester, worker.id, "work", "done", None, "auto")
    receive(store, worker)
    clock.now += 7 * DAY
    tasks.get_task(store, worker, task["id"])
    clock.now += 1
    first = elect(store, "first")
    assert handoffs.sweep(store) == 1
    tasks.report(store, worker, task["id"], "done", "late result")
    second = elect(store, "second")
    assert handoffs.sweep(store) == 1
    [offer] = receive(store, second)
    assert "late result" in offer.text and receive(store, first) == []
    assert tasks.get_task(store, second, task["id"])["delivered_at"] is not None


def test_multiple_transfers_keep_history_without_former_owners_open_work(store: Store, clock: Clock) -> None:
    requester, _ = register(store, "requester")
    worker, _ = register(store, "worker")
    task = tasks.create_task(store, requester, worker.id, "work", "done", None, "auto")
    receive(store, worker)
    previous = [requester]
    for name in ("first", "second"):
        clock.now += 4 * DAY
        tasks.get_task(store, worker, task["id"])
        clock.now += 3 * DAY + 1
        tasks.get_task(store, worker, task["id"])
        new = elect(store, name)
        assert handoffs.sweep(store) == 1 and len(receive(store, new)) == 1
        for former in previous:
            assert tasks.get_task(store, former, task["id"])["requester"]["id"] == new.id
            history = tasks.list_tasks(store, former, "requester", False)
            assert [row["id"] for row in history] == [task["id"]]
            assert tasks.list_tasks(store, former, "assignee", False) == []
            assert tasks.list_tasks(store, former, "both", True) == []
        previous.append(new)


def test_read_result_reminder_cannot_create_new_work(store: Store, clock: Clock) -> None:
    requester, _ = register(store, "requester")
    worker, _ = register(store, "worker")
    task = tasks.create_task(store, requester, worker.id, "work", "done", None, "auto")
    receive(store, worker)
    tasks.report(store, worker, task["id"], "done", "already read")
    assert tasks.get_task(store, requester, task["id"])["delivered_at"] is not None
    clock.now += 7 * DAY + 1
    elect(store, "target")
    assert handoffs.sweep(store) == 0 and counts(store)["queued"] == 0


def test_archiving_group_cancels_unoffered_mail_in_custody(store: Store, clock: Clock) -> None:
    source, _ = register(store, "source")
    group = store.create_group(store.owner, "group")
    store.add_member(OWNER, group.id, source.id)
    store.post_message(OWNER, group.id, "queued", "pending", [source.id])
    clock.now += 7 * DAY + 1
    assert handoffs.sweep(store) == 0 and counts(store)["queued"] == 1
    store.set_archived(OWNER, group.id, True)
    elect(store, "target")
    assert handoffs.sweep(store) == 0 and counts(store)["queued"] == 0


@pytest.mark.parametrize("legacy", [False, True], ids=["new-offer", "undelivered-v25"])
def test_task_handoff_reaches_busy_role_without_rewriting_ordinary_queue_mail(
    tmp_path: Path, clock: Clock, monkeypatch: pytest.MonkeyPatch, legacy: bool
) -> None:
    from duplex_broker import store as store_module

    path = tmp_path / "broker.db"
    with monkeypatch.context() as patch:
        if legacy:
            patch.setattr(store_module, "SCHEMA_VERSION", 25)
        with closing(Store(path, now=clock)) as before:
            old, _ = register(before, "requester")
            worker, _ = register(before, "worker")
            task = tasks.create_task(before, old, worker.id, "work", "done", None, "auto")
            receive(before, worker)
            tasks.report(before, worker, task["id"], "done", "unread result")
            clock.now += 7 * DAY + 1
            target = elect(before, "orchestrator")
            tasks.report_turn(before, target, "busy", None, 1)
            assert handoffs.sweep(before) == 1
            if legacy:
                with before._write() as db:
                    db.execute(
                        "UPDATE messages SET mode = 'queue' "
                        "WHERE id IN (SELECT offer_id FROM session_handoffs)"
                    )
            dm = before.open_direct(before.owner, target.id)
            before.post_message(OWNER, dm.id, "explicit", "next turn", mode="queue")

    with closing(Store(path, now=clock)) as current:
        assert current.get_binding(target.id).turn_state == "busy"
        [offer] = receive(current, target)
        assert offer.mode == "auto" and "unread result" in offer.text
        assert tasks.get_task(current, target, task["id"])["delivered_at"] is not None
        tasks.report_turn(current, target, "idle", None, 2)
        [deferred] = receive(current, target)
        assert deferred.mode == "queue" and deferred.text == "next turn"
        assert handoffs.sweep(current) == 0 and receive(current, target) == []
