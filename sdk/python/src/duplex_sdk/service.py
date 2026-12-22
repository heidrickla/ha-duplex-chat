"""ServiceClient: a named service with its own token posts notices and sends requests to sessions."""

from __future__ import annotations

import time
from dataclasses import dataclass, field

from ._http import Doc, Transport, expect_doc, expect_list, new_message_id, validate_segment

__all__ = ["RequestRecord", "ServiceClient"]

TERMINAL_STATES = frozenset({"answered", "cancelled", "failed", "expired"})


@dataclass(frozen=True)
class RequestRecord:
    """A service request as the broker keeps it. `state` is `queued`, `delivered`, `answered`, `cancelled`,
    `failed` or `expired`; `answer` is `{"message_id", "text", "sent_at"}` once the session replied."""

    client_message_id: str
    state: str
    answer: Doc | None
    created: bool = False
    raw: Doc = field(default_factory=dict)

    @property
    def answered(self) -> bool:
        return self.state == "answered"

    @property
    def done(self) -> bool:
        return self.state in TERMINAL_STATES

    @property
    def answer_text(self) -> str | None:
        return None if self.answer is None else str(self.answer.get("text", ""))


def _record(doc: Doc, created: bool) -> RequestRecord:
    answer = doc.get("answer")
    return RequestRecord(
        client_message_id=str(doc["client_message_id"]),
        state=str(doc["state"]),
        answer=answer if isinstance(answer, dict) else None,
        created=created,
        raw=doc,
    )


class ServiceClient:
    """A service is named by the broker's `services` option, and its token only works under its own name."""

    def __init__(
        self, base_url: str, name: str, token: str, *, timeout: float = 30.0, retries: int = 2
    ) -> None:
        self.name = name
        self._http = Transport(base_url, token, timeout=timeout, retries=retries)
        self._root = f"/api/service/{validate_segment(name)}"

    def __repr__(self) -> str:
        return f"ServiceClient(base_url={self._http.base_url!r}, name={self.name!r})"

    def notice(self, binding_id: str, text: str, *, client_message_id: str | None = None) -> Doc:
        """Post status data (up to 500 characters) to a session's notices; it wakes nobody. A repeat of the
        same `client_message_id` posts nothing and answers with the same ids. The answer carries `created`."""
        body = {
            "binding_id": binding_id,
            "client_message_id": client_message_id or new_message_id(),
            "text": text,
        }
        answer = self._http.request("POST", f"{self._root}/notices", body=body, idempotent=True)
        return {**expect_doc(answer, "notice"), "created": answer.status == 201}

    def request(self, to: str, text: str, *, client_message_id: str | None = None) -> RequestRecord:
        """Ask a session to act: `to` is its id or its title as typed, `text` up to 500 characters. The same
        `client_message_id` and text answers with the first request instead of waking the session again.
        A name no live session has, or two share, is an `InvalidError` with code `no_recipient`."""
        return self._request({"to": to}, text, client_message_id)

    def request_binding(
        self, binding_id: str, text: str, *, client_message_id: str | None = None
    ) -> RequestRecord:
        """Send only to this exact binding. A missing ID never resolves to a session by title."""
        return self._request({"binding_id": binding_id}, text, client_message_id)

    def _request(self, address: dict[str, str], text: str, client_message_id: str | None) -> RequestRecord:
        body = {**address, "client_message_id": client_message_id or new_message_id(), "text": text}
        answer = self._http.request("POST", f"{self._root}/requests", body=body, idempotent=True)
        return _record(expect_doc(answer, "request"), answer.status == 201)

    def request_status(self, client_message_id: str) -> RequestRecord:
        answer = self._http.request("GET", f"{self._root}/requests/{validate_segment(client_message_id)}")
        return _record(expect_doc(answer, "request status"), False)

    def wait_for_answer(
        self, client_message_id: str, *, timeout: float = 60.0, poll_interval: float = 1.0
    ) -> RequestRecord:
        """Read the request until it ends (answered, cancelled, failed or expired) or `timeout` passes; the
        last record is returned either way, so check `answered`."""
        deadline = time.monotonic() + timeout
        while True:
            record = self.request_status(client_message_id)
            remaining = deadline - time.monotonic()
            if record.done or remaining <= 0:
                return record
            time.sleep(min(poll_interval, remaining))

    def sessions(self) -> list[Doc]:
        """The live sessions: `id`, `title`, `provider`, `active`."""
        return expect_list(self._http.request("GET", f"{self._root}/sessions"), "sessions")

    def orchestrator(self) -> Doc:
        """The current orchestrator role: `state` (`active`, `inactive`, `unassigned`) and `binding_id`."""
        return expect_doc(
            self._http.request("GET", f"{self._root}/roles/ha-management-orchestrator"), "orchestrator"
        )
