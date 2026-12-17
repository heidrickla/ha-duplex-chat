"""The HTTP layer: standard library only, one place that holds a token."""

from __future__ import annotations

import json
import re
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from .errors import DuplexError, RateLimitedError, ServerError, TransportError, error_for

Doc = dict[str, Any]

USER_AGENT = "duplex-sdk-python/0.1"
RETRY_STATUSES = frozenset({502, 503, 504})


def new_message_id() -> str:
    """A fresh idempotency key for a message, notice or request."""
    return uuid.uuid4().hex


SAFE_SEGMENT = re.compile(r"(?!\.{1,2}\Z)[A-Za-z0-9._~:@=,+-]{1,500}")


def validate_segment(value: str) -> str:
    """One path segment: ids, session and service names, task and request keys. A value outside the closed
    set of URL-safe characters, or `.` and `..`, is refused rather than encoded, so no id can reach another
    route."""
    parsed = SAFE_SEGMENT.fullmatch(value)
    if parsed is None:
        raise ValueError("a path segment may hold letters, digits and the characters . _ ~ : @ = , + - only")
    return parsed.group(0)


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect would carry the Authorization header to another address; the broker never redirects."""

    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: Any,
        code: int,
        msg: str,
        headers: Any,
        newurl: str,
    ) -> None:
        return None


@dataclass(frozen=True)
class Answer:
    status: int
    data: Any


class Transport:
    """Sends JSON to one broker with one bearer token. `retries` applies to calls that are safe to repeat:
    reads, and writes that carry an idempotency key."""

    def __init__(
        self,
        base_url: str,
        token: str | None,
        *,
        timeout: float = 30.0,
        retries: int = 2,
        backoff: float = 0.25,
    ) -> None:
        parsed = urllib.parse.urlsplit(base_url)
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise ValueError(
                "base_url must be an http or https address such as http://homeassistant.local:8790"
            )
        if parsed.username or parsed.password:
            raise ValueError("base_url must not carry credentials")
        self.base_url = f"{parsed.scheme}://{parsed.netloc}{parsed.path.rstrip('/')}"
        self.token = token
        self.timeout = timeout
        self.retries = max(0, retries)
        self.backoff = backoff
        self._opener = urllib.request.build_opener(_NoRedirect)

    def secrets(self) -> tuple[str, ...]:
        return (self.token,) if self.token else ()

    def request(
        self,
        method: str,
        path: str,
        *,
        body: Mapping[str, Any] | None = None,
        query: Mapping[str, Any] | None = None,
        token: str | None = None,
        idempotent: bool | None = None,
    ) -> Answer:
        """One call. `token` overrides the client's own (enrollment and pairing present a different secret).
        `idempotent` says a repeat is harmless; it defaults to true for GET."""
        if idempotent is None:
            idempotent = method == "GET"
        bearer = token if token is not None else self.token
        url = self.base_url + path
        if query:
            pairs = {
                k: ("1" if v is True else "0" if v is False else str(v))
                for k, v in query.items()
                if v is not None
            }
            if pairs:
                url += "?" + urllib.parse.urlencode(pairs)
        data = json.dumps(body).encode() if body is not None else None
        headers = {"accept": "application/json", "user-agent": USER_AGENT}
        if data is not None:
            headers["content-type"] = "application/json"
        if bearer:
            headers["authorization"] = f"Bearer {bearer}"
        secrets = tuple(s for s in (bearer, self.token) if s)
        attempts = 1 + (self.retries if idempotent else 0)
        for attempt in range(attempts):
            last = attempt == attempts - 1
            try:
                return self._once(method, url, path, data, headers, secrets)
            except (TransportError, ServerError) as exc:
                retryable = isinstance(exc, TransportError) or exc.status in RETRY_STATUSES
                if last or not retryable:
                    raise
            except RateLimitedError as exc:
                if last or exc.retry_after is None or exc.retry_after > 5:
                    raise
                time.sleep(exc.retry_after)
                continue
            time.sleep(self.backoff * (2**attempt))
        raise AssertionError("unreachable")  # pragma: no cover

    def _once(
        self,
        method: str,
        url: str,
        path: str,
        data: bytes | None,
        headers: dict[str, str],
        secrets: tuple[str, ...],
    ) -> Answer:
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with self._opener.open(request, timeout=self.timeout) as response:
                return Answer(response.status, _decode(response.read(), method, path, response.status))
        except urllib.error.HTTPError as exc:
            try:
                raw = exc.read()
            finally:
                exc.close()
            try:
                body: Any = json.loads(raw) if raw else None
            except ValueError:
                body = raw.decode("utf-8", "replace")
            raise error_for(
                exc.code,
                body,
                method=method,
                path=path,
                secrets=secrets,
                retry_after=exc.headers.get("Retry-After"),
            ) from None
        except (urllib.error.URLError, TimeoutError, OSError) as exc:
            reason = getattr(exc, "reason", exc)
            raise TransportError(
                f"could not reach the broker: {type(reason).__name__}", method=method, path=path
            ) from None


def _decode(raw: bytes, method: str, path: str, status: int) -> Any:
    if not raw:
        return None
    try:
        return json.loads(raw)
    except ValueError:
        raise TransportError(
            f"the broker's answer ({status}) was not JSON", status=status, method=method, path=path
        ) from None


def expect_doc(answer: Answer, what: str) -> Doc:
    if not isinstance(answer.data, dict):
        raise DuplexError(f"{what}: the broker's answer was not an object", status=answer.status)
    return answer.data


def expect_list(answer: Answer, what: str) -> list[Doc]:
    if not isinstance(answer.data, list):
        raise DuplexError(f"{what}: the broker's answer was not a list", status=answer.status)
    return answer.data
