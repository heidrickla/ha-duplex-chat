"""Typed errors. The broker answers an error as `{"error": "<code>", "detail": "<text>"}`; each status has a class."""

from __future__ import annotations

from typing import Any

__all__ = [
    "BadRequestError",
    "ConflictError",
    "DuplexError",
    "ForbiddenError",
    "GoneError",
    "InvalidError",
    "NotFoundError",
    "RateLimitedError",
    "ServerError",
    "TransportError",
    "UnauthenticatedError",
    "error_for",
]

REDACTED = "[redacted]"


class DuplexError(Exception):
    """Any failure of a call. `status` is the HTTP status (None when the broker was not reached), `code` the
    broker's error code and `detail` its text. The text never holds a token the client was given."""

    status: int | None = None

    def __init__(
        self,
        detail: str,
        *,
        status: int | None = None,
        code: str = "error",
        method: str = "",
        path: str = "",
    ) -> None:
        if status is not None:
            self.status = status
        self.code = code
        self.detail = detail
        self.method = method
        self.path = path
        where = f" ({method} {path})" if method else ""
        label = f"{self.status} {code}" if self.status is not None else code
        super().__init__(f"{label}: {detail}{where}")


class BadRequestError(DuplexError):
    """400: the broker could not read the request."""

    status = 400


class UnauthenticatedError(DuplexError):
    """401: no token, or one the route does not take (an enrollment, service, device or adapter token)."""

    status = 401


class ForbiddenError(DuplexError):
    """403: a wrong or superseded token, a wrong pairing code, or an action the caller may not take."""

    status = 403


class NotFoundError(DuplexError):
    """404: no such conversation, message, task, sender or service request."""

    status = 404


class ConflictError(DuplexError):
    """409: a repeated `client_message_id` with other content, a stopped conversation, or an ended task."""

    status = 409


class GoneError(DuplexError):
    """410."""

    status = 410


class InvalidError(DuplexError):
    """422: the request was read and refused (`invalid`, `mode_unsupported`, `tasks_unsupported`, `no_recipient`)."""

    status = 422


class RateLimitedError(DuplexError):
    """429: too many requests; `retry_after` is the seconds the broker asks the caller to wait, when it says."""

    status = 429
    retry_after: float | None = None


class ServerError(DuplexError):
    """5xx: the broker failed."""


class TransportError(DuplexError):
    """The broker was not reached or its answer was not read: connection refused, timeout, bad JSON."""


_BY_STATUS: dict[int, type[DuplexError]] = {
    400: BadRequestError,
    401: UnauthenticatedError,
    403: ForbiddenError,
    404: NotFoundError,
    409: ConflictError,
    410: GoneError,
    422: InvalidError,
    429: RateLimitedError,
}
_CODE_BY_STATUS = {
    400: "bad_request",
    401: "unauthenticated",
    403: "forbidden",
    404: "not_found",
    409: "conflict",
    410: "gone",
    422: "invalid",
    429: "too_many_requests",
}


def _detail_text(body: Any, status: int) -> tuple[str, str]:
    """The code and text of an error body: the broker's own shape, or FastAPI's `{"detail": [...]}` list."""
    code = _CODE_BY_STATUS.get(status, "error")
    if isinstance(body, dict):
        code = str(body.get("error") or code)
        detail = body.get("detail")
        if isinstance(detail, list):
            parts = []
            for item in detail:
                if isinstance(item, dict):
                    where = ".".join(str(p) for p in item.get("loc", []) if p != "body")
                    parts.append(f"{where}: {item.get('msg', '')}".strip(": "))
                else:
                    parts.append(str(item))
            return code, "; ".join(parts) or "invalid request"
        if detail is not None:
            return code, str(detail)
    if isinstance(body, str) and body.strip():
        return code, body.strip()[:300]
    return code, f"HTTP {status}"


def error_for(
    status: int,
    body: Any,
    *,
    method: str,
    path: str,
    secrets: tuple[str, ...] = (),
    retry_after: str | None = None,
) -> DuplexError:
    """The error class for a failed answer, with every token in `secrets` cut out of its text."""
    code, detail = _detail_text(body, status)
    for secret in secrets:
        if secret:
            detail = detail.replace(secret, REDACTED)
    cls = _BY_STATUS.get(status) or (ServerError if status >= 500 else DuplexError)
    error = cls(detail, status=status, code=code, method=method, path=path)
    if isinstance(error, RateLimitedError) and retry_after:
        try:
            error.retry_after = float(retry_after)
        except ValueError:
            error.retry_after = None
    return error
