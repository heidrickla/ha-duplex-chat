"""OwnerClient: the owner API with a device token: conversations, messages, sessions, tasks and controls."""

from __future__ import annotations

from collections.abc import Iterator
from typing import TYPE_CHECKING, Any, Literal

from ._http import Doc, Transport, expect_doc, expect_list, new_message_id, validate_segment
from .agent import SendMode, SendResult
from .errors import DuplexError

if TYPE_CHECKING:
    from .live import LiveEvents

__all__ = ["OwnerClient"]

ControlAction = Literal["pause", "resume", "stop"]
ConversationMode = Literal["user_directed", "consult"]
ORCHESTRATOR = "/api/roles/ha-management-orchestrator"


class OwnerClient:
    """Calls the owner API as the owner. A device token is the credential: `OwnerClient.enroll` trades the
    pairing code for one, once."""

    def __init__(self, base_url: str, token: str, *, timeout: float = 30.0, retries: int = 2) -> None:
        self._http = Transport(base_url, token, timeout=timeout, retries=retries)

    def __repr__(self) -> str:
        return f"OwnerClient(base_url={self._http.base_url!r})"

    @property
    def base_url(self) -> str:
        return self._http.base_url

    @property
    def token(self) -> str:
        """The device token. Keep it to come back as this device; never log it."""
        return self._http.token or ""

    @classmethod
    def enroll(
        cls,
        base_url: str,
        pairing_code: str,
        *,
        device_name: str = "sdk",
        timeout: float = 30.0,
        retries: int = 2,
    ) -> OwnerClient:
        """Pair with the add-on's pairing code and keep the device token. Five wrong codes from one address
        lock it out for a minute (403)."""
        http = Transport(base_url, None, timeout=timeout, retries=0)
        body = {"pairing_code": pairing_code, "device_name": device_name}
        doc = expect_doc(http.request("POST", "/api/device/enroll", body=body, token=""), "enroll")
        return cls(base_url, str(doc["token"]), timeout=timeout, retries=retries)

    def rotate_token(self) -> str:
        """Get a new device token and use it from now on; the old one works for the broker's grace period."""
        doc = expect_doc(self._http.request("POST", "/api/device/token/rotate"), "rotate")
        self._http.token = str(doc["token"])
        return self._http.token

    # Overview

    def status(self, days: int = 90) -> Doc:
        """Sessions, conversations, open deliveries and metrics for the last `days` days, without text."""
        return expect_doc(self._http.request("GET", "/api/status", query={"days": days}), "status")

    def sessions(
        self, *, idle: bool = False, expired: bool = False, older_than_days: int | None = None
    ) -> list[Doc]:
        query = {"idle": idle or None, "expired": expired or None, "older_than_days": older_than_days}
        return expect_list(self._http.request("GET", "/api/sessions", query=query), "sessions")

    def release_session(self, binding_id: str) -> Doc:
        """The next registration takes the binding."""
        return expect_doc(
            self._http.request("POST", f"/api/sessions/{validate_segment(binding_id)}/release"), "release"
        )

    def retire_session(self, binding_id: str) -> Doc:
        return expect_doc(
            self._http.request("POST", f"/api/sessions/{validate_segment(binding_id)}/retire"), "retire"
        )

    def retire_idle(self, days: int, binding_ids: list[str]) -> list[str]:
        body = {"days": days, "binding_ids": binding_ids}
        doc = expect_doc(self._http.request("POST", "/api/sessions/retire-idle", body=body), "retire idle")
        return [str(i) for i in doc.get("retired", [])]

    def orchestrator(self) -> Doc:
        return expect_doc(self._http.request("GET", ORCHESTRATOR), "orchestrator")

    def assign_orchestrator(self, binding_id: str | None) -> Doc:
        """Assign a live Claude or Codex session, or clear the role with None."""
        body = {"binding_id": binding_id}
        return expect_doc(
            self._http.request("POST", ORCHESTRATOR, body=body, idempotent=True), "orchestrator"
        )

    # Conversations

    def conversations(self) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/conversations"), "conversations")

    def create_group(self, title: str, mode: ConversationMode = "user_directed") -> Doc:
        return expect_doc(
            self._http.request("POST", "/api/conversations", body={"title": title, "mode": mode}),
            "create group",
        )

    def open_direct(self, binding_id: str) -> Doc:
        """The owner's direct conversation with a session, opened if need be."""
        body = {"binding_id": binding_id}
        return expect_doc(
            self._http.request("POST", "/api/direct-conversations", body=body, idempotent=True), "open direct"
        )

    def conversation(self, conversation_id: str) -> Doc:
        """The conversation with `members`, `collaboration` and `last_event_seq`."""
        return expect_doc(
            self._http.request("GET", f"/api/conversations/{validate_segment(conversation_id)}"),
            "conversation",
        )

    def add_member(self, conversation_id: str, binding_id: str) -> None:
        path = f"/api/conversations/{validate_segment(conversation_id)}/members"
        self._http.request("POST", path, body={"binding_id": binding_id}, idempotent=True)

    def set_mode(self, conversation_id: str, mode: ConversationMode) -> Doc:
        path = f"/api/conversations/{validate_segment(conversation_id)}/mode"
        return expect_doc(self._http.request("POST", path, body={"mode": mode}, idempotent=True), "mode")

    def start_collaboration(
        self, conversation_id: str, objective: str, *, max_turns: int = 6, minutes: float = 10
    ) -> Doc:
        path = f"/api/conversations/{validate_segment(conversation_id)}/collaboration"
        body = {"objective": objective, "max_turns": max_turns, "minutes": minutes}
        return expect_doc(self._http.request("POST", path, body=body), "collaboration")

    def stop_collaboration(self, conversation_id: str) -> Doc:
        path = f"/api/conversations/{validate_segment(conversation_id)}/collaboration"
        return expect_doc(self._http.request("DELETE", path), "collaboration")

    def control(self, conversation_id: str, action: ControlAction) -> Doc:
        """Pause or resume peer delivery, or stop: cancel every message still queued."""
        path = f"/api/conversations/{validate_segment(conversation_id)}/control"
        return expect_doc(self._http.request("POST", path, body={"action": action}), "control")

    def archive(self, conversation_id: str) -> Doc:
        return expect_doc(
            self._http.request("POST", f"/api/conversations/{validate_segment(conversation_id)}/archive"),
            "archive",
        )

    def restore(self, conversation_id: str) -> Doc:
        return expect_doc(
            self._http.request("POST", f"/api/conversations/{validate_segment(conversation_id)}/restore"),
            "restore",
        )

    # Messages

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
        """Post as the owner. A group needs `recipients` (member session ids); a direct conversation takes
        none. `client_message_id` is the idempotency key: the same id and text answers with the first post
        (`created` false), the same id with other text is a `ConflictError`."""
        body: dict[str, Any] = {
            "client_message_id": client_message_id or new_message_id(),
            "text": text,
            "mode": mode,
        }
        if recipients is not None:
            body["recipients"] = recipients
        if parent_id is not None:
            body["parent_id"] = parent_id
        path = f"/api/conversations/{validate_segment(conversation_id)}/messages"
        answer = self._http.request("POST", path, body=body, idempotent=True)
        doc = expect_doc(answer, "send")
        return SendResult(
            created=answer.status == 201,
            message=doc["message"],
            deliveries=doc.get("deliveries", []),
            raw=doc,
        )

    def message(self, message_id: str) -> Doc:
        """One message with each recipient's delivery: `state`, `read`, `read_at` and `reason`."""
        return expect_doc(
            self._http.request("GET", f"/api/messages/{validate_segment(message_id)}"), "message"
        )

    def search(
        self,
        q: str | None = None,
        *,
        conversation_id: str | None = None,
        since: float | None = None,
        until: float | None = None,
        limit: int | None = None,
        before: str | None = None,
    ) -> Doc:
        """Search message history; the answer has `results` and `next_before` (pass it as `before` for older
        matches, and stop when it is None)."""
        body = {
            k: v
            for k, v in {
                "q": q,
                "conversation_id": conversation_id,
                "since": since,
                "until": until,
                "limit": limit,
                "before": before,
            }.items()
            if v is not None
        }
        return expect_doc(
            self._http.request("POST", "/api/messages/search", body=body, idempotent=True), "search"
        )

    def events(self, conversation_id: str, *, after: int = 0, limit: int = 500) -> list[Doc]:
        """Events after the cursor `after` (a page is at most 1000)."""
        path = f"/api/conversations/{validate_segment(conversation_id)}/events"
        return expect_list(self._http.request("GET", path, query={"after": after, "limit": limit}), "events")

    def iter_events(self, conversation_id: str, *, after: int = 0, page: int = 500) -> Iterator[Doc]:
        """Every event after the cursor, paging until the log ends."""
        cursor = after
        while True:
            events = self.events(conversation_id, after=cursor, limit=page)
            yield from events
            if len(events) < page:
                return
            cursor = int(events[-1]["seq"])

    def redirect(self, delivery_id: str, to: str, expected_state: str) -> Doc:
        """Send the owner's message again to another session."""
        body = {"to": to, "expected_state": expected_state}
        path = f"/api/deliveries/{validate_segment(delivery_id)}/redirect"
        return expect_doc(self._http.request("POST", path, body=body), "redirect")

    # Tasks

    def tasks(self, *, open: bool = True) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/tasks", query={"open": open}), "tasks")

    def task(self, task_id: str) -> Doc:
        """A task with its `events`."""
        return expect_doc(self._http.request("GET", f"/api/tasks/{validate_segment(task_id)}"), "task")

    def cancel_task(self, task_id: str, reason: str | None = None) -> Doc:
        body = {"reason": reason} if reason is not None else None
        return expect_doc(
            self._http.request("POST", f"/api/tasks/{validate_segment(task_id)}/cancel", body=body), "cancel"
        )

    # What the broker did

    def refusals(self) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/refusals"), "refusals")

    def limits(self) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/limits"), "limits")

    def waker_starts(self) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/waker/starts"), "waker starts")

    def breaches(self, *, include_closed: bool = False) -> list[Doc]:
        return expect_list(
            self._http.request("GET", "/api/runtime/breaches", query={"all": include_closed}), "breaches"
        )

    def close_breach(self, breach_id: str) -> Doc:
        return expect_doc(
            self._http.request("POST", f"/api/runtime/breaches/{validate_segment(breach_id)}/close"), "close"
        )

    def devices(self) -> list[Doc]:
        return expect_list(self._http.request("GET", "/api/devices"), "devices")

    def set_device_enabled(self, device_id: str, enabled: bool) -> Doc:
        switch = "enable" if enabled else "disable"
        return expect_doc(
            self._http.request(
                "POST", f"/api/devices/{validate_segment(device_id)}/{switch}", idempotent=True
            ),
            "device",
        )

    # Live events

    def live(self) -> LiveEvents:
        """The event WebSocket: `async with owner.live() as live`, then `await live.subscribe(id, after=cursor)`
        and `async for message in live`. Needs the `live` extra (the `websockets` package)."""
        from .live import LiveEvents  # imported here so the HTTP clients need no extra package

        if not self._http.token:
            raise DuplexError("a device token is needed for the live stream")
        return LiveEvents(self._http.base_url, self._http.token)
