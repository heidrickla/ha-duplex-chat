"""The three clients against a real local broker process (conftest.broker)."""

from __future__ import annotations

import asyncio
import uuid
from typing import Any

import pytest

from duplex_sdk import (
    AgentClient,
    ConflictError,
    ForbiddenError,
    InvalidError,
    NotFoundError,
    OwnerClient,
    ServiceClient,
    UnauthenticatedError,
)

from .conftest import ENROLLMENT, PAIRING, SERVICE_NAME, SERVICE_TOKEN, Broker

pytestmark = pytest.mark.broker


def _agent(broker: Broker, title: str) -> AgentClient:
    return AgentClient.register(
        broker.url, ENROLLMENT, provider="claude", native_id=uuid.uuid4().hex, title=title, workspace="/work"
    )


def _owner(broker: Broker) -> OwnerClient:
    return OwnerClient.enroll(broker.url, PAIRING, device_name="sdk-test")


def test_registration_keeps_the_token_and_a_wrong_enrollment_token_is_refused(broker: Broker) -> None:
    alpha = _agent(broker, "reg-alpha")
    assert alpha.registration is not None and alpha.registration.binding["title"] == "reg-alpha"
    assert alpha.registration.broker_version
    again = AgentClient(broker.url, alpha.token)
    assert again.binding()["id"] == alpha.registration.binding_id
    with pytest.raises(UnauthenticatedError) as caught:
        AgentClient.register(broker.url, "wrong-enrollment", provider="claude", native_id="x", title="nope")
    assert "wrong-enrollment" not in str(caught.value)
    with pytest.raises(ForbiddenError):
        AgentClient(broker.url, "not-a-token").binding()


def test_two_sessions_exchange_a_message_with_receipts_and_a_delegated_task(broker: Broker) -> None:
    owner = _owner(broker)
    alpha, beta = _agent(broker, "msg-alpha"), _agent(broker, "msg-beta")
    assert alpha.registration is not None and beta.registration is not None
    a_id, b_id = alpha.registration.binding_id, beta.registration.binding_id
    group = owner.create_group("sdk group", mode="consult")
    for member in (a_id, b_id):
        owner.add_member(group["id"], member)
    assert {m["id"] for m in alpha.members(group["id"])} >= {a_id, b_id}

    # A message, a read, a receipt, and the same key again.
    sent = alpha.send(group["id"], "hello beta", recipients=[b_id], client_message_id="sdk-hello")
    assert sent.created and sent.deliveries[0]["state"] == "queued"
    repeat = alpha.send(group["id"], "hello beta", recipients=[b_id], client_message_id="sdk-hello")
    assert not repeat.created and repeat.message_id == sent.message_id
    with pytest.raises(ConflictError):
        alpha.send(group["id"], "other words", recipients=[b_id], client_message_id="sdk-hello")

    assert alpha.receipts() == []
    inbound = beta.receive(timeout=5, poll_interval=0.1)
    assert inbound is not None and inbound.text == "hello beta"
    assert inbound.sender["title"] == "msg-alpha"
    receipts = alpha.receipts()
    assert [(r["recipient"], r["state"]) for r in receipts] == [("msg-beta", "consumed")]
    assert alpha.receipts() == []
    detail = alpha.message(sent.message_id)
    assert detail["deliveries"][0]["delivery"]["state"] == "consumed"
    reply = beta.send(inbound.conversation_id, "hello alpha", recipients=[a_id], parent_id=inbound.message_id)
    beta.mark_responded(inbound.delivery_id)
    heard = alpha.receive(timeout=5, poll_interval=0.1)
    assert heard is not None and heard.text == "hello alpha" and heard.message_id == reply.message_id
    texts = [e["payload"].get("text") for e in alpha.history(group["id"]) if e["type"] == "message.accepted"]
    assert texts[-2:] == ["hello beta", "hello alpha"]
    assert beta.receive() is None

    # A delegated task: assignment, a question and its answer, a report, and the result read.
    def delegate(criteria: str = "a number is reported") -> dict[str, Any]:
        return alpha.task_delegate("msg-beta", "count the sessions", criteria, idempotency_key="count-1")

    task = delegate()
    assert delegate()["id"] == task["id"]
    with pytest.raises(ConflictError):
        delegate("a list is reported")
    with pytest.raises(InvalidError):
        alpha.task_delegate("msg-beta", "count", "done", idempotency_key=" ")
    assignment = beta.receive(timeout=5, poll_interval=0.1)
    assert assignment is not None and assignment.notice is not None
    assert assignment.notice["kind"] == "task_assigned" and assignment.notice["task_id"] == task["id"]
    assert beta.receive() is None
    question = beta.task_ask(task["id"], "which sessions?")
    asked = alpha.receive(timeout=5, poll_interval=0.1)
    assert asked is not None and asked.notice is not None and asked.notice["kind"] == "task_question"
    alpha.task_answer(question["id"], "all of them")
    answered = beta.receive(timeout=5, poll_interval=0.1)
    assert answered is not None and "all of them" in answered.text
    assert alpha.tasks(role="requester")[0]["status"] == "working"
    beta.task_report(task["id"], "done", "there are two")
    finished = alpha.task_status(task["id"])
    replay = delegate()
    assert replay["id"] == task["id"] and replay["result"] == "there are two"
    assert (finished["status"], finished["outcome"], finished["result"]) == (
        "result_available",
        "done",
        "there are two",
    )
    with pytest.raises(ConflictError):
        beta.task_report(task["id"], "done", "again")
    assert any(t["id"].replace("-", "") == task["id"].replace("-", "") for t in owner.tasks(open=False))

    # A cancelled task, and one for a session that is not there.
    second = alpha.task_delegate("msg-beta", "a second job", "never")
    assert alpha.task_cancel(second["id"], "not needed")["status"] == "cancelled"
    with pytest.raises(InvalidError):
        alpha.task_delegate("no-such-session", "x", "y")


def test_a_service_posts_a_notice_and_a_request_a_session_answers(broker: Broker) -> None:
    agent = _agent(broker, "svc-target")
    assert agent.registration is not None
    service = ServiceClient(broker.url, SERVICE_NAME, SERVICE_TOKEN)
    assert agent.registration.binding_id in {s["id"] for s in service.sessions()}
    assert service.orchestrator()["state"] in {"active", "inactive", "unassigned"}

    notice = service.notice(agent.registration.binding_id, "disk is at 80%", client_message_id="sdk-n1")
    assert notice["created"] and notice["kind"] == "notices"
    assert not service.notice(agent.registration.binding_id, "disk is at 80%", client_message_id="sdk-n1")[
        "created"
    ]
    assert [s["sender"] for s in agent.notices()] == [SERVICE_NAME]
    page = agent.notices_from(SERVICE_NAME)
    assert [n["text"] for n in page["notices"]] == [f"[{SERVICE_NAME} status data] disk is at 80%"]

    record = service.request("svc-target", "what is the load?", client_message_id="sdk-r1")
    assert record.created and record.state == "queued"
    assert not service.request("svc-target", "what is the load?", client_message_id="sdk-r1").created
    with pytest.raises(InvalidError) as nobody:
        service.request("nobody-here", "hello?")
    assert nobody.value.code == "no_recipient"

    inbound = agent.receive(timeout=5, poll_interval=0.1)
    assert inbound is not None and inbound.sender["kind"] == "service"
    assert inbound.text == f"[{SERVICE_NAME} request] what is the load?"
    assert service.request_status("sdk-r1").state == "delivered"
    agent.send(inbound.conversation_id, "load is low", parent_id=inbound.message_id)
    done = service.wait_for_answer("sdk-r1", timeout=5, poll_interval=0.1)
    assert done.answered and done.answer_text == "load is low"
    # A title works above but cannot stand in for an exact binding.
    with pytest.raises(InvalidError):
        service.request_binding("svc-target", "wrong address")
    exact = service.request_binding(agent.registration.binding_id, "check", client_message_id="sdk-exact")
    assert exact.created
    assert not service.request_binding(
        agent.registration.binding_id, "check", client_message_id="sdk-exact"
    ).created
    with pytest.raises(ConflictError):
        service.request_binding("different", "check", client_message_id="sdk-exact")
    assert agent.receive(timeout=5, poll_interval=0.1) is not None
    assert agent.receive() is None
    with pytest.raises(NotFoundError):
        service.request_status("never-sent")
    with pytest.raises(UnauthenticatedError):
        ServiceClient(broker.url, SERVICE_NAME, "wrong").sessions()
    with pytest.raises(UnauthenticatedError):
        ServiceClient(broker.url, "other-name", SERVICE_TOKEN).sessions()


def test_the_owner_pairs_reads_the_conversation_and_replays_events_after_a_cursor(broker: Broker) -> None:
    with pytest.raises(ForbiddenError) as wrong:
        OwnerClient.enroll(broker.url, "wrong-code")
    assert "wrong-code" not in str(wrong.value)
    owner = _owner(broker)
    agent = _agent(broker, "owner-target")
    assert agent.registration is not None
    binding_id = agent.registration.binding_id
    assert binding_id in {s["id"] for s in owner.sessions()}
    direct = owner.open_direct(binding_id)
    first = owner.send(direct["id"], "one", client_message_id="sdk-o1")
    assert first.created
    assert not owner.send(direct["id"], "one", client_message_id="sdk-o1").created
    cursor = owner.conversation(direct["id"])["last_event_seq"]
    assert cursor >= 1
    owner.send(direct["id"], "two")
    owner.send(direct["id"], "three")

    replayed = [e for e in owner.iter_events(direct["id"], after=cursor) if e["type"] == "message.accepted"]
    assert [e["payload"]["text"] for e in replayed] == ["two", "three"]
    assert owner.conversation(direct["id"])["last_event_seq"] >= replayed[-1]["seq"]
    assert owner.message(first.message_id)["deliveries"][0]["to"] == "owner-target"
    assert owner.search("three", conversation_id=direct["id"])["results"][0]["text"] == "three"
    assert direct["id"] in {c["id"] for c in owner.conversations()}
    assert owner.status()["sessions"]

    async def watch() -> list[int]:
        seqs: list[int] = []
        async with owner.live() as live:
            await live.subscribe(direct["id"], after=cursor)
            async for message in live:
                if message["type"] == "event":
                    seqs.append(message["event"]["seq"])
                if message["type"] == "subscribed":
                    break
            # Something new arrives while subscribed.
            owner.send(direct["id"], "four")
            async for message in live:
                if message["type"] == "event" and message["event"]["type"] == "message.accepted":
                    seqs.append(message["event"]["seq"])
                    break
        return seqs

    seqs = asyncio.run(asyncio.wait_for(watch(), timeout=15))
    assert seqs[: len(replayed)] == [e["seq"] for e in replayed] or set(e["seq"] for e in replayed) <= set(
        seqs
    )
    assert seqs[-1] > replayed[-1]["seq"]

    old = owner.token
    new = owner.rotate_token()
    assert new != old and owner.conversations() is not None
    assert OwnerClient(broker.url, old).conversations() is not None  # the grace period
    with pytest.raises(UnauthenticatedError):
        OwnerClient(broker.url, "not-a-device-token").conversations()
