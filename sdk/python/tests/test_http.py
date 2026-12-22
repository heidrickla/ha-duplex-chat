"""Error mapping, redaction and retries, against a stub server that answers what each test queues."""

from __future__ import annotations

import json
import threading
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, HTTPServer
from typing import Any

import pytest

from duplex_sdk import (
    AgentClient,
    ConflictError,
    DuplexError,
    ForbiddenError,
    InvalidError,
    NotFoundError,
    OwnerClient,
    RateLimitedError,
    ServerError,
    ServiceClient,
    TransportError,
    UnauthenticatedError,
)
from duplex_sdk._http import Transport

TOKEN = "tok-secret-value-123"


class Stub:
    def __init__(self) -> None:
        self.script: list[tuple[int, Any, dict[str, str]]] = []
        self.seen: list[dict[str, Any]] = []
        stub = self

        class Handler(BaseHTTPRequestHandler):
            def _answer(self) -> None:
                length = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(length) if length else b""
                stub.seen.append(
                    {
                        "method": self.command,
                        "path": self.path,
                        "auth": self.headers.get("authorization"),
                        "body": json.loads(body) if body else None,
                    }
                )
                status, payload, headers = stub.script.pop(0) if stub.script else (200, {}, {})
                raw = (
                    b""
                    if payload is None
                    else payload
                    if isinstance(payload, bytes)
                    else json.dumps(payload).encode()
                )
                self.send_response(status)
                for k, v in headers.items():
                    self.send_header(k, v)
                self.send_header("content-length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            do_GET = do_POST = do_DELETE = _answer

            def log_message(self, *args: Any) -> None:
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.url = f"http://127.0.0.1:{self.server.server_port}"

    def queue(self, status: int, payload: Any = None, **headers: str) -> None:
        self.script.append((status, payload, headers))

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()


@pytest.fixture
def stub() -> Iterator[Stub]:
    s = Stub()
    yield s
    s.close()


@pytest.mark.parametrize(
    ("status", "cls"),
    [
        (401, UnauthenticatedError),
        (403, ForbiddenError),
        (404, NotFoundError),
        (409, ConflictError),
        (422, InvalidError),
        (500, ServerError),
    ],
)
def test_each_status_has_its_error_with_the_brokers_code_and_detail(
    stub: Stub, status: int, cls: type[DuplexError]
) -> None:
    stub.queue(status, {"error": "some_code", "detail": "the reason"})
    owner = OwnerClient(stub.url, TOKEN, retries=0)
    with pytest.raises(cls) as caught:
        owner.conversations()
    assert caught.value.status == status
    assert caught.value.code == "some_code"
    assert caught.value.detail == "the reason"
    assert "the reason" in str(caught.value)


def test_400_and_validation_lists_are_read(stub: Stub) -> None:
    stub.queue(400, {"detail": "bad json"})
    stub.queue(422, {"detail": [{"loc": ["body", "title"], "msg": "Field required", "type": "missing"}]})
    owner = OwnerClient(stub.url, TOKEN, retries=0)
    with pytest.raises(DuplexError) as first:
        owner.conversations()
    assert first.value.status == 400 and first.value.code == "bad_request"
    with pytest.raises(InvalidError) as second:
        owner.create_group("")
    assert second.value.detail == "title: Field required"


def test_a_token_the_broker_echoes_never_reaches_the_error_text(stub: Stub) -> None:
    stub.queue(403, {"error": "forbidden", "detail": f"bad token {TOKEN} for you"})
    with pytest.raises(ForbiddenError) as caught:
        AgentClient(stub.url, TOKEN, retries=0).binding()
    assert (
        TOKEN not in str(caught.value)
        and TOKEN not in repr(caught.value)
        and TOKEN not in caught.value.detail
    )


def test_clients_do_not_show_their_token_in_repr(stub: Stub) -> None:
    for client in (
        AgentClient(stub.url, TOKEN),
        OwnerClient(stub.url, TOKEN),
        ServiceClient(stub.url, "svc", TOKEN),
    ):
        assert TOKEN not in repr(client) and TOKEN not in str(client)


def test_an_unreachable_broker_is_a_transport_error_without_the_token() -> None:
    owner = OwnerClient("http://127.0.0.1:9", TOKEN, retries=0, timeout=2)
    with pytest.raises(TransportError) as caught:
        owner.conversations()
    assert caught.value.status is None and TOKEN not in str(caught.value)


def test_rate_limit_carries_retry_after(stub: Stub) -> None:
    stub.queue(429, {"error": "too_many_requests", "detail": "slow"}, **{"Retry-After": "120"})
    with pytest.raises(RateLimitedError) as caught:
        ServiceClient(stub.url, "svc", TOKEN, retries=0).request("x", "y")
    assert caught.value.retry_after == 120.0


def test_reads_and_keyed_writes_retry_but_an_unkeyed_write_does_not(stub: Stub) -> None:
    http = Transport(stub.url, TOKEN, retries=2, backoff=0.01)
    stub.queue(503, {"detail": "restarting"})
    stub.queue(200, {"ok": True})
    assert http.request("GET", "/x").data == {"ok": True}
    stub.queue(503, {"detail": "restarting"})
    stub.queue(201, {"ok": True})
    assert http.request("POST", "/y", body={}, idempotent=True).status == 201
    stub.queue(503, {"detail": "restarting"})
    with pytest.raises(ServerError):
        http.request("POST", "/z", body={})
    assert len(stub.seen) == 5


def test_task_retries_preserve_the_key_and_never_downgrade(stub: Stub) -> None:
    agent = AgentClient(stub.url, TOKEN, retries=1)
    stub.queue(503, {"detail": "restarting"})
    stub.queue(200, {"id": "first"})
    replay = agent.task_delegate(
        "worker", "task", "done", parent_task_id="parent", mode="queue", idempotency_key="job"
    )
    assert replay["id"] == "first"
    assert len(stub.seen) == 2 and stub.seen[0] == stub.seen[1]
    assert stub.seen[0]["path"] == "/api/adapter/tasks/keyed"
    assert stub.seen[0]["body"] == {
        "to": "worker",
        "task": "task",
        "done_when": "done",
        "parent_task_id": "parent",
        "mode": "queue",
        "idempotency_key": "job",
    }
    stub.queue(404, {"detail": "old broker"})
    with pytest.raises(NotFoundError):
        agent.task_delegate("worker", "task", "done", idempotency_key="other")
    stub.queue(503, {"detail": "restarting"})
    with pytest.raises(ServerError):
        agent.task_delegate("worker", "task", "done")
    assert len(stub.seen) == 4
    assert stub.seen[-1]["path"] == "/api/adapter/tasks"
    assert "idempotency_key" not in stub.seen[-1]["body"]


def test_a_redirect_is_not_followed_so_the_token_stays_put(stub: Stub) -> None:
    stub.queue(302, None, Location="http://127.0.0.1:9/elsewhere")
    with pytest.raises(DuplexError) as caught:
        OwnerClient(stub.url, TOKEN, retries=0).conversations()
    assert caught.value.status == 302 and len(stub.seen) == 1


def test_the_bearer_goes_in_the_header_and_an_id_cannot_leave_its_route(stub: Stub) -> None:
    stub.queue(200, {"id": "a"})
    OwnerClient(stub.url, TOKEN).conversation("abc-123")
    assert stub.seen[0]["auth"] == f"Bearer {TOKEN}"
    assert stub.seen[0]["path"] == "/api/conversations/abc-123"
    for bad in ("a/../b", "..", ".", "a?x=1", "a b", "", "a#b", "%2e%2e"):
        with pytest.raises(ValueError, match="path segment"):
            OwnerClient(stub.url, TOKEN).conversation(bad)
    assert len(stub.seen) == 1


def test_a_base_url_with_credentials_or_no_scheme_is_refused() -> None:
    for bad in ("localhost:8790", "http://user:pw@host/", "ftp://host"):
        with pytest.raises(ValueError, match="base_url") as caught:
            OwnerClient(bad, TOKEN)
        assert "pw" not in str(caught.value)


def test_send_generates_a_key_and_reports_created(stub: Stub) -> None:
    stub.queue(201, {"message": {"id": "m"}, "deliveries": []})
    stub.queue(200, {"message": {"id": "m"}, "deliveries": [], "reaches": "the owner alone"})
    agent = AgentClient(stub.url, TOKEN)
    first = agent.send("c", "hi", client_message_id="fixed")
    again = agent.send("c", "hi", client_message_id="fixed")
    assert first.created and not again.created and again.reaches == "the owner alone"
    assert stub.seen[0]["body"]["client_message_id"] == "fixed"
    stub.queue(201, {"message": {"id": "n"}})
    agent.send("c", "other")
    assert len(stub.seen[2]["body"]["client_message_id"]) == 32
