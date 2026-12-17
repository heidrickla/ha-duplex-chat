"""The owner's live event stream: replay from a cursor, then follow."""

from __future__ import annotations

import json
import urllib.parse
from types import TracebackType
from typing import Any

from .errors import DuplexError, TransportError

__all__ = ["LiveEvents"]


class LiveEvents:
    """`WS /api/events`. Each message is a dict with `type`: `ready`, `event` (with `event`), `subscribed`
    (with `conversation_id` and the `seq` the replay reached), `error`, or `resync_required` (the client was too
    slow: reconnect and subscribe again from each cursor). Iteration ends when the broker closes the socket."""

    def __init__(self, base_url: str, token: str) -> None:
        parts = urllib.parse.urlsplit(base_url)
        scheme = "wss" if parts.scheme == "https" else "ws"
        self._url = f"{scheme}://{parts.netloc}{parts.path.rstrip('/')}/api/events"
        self._token = token
        self._socket: Any = None

    def __repr__(self) -> str:
        return "LiveEvents()"

    async def __aenter__(self) -> LiveEvents:
        try:
            from websockets.asyncio.client import connect
        except ImportError:
            raise DuplexError(
                "the live stream needs the websockets package: pip install 'duplex-sdk[live]'"
            ) from None
        try:
            self._socket = await connect(
                self._url, additional_headers={"Authorization": f"Bearer {self._token}"}
            )
        except OSError as exc:
            raise TransportError(f"could not reach the broker: {type(exc).__name__}") from None
        except Exception as exc:
            # A refused handshake names its status, not the headers sent.
            raise TransportError(f"the live stream was refused: {type(exc).__name__}") from None
        first = await self.recv()
        if first.get("type") != "ready":
            await self._socket.close()
            raise DuplexError(f"the live stream did not start: {first.get('detail', first.get('type'))}")
        return self

    async def __aexit__(
        self, exc_type: type[BaseException] | None, exc: BaseException | None, tb: TracebackType | None
    ) -> None:
        if self._socket is not None:
            await self._socket.close()

    async def subscribe(self, conversation_id: str, after: int = 0) -> None:
        """Replay the conversation's events after `after`, then keep streaming; `subscribed` marks the end of
        the replay."""
        await self._socket.send(
            json.dumps({"type": "subscribe", "conversation_id": conversation_id, "after": after})
        )

    async def recv(self) -> dict[str, Any]:
        raw = await self._socket.recv()
        message = json.loads(raw)
        return message if isinstance(message, dict) else {"type": "unknown", "value": message}

    def __aiter__(self) -> LiveEvents:
        return self

    async def __anext__(self) -> dict[str, Any]:
        from websockets.exceptions import ConnectionClosed

        try:
            return await self.recv()
        except ConnectionClosed:
            raise StopAsyncIteration from None
