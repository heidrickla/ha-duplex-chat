"""Read-only owner search. An archive keeps its history, and a result points at the original event."""

from __future__ import annotations

import sqlite3
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path
from typing import Any

from pydantic import BaseModel, ConfigDict, Field

from .ids import ADDRESSABLE_ID, stored_id
from .store import Actor, Invalid, Store


class SearchIn(BaseModel):
    model_config = ConfigDict(allow_inf_nan=False, extra="forbid")

    q: str = Field(default="", max_length=200)
    conversation_id: str | None = Field(default=None, max_length=64)
    before: str | None = Field(default=None, max_length=32)
    since: float | None = None
    until: float | None = None
    limit: int = Field(default=40, ge=1, le=100)


def last_seq(store: Store, reader: Actor, conversation: str) -> int:
    with store._read() as db:
        store._require_member(db, reader, conversation)
        row = db.execute("SELECT MAX(seq) FROM events WHERE conversation_id = ?", (conversation,)).fetchone()
        return int(row[0] or 0)


@contextmanager
def _snapshot(store: Store) -> Iterator[sqlite3.Connection]:
    # A long text search must not hold the delivery lock. File-backed stores already use WAL.
    with store._read() as db:
        path = db.execute("PRAGMA database_list").fetchone()["file"]
        if not path:
            yield db
            return
    with closing(sqlite3.connect(Path(path).as_uri() + "?mode=ro", uri=True)) as reader:
        reader.row_factory = sqlite3.Row
        reader.execute("BEGIN")
        yield reader


def _excerpt(text: str, pos: int) -> str:
    # Folded characters such as ß may span more than one code point in the folded string.
    if pos > 0 and not text.isascii():
        total = 0
        for index, char in enumerate(text):
            total += len(char.casefold())
            if total > pos:
                pos = index
                break
    start = max(0, pos - 72)
    end = start + 350
    return ("…" if start else "") + text[start:end] + ("…" if end < len(text) else "")


# Same visibility as Store._require_member: membership or a service direct conversation for the owner.
# Only accepted events supply the historical sender and jump target. Delivery receipts are not hits.
_PAGE = """
SELECT m.id, m.conversation_id, m.created_at, m.text, c.title, e.seq,
       COALESCE(json_extract(e.payload, '$.from.title'), m.actor_id) AS sender
FROM messages m INDEXED BY messages_by_time
CROSS JOIN conversations c ON c.id = m.conversation_id
CROSS JOIN events e ON e.message_id = m.id AND e.type = 'message.accepted'
WHERE m.created_at >= :since AND m.created_at < :until
  AND (m.created_at, m.rowid) < (:at, :tie)
  AND (:conversation IS NULL OR m.conversation_id = :conversation)
  AND ((:is_owner AND c.kind = 'direct' AND c.owner != :owner) OR EXISTS (
      SELECT 1 FROM conversation_members cm
      WHERE cm.conversation_id = c.id AND cm.member_kind = :kind AND cm.member_id = :reader
  ))
ORDER BY m.created_at DESC, m.rowid DESC
"""


def messages(store: Store, actor: Actor, query: SearchIn) -> dict[str, Any]:
    needle = query.q.strip().casefold()
    id_part = stored_id(needle)
    if not needle and query.since is None and query.until is None:
        raise Invalid("enter search text or a date")
    since = query.since if query.since is not None else float("-inf")
    until = query.until if query.until is not None else float("inf")
    if since >= until:
        raise Invalid("the end of the range must be after the start")
    matches: list[dict[str, Any]] = []
    with _snapshot(store) as db:
        if query.conversation_id is not None:
            store._require_member(db, actor, query.conversation_id)
        at, tie = until, 0
        if query.before is not None:
            if not ADDRESSABLE_ID.fullmatch(query.before):
                raise Invalid("bad page cursor")
            anchor = db.execute(
                "SELECT created_at, rowid, conversation_id FROM messages WHERE id = ?", (query.before,)
            ).fetchone()
            if not anchor or (query.conversation_id and query.conversation_id != anchor["conversation_id"]):
                raise Invalid("bad page cursor")
            store._require_member(db, actor, anchor["conversation_id"])
            at, tie = anchor["created_at"], anchor["rowid"]
        args = {
            "since": since,
            "until": until,
            "at": at,
            "tie": tie,
            "conversation": query.conversation_id,
            "is_owner": actor == Actor.user(store.owner),
            "owner": store.owner,
            "kind": actor.kind,
            "reader": actor.id,
        }
        for row in db.execute(_PAGE, args):
            pos = row["text"].casefold().find(needle) if needle else 0
            if (
                pos < 0
                and id_part not in row["id"]
                and needle not in row["sender"].casefold()
                and needle not in row["title"].casefold()
            ):
                continue
            if len(matches) == query.limit:
                return {"results": matches, "next_before": matches[-1]["message_id"]}
            matches.append(
                {
                    "conversation_id": row["conversation_id"],
                    "conversation_title": row["title"],
                    "message_id": row["id"],
                    "created_at": row["created_at"],
                    "seq": row["seq"],
                    "sender": row["sender"],
                    "text": _excerpt(row["text"], pos),
                }
            )
    return {"results": matches, "next_before": None}
