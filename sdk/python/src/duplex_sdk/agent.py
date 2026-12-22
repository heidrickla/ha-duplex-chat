"""AgentClient: a custom agent joins the broker as a session and chats and works tasks like the `duplex` adapter."""

from __future__ import annotations

import time
from dataclasses import dataclass, field
from typing import Any, Literal

from ._http import Doc, Transport, expect_doc, expect_list, new_message_id, validate_segment

__all__ = ["AgentClient", "DeliveryState", "Inbound", "Registration", "SendMode", "SendResult", "TurnState"]

SendMode = Literal["auto", "queue", "steer", "restart"]
TurnState = Literal["busy", "idle", "waiting", "unknown"]
DeliveryState = Literal[
    "queued", "dispatching", "accepted", "consumed", "responded", "cancelled", "failed", "uncertain"
]

DEFAULT_CAPABILITIES: dict[str, Any] = {"tasks": True, "send_modes": ["auto", "queue"]}


@dataclass(frozen=True)
class Registration:
    """What the broker answered a registration with, apart from the token."""

    binding: Doc
    owner_id: str
    owner_name: str
    broker_version: str

    @property
    def binding_id(self) -> str:
        return str(self.binding["id"])


@dataclass(frozen=True)
class Inbound:
    """One message handed to the session: the delivery that carries it, the message and its conversation."""

    delivery: Doc
    message: Doc
    conversation: Doc

    @property
    def delivery_id(self) -> str:
        return str(self.delivery["id"])

    @property
    def message_id(self) -> str:
        return str(self.message["id"])

    @property
    def conversation_id(self) -> str:
        return str(self.message["conversation_id"])

    @property
    def text(self) -> str:
        return str(self.message["text"])

    @property
    def sender(self) -> Doc:
        """The envelope's `from`: `{"kind", "id", "title"}`. Kind `user` is the owner, `service` a named
        service and `binding` another session; a task notice comes from the broker."""
        found = self.message.get("from")
        return found if isinstance(found, dict) else {}

    @property
    def notice(self) -> Doc | None:
        """The envelope's `notice` for a task notice: `kind`, `task_id`, and `question_id` for a question."""
        found = self.message.get("notice")
        return found if isinstance(found, dict) else None


@dataclass(frozen=True)
class SendResult:
    """A posted message. `created` is false when the same `client_message_id` was posted before and the
    broker answered with the first post."""

    created: bool
    message: Doc
    deliveries: list[Doc] = field(default_factory=list)
    raw: Doc = field(default_factory=dict)

    @property
    def message_id(self) -> str:
        return str(self.message["id"])

    @property
    def reaches(self) -> str | None:
        """Set when only the owner reads the post; a sentence saying so."""
        found = self.raw.get("reaches")
        return found if isinstance(found, str) else None


class AgentClient:
    """A session's connection to the broker, with the per-binding token it got at registration.

    agent = AgentClient.register(url, enrollment_token, provider="claude", native_id="job-7", title="job seven")
    keep(agent.token)  # to come back with AgentClient(url, token)
    """

    def __init__(
        self,
        base_url: str,
        token: str,
        *,
        registration: Registration | None = None,
        timeout: float = 30.0,
        retries: int = 2,
    ) -> None:
        self._http = Transport(base_url, token, timeout=timeout, retries=retries)
        self.registration = registration
        self._turn_seq = 0

    def __repr__(self) -> str:
        return f"AgentClient(base_url={self._http.base_url!r})"

    @property
    def base_url(self) -> str:
        return self._http.base_url

    @property
    def token(self) -> str:
        """The per-binding token. Keep it to come back as this session; never log it."""
        return self._http.token or ""

    @classmethod
    def register(
        cls,
        base_url: str,
        enrollment_token: str,
        *,
        provider: str,
        native_id: str,
        title: str,
        workspace: str = "",
        endpoint_ref: str = "",
        capabilities: dict[str, Any] | None = None,
        current_token: str = "",
        adapter: dict[str, Any] | None = None,
        timeout: float = 30.0,
        retries: int = 2,
    ) -> AgentClient:
        """Present the enrollment token once and keep the binding's token. Registering again with the same
        `native_id` needs `current_token`, the token this session was given, or the owner's release. Providers:
        claude, codex, opencode, antigravity, mock (the broker's task routes take claude and codex)."""
        http = Transport(base_url, None, timeout=timeout, retries=retries)
        body: dict[str, Any] = {
            "provider": provider,
            "native_id": native_id,
            "title": title,
            "workspace": workspace,
            "endpoint_ref": endpoint_ref,
            "capabilities": capabilities if capabilities is not None else DEFAULT_CAPABILITIES,
            "current_token": current_token,
        }
        if adapter is not None:
            body["adapter"] = adapter
        answer = http.request("POST", "/api/adapter/register", body=body, token=enrollment_token)
        doc = expect_doc(answer, "register")
        registration = Registration(
            binding=doc["binding"],
            owner_id=str(doc.get("owner_id", "")),
            owner_name=str(doc.get("owner_name", "")),
            broker_version=str(doc.get("broker_version", "")),
        )
        return cls(base_url, str(doc["token"]), registration=registration, timeout=timeout, retries=retries)

    # The session

    def binding(self) -> Doc:
        """This session's binding, its runtime breaches and any hold."""
        return expect_doc(self._http.request("GET", "/api/adapter/binding"), "binding")

    def heartbeat(self) -> None:
        self._http.request("POST", "/api/adapter/heartbeat", idempotent=True)

    def retitle(self, title: str) -> Doc:
        return expect_doc(
            self._http.request("POST", "/api/adapter/title", body={"title": title}, idempotent=True),
            "retitle",
        )

    def set_turn(self, state: TurnState, waiting_for: str | None = None) -> Doc:
        """Report the turn state; the client raises the reading's `seq` itself."""
        self._turn_seq += 1
        body = {"state": state, "waiting_for": waiting_for, "seq": self._turn_seq}
        return expect_doc(self._http.request("POST", "/api/adapter/turn", body=body, idempotent=True), "turn")

    # Receiving

    def claim(self) -> Inbound | None:
        """Take the next delivery, left `dispatching`. None when nothing waits (or when the broker asks for a
        re-wake of one already in flight, which a polling agent has no use for)."""
        answer = self._http.request("POST", "/api/adapter/claim")
        if answer.status == 204 or answer.data is None:
            return None
        doc = expect_doc(answer, "claim")
        if "delivery" not in doc:
            return None
        return Inbound(doc["delivery"], doc["message"], doc["conversation"])

    def receive(
        self,
        *,
        timeout: float = 0.0,
        poll_interval: float = 1.0,
        mark_read: bool = True,
    ) -> Inbound | None:
        """The next message, waiting up to `timeout` seconds for one. With `mark_read` (the default) the
        delivery goes to `accepted` and `consumed` at once, which is the read receipt the sender gets; pass
        False to read first and call `mark_read` yourself."""
        deadline = time.monotonic() + timeout
        while True:
            inbound = self.claim()
            if inbound is not None:
                if mark_read:
                    self.mark_read(inbound.delivery_id)
                return inbound
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None
            time.sleep(min(poll_interval, remaining))

    def delivery_state(self, delivery_id: str, state: DeliveryState, reason: str | None = None) -> Doc:
        body: dict[str, Any] = {"state": state}
        if reason is not None:
            body["reason"] = reason
        path = f"/api/adapter/deliveries/{validate_segment(delivery_id)}/state"
        return expect_doc(self._http.request("POST", path, body=body, idempotent=True), "delivery state")

    def mark_read(self, delivery_id: str) -> Doc:
        """Accept and consume a delivery: the sender's read receipt."""
        self.delivery_state(delivery_id, "accepted")
        return self.delivery_state(delivery_id, "consumed")

    def mark_responded(self, delivery_id: str) -> Doc:
        return self.delivery_state(delivery_id, "responded")

    def deliveries(self, *states: DeliveryState) -> list[Doc]:
        """This session's own deliveries in the given states, to pick up after a restart."""
        return expect_list(
            self._http.request("GET", "/api/adapter/deliveries", query={"state": ",".join(states)}),
            "deliveries",
        )

    def receipts(self) -> list[Doc]:
        """Read receipts for this session's messages since the last call, each reported once:
        `message_id`, `conversation_id`, `recipient`, `state`, `read_at`, `sent_at`."""
        return expect_list(self._http.request("POST", "/api/adapter/receipts"), "receipts")

    # Sending and reading history

    def send(
        self,
        conversation_id: str,
        text: str,
        *,
        recipients: list[str] | None = None,
        parent_id: str | None = None,
        mode: SendMode = "auto",
        client_message_id: str | None = None,
    ) -> SendResult:
        """Post into a conversation. `client_message_id` is the idempotency key: repeat a call with the same
        one (after a timeout, say) and the broker answers with the first post instead of posting again."""
        body: dict[str, Any] = {
            "conversation_id": conversation_id,
            "client_message_id": client_message_id or new_message_id(),
            "text": text,
            "mode": mode,
        }
        if recipients is not None:
            body["recipients"] = recipients
        if parent_id is not None:
            body["parent_id"] = parent_id
        answer = self._http.request("POST", "/api/adapter/messages", body=body, idempotent=True)
        doc = expect_doc(answer, "send")
        return SendResult(
            created=answer.status == 201,
            message=doc["message"],
            deliveries=doc.get("deliveries", []),
            raw=doc,
        )

    def conversations(self) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/adapter/conversations"), "conversations")

    def conversation(self, conversation_id: str) -> Doc:
        """One conversation with its `members` and `collaboration`."""
        return expect_doc(
            self._http.request("GET", f"/api/adapter/conversations/{validate_segment(conversation_id)}"),
            "conversation",
        )

    def members(self, conversation_id: str) -> list[Doc]:
        found = self.conversation(conversation_id).get("members", [])
        return found if isinstance(found, list) else []

    def message(self, message_id: str) -> Doc:
        """A message with its deliveries (state and who has read it) and events."""
        return expect_doc(
            self._http.request("GET", f"/api/adapter/messages/{validate_segment(message_id)}"), "message"
        )

    def history(self, conversation_id: str, *, after: int = 0, limit: int = 100) -> list[Doc]:
        """Events in a conversation after sequence `after`, oldest first (at most 500 a call)."""
        path = f"/api/adapter/conversations/{validate_segment(conversation_id)}/events"
        return expect_list(self._http.request("GET", path, query={"after": after, "limit": limit}), "history")

    # Notices

    def notices(self) -> list[Doc]:
        """Each sender that posts notices to this session, with its counts; nothing is marked read."""
        doc = expect_doc(self._http.request("GET", "/api/adapter/notices"), "notices")
        senders = doc.get("senders", [])
        return senders if isinstance(senders, list) else []

    def notices_from(self, sender: str, *, after: int | None = None, limit: int = 50) -> Doc:
        """One sender's notices, oldest first; what is returned is marked read."""
        path = f"/api/adapter/notices/{validate_segment(sender)}"
        return expect_doc(self._http.request("GET", path, query={"after": after, "limit": limit}), "notices")

    # Tasks: the names of the `bridge_task_*` tools

    def task_delegate(
        self,
        to: str,
        task: str,
        done_when: str,
        *,
        parent_task_id: str | None = None,
        mode: SendMode = "auto",
        idempotency_key: str | None = None,
    ) -> Doc:
        """Delegate by ID or exact title. Both sessions need the tasks capability.
        Reuse a key with identical inputs from the same binding to recover a lost reply.
        Without a key the client sends once.
        """
        body: dict[str, Any] = {"to": to, "task": task, "done_when": done_when, "mode": mode}
        if parent_task_id is not None:
            body["parent_task_id"] = parent_task_id
        path = "/api/adapter/tasks"
        if idempotency_key is not None:
            path += "/keyed"
            body["idempotency_key"] = idempotency_key
        answer = self._http.request("POST", path, body=body, idempotent=idempotency_key is not None)
        return expect_doc(answer, "task_delegate")

    def tasks(
        self, *, role: Literal["requester", "assignee", "both"] = "both", open: bool = True
    ) -> list[Doc]:
        return expect_list(
            self._http.request("GET", "/api/adapter/tasks", query={"role": role, "open": open}), "tasks"
        )

    def task_status(self, task_id: str) -> Doc:
        """The task with its children, open questions and, once ended, its result."""
        return expect_doc(
            self._http.request("GET", f"/api/adapter/tasks/{validate_segment(task_id)}"), "task_status"
        )

    def task_report(self, task_id: str, outcome: Literal["done", "failed"], result: str) -> Doc:
        body = {"outcome": outcome, "result": result}
        path = f"/api/adapter/tasks/{validate_segment(task_id)}/report"
        return expect_doc(self._http.request("POST", path, body=body), "task_report")

    def task_ask(self, task_id: str, question: str) -> Doc:
        path = f"/api/adapter/tasks/{validate_segment(task_id)}/questions"
        return expect_doc(self._http.request("POST", path, body={"question": question}), "task_ask")

    def task_answer(self, question_id: str, answer: str) -> Doc:
        path = f"/api/adapter/questions/{validate_segment(question_id)}/answer"
        return expect_doc(self._http.request("POST", path, body={"answer": answer}), "task_answer")

    def task_withdraw(self, question_id: str) -> Doc:
        path = f"/api/adapter/questions/{validate_segment(question_id)}/withdraw"
        return expect_doc(self._http.request("POST", path), "task_withdraw")

    def task_cancel(self, task_id: str, reason: str | None = None) -> Doc:
        body = {"reason": reason} if reason is not None else None
        path = f"/api/adapter/tasks/{validate_segment(task_id)}/cancel"
        return expect_doc(self._http.request("POST", path, body=body), "task_cancel")
