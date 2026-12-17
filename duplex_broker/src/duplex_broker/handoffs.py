"""Broker custody for work left by an expired native session."""

from __future__ import annotations

import json
import sqlite3
from functools import partial

from . import store as store_module
from . import tasks
from .ids import reply_id
from .store import (
    BROKER_BINDING_ID,
    MAX_MESSAGE_BYTES,
    ORCHESTRATOR_ROLE,
    SESSION_EXPIRY_SECONDS,
    TASK_NOTICE_KINDS,
    UNANSWERED_READ,
    Actor,
    Binding,
    Conflict,
    Conversation,
    Invalid,
    Store,
    is_request,
    request_state,
    runtime_hold,
    utc_iso,
)

NOTICE = "session_expiry_handoff"
CONTEXT_NOTICE = "session_expiry_handoff_context"
CONTEXT_CHARS = (MAX_MESSAGE_BYTES - 512) // 4
OFFER_BATCH = 25
BROKER = Actor.binding(BROKER_BINDING_ID)
TASK_SIDES = {"requester": "requester_id", "assignee": "assignee_id"}
DELIVERIES = ("delivery", "task_delivery")


def counts(db: sqlite3.Connection) -> dict[str, int]:
    result = dict.fromkeys(("queued", "transferred", "acknowledged"), 0)
    if store_module.SCHEMA_VERSION < 25:
        return result
    for row in db.execute(
        "SELECT CASE WHEN offer_id IS NULL THEN 'queued' WHEN acknowledged_at IS NULL THEN 'transferred'"
        " ELSE 'acknowledged' END AS state, COUNT(*) AS count"
        " FROM session_handoffs WHERE kind != 'task_delivery' GROUP BY state"
    ):
        result[row["state"]] = row["count"]
    return result


def contains(db: sqlite3.Connection, kind: str, item_id: str) -> bool:
    return (
        store_module.SCHEMA_VERSION >= 25
        and db.execute(
            "SELECT 1 FROM session_handoffs WHERE kind = ? AND item_id = ?", (kind, item_id)
        ).fetchone()
        is not None
    )


def delivery_in_custody(db: sqlite3.Connection, delivery_id: str) -> bool:
    return (
        store_module.SCHEMA_VERSION >= 25
        and db.execute(
            "SELECT 1 FROM session_handoffs WHERE kind IN (?, ?) AND item_id = ?",
            (*DELIVERIES, delivery_id),
        ).fetchone()
        is not None
    )


def task_handoff(db: sqlite3.Connection, side: str, task_id: str) -> sqlite3.Row | None:
    if store_module.SCHEMA_VERSION < 25:
        return None
    row: sqlite3.Row | None = db.execute(
        "SELECT source_id, target_id, offer_id, acknowledged_at"
        " FROM session_handoffs WHERE kind = ? AND item_id = ?",
        (side, task_id),
    ).fetchone()
    return row


def task_available(db: sqlite3.Connection, side: str, task_id: str, binding_id: str) -> bool:
    handoff = task_handoff(db, side, task_id)
    return handoff is None or (handoff["target_id"] == binding_id and handoff["acknowledged_at"] is not None)


def task_listed(db: sqlite3.Connection, side: str, task_id: str, binding_id: str) -> bool:
    handoff = task_handoff(db, side, task_id)
    return handoff is None or (handoff["target_id"] == binding_id and handoff["offer_id"] is not None)


def _stage(store: Store, db: sqlite3.Connection, source: Binding, now: float) -> None:
    items = [
        (kind, row["id"])
        for kind, query in (
            ("requester", f"SELECT id FROM tasks WHERE requester_id = ? AND {tasks.OPEN}"),
            (
                "assignee",
                "SELECT id FROM tasks WHERE assignee_id = ?"
                " AND status IN ('working', 'waiting_for_children')",
            ),
            ("resume", "SELECT id FROM scheduled_sends WHERE binding_id = ? AND state = 'armed'"),
        )
        for row in db.execute(query, (source.id,))
    ]
    for row in db.execute(
        "SELECT d.id, d.message_id FROM deliveries d JOIN messages m ON m.id = d.message_id"
        " WHERE d.binding_id = ?"
        f" AND (d.state IN ('queued', 'dispatching', 'accepted') OR {UNANSWERED_READ})"
        " AND NOT EXISTS (SELECT 1 FROM session_handoffs h"
        " WHERE h.item_id = d.id AND h.kind IN ('delivery', 'task_delivery'))",
        (source.id,),
    ):
        notice = store.notice_of(db, row["message_id"])
        if notice.get("kind") != NOTICE:
            # A task's row is authoritative, including its delivery receipt. A queued
            # reminder for an already-read result must never become a fresh assignment.
            task_notice = notice.get("kind") in TASK_NOTICE_KINDS
            items.append(("task_delivery" if task_notice else "delivery", row["id"]))
    db.executemany(
        "INSERT OR IGNORE INTO session_handoffs (id, kind, item_id, source_id, created_at)"
        " VALUES (lower(hex(randomblob(16))), ?, ?, ?, ?)",
        [(kind, item_id, source.id, now) for kind, item_id in items],
    )


def _task_open(task: sqlite3.Row, side: str) -> bool:
    return task["status"] in tasks.LIVE or (
        side == "requester" and task["status"] in tasks.RESULT and task["delivered_at"] is None
    )


def _open_after_receipt(store: Store, db: sqlite3.Connection, row: sqlite3.Row, now: float) -> bool:
    if row["kind"] in TASK_SIDES:
        return _task_open(tasks._task(db, row["item_id"]), row["kind"])
    if row["kind"] == "delivery":
        delivery = store._delivery(db, row["item_id"])
        if is_request(db, delivery.message_id):
            return _request_open(store, db, delivery.id, now)
    return False


def _withdraw_offer(store: Store, db: sqlite3.Connection, row: sqlite3.Row) -> None:
    for delivery in store._deliveries_for(db, row["offer_id"]):
        if delivery.state == "queued":
            store._set_state(
                db, delivery.id, "cancelled", None, BROKER, reason="the handoff is no longer assigned here"
            )
        elif delivery.state in ("dispatching", "accepted"):
            store._set_state(
                db, delivery.id, "uncertain", None, BROKER, reason="the handoff is no longer assigned here"
            )
    db.execute(
        "UPDATE session_handoffs SET offer_id = NULL, acknowledged_at = NULL WHERE id = ?", (row["id"],)
    )


def capture_expired(store: Store, db: sqlite3.Connection, source: Binding, now: float) -> None:
    """Secure work before an already aged binding can record new activity."""
    if not store._expired(source, now):
        return
    _stage(store, db, source, now)
    for row in db.execute(
        "SELECT * FROM session_handoffs WHERE target_id = ? AND offer_id IS NOT NULL", (source.id,)
    ).fetchall():
        if row["acknowledged_at"] is None or _open_after_receipt(store, db, row, now):
            _withdraw_offer(store, db, row)


def _drop_closed(store: Store, db: sqlite3.Connection, now: float) -> None:
    """Withdraw only unreceived work that has already ended at its source."""
    for row in db.execute(
        "SELECT * FROM session_handoffs WHERE acknowledged_at IS NULL AND kind != 'task_delivery'"
    ).fetchall():
        kind, item = row["kind"], row["item_id"]
        if kind in TASK_SIDES:
            if _task_open(tasks._task(db, item), kind):
                continue
        elif kind == "resume":
            if db.execute(
                "SELECT 1 FROM scheduled_sends WHERE id = ? AND state = 'armed'", (item,)
            ).fetchone():
                continue
        else:
            delivery = store._delivery(db, item)
            if is_request(db, delivery.message_id):
                if _request_open(store, db, item, now):
                    continue
            elif delivery.state in ("queued", "dispatching", "accepted"):
                continue
        if row["offer_id"] is not None:
            _withdraw_offer(store, db, row)
        db.execute("DELETE FROM session_handoffs WHERE id = ?", (row["id"],))


def sweep(store: Store) -> int:
    """Secure pending work and route it using the designated role in the same transaction."""
    if store_module.SCHEMA_VERSION < 25:
        return 0
    with store._write() as db:
        now = store._now()
        cutoff = now - SESSION_EXPIRY_SECONDS
        for row in db.execute(
            "SELECT * FROM session_bindings WHERE active = 1 AND COALESCE(last_activity_at, created_at) < ?",
            (cutoff,),
        ).fetchall():
            source = store._binding_row(row)
            if store._expired(source, now):
                _stage(store, db, source, now)
        db.execute(
            "INSERT OR IGNORE INTO session_handoffs (id, kind, item_id, source_id, created_at)"
            " SELECT lower(hex(randomblob(16))), 'requester', t.id, t.requester_id, ?"
            " FROM tasks t JOIN session_bindings b ON b.id = t.requester_id"
            " WHERE t.status IN ('result_available', 'failed') AND t.delivered_at IS NULL"
            " AND b.active = 0 AND COALESCE(b.last_activity_at, b.created_at) < ?"
            " AND NOT EXISTS (SELECT 1 FROM session_handoffs h"
            " WHERE h.kind = 'requester' AND h.item_id = t.id)",
            (now, cutoff),
        )
        # Reconcile the original item between staging and dispatch. For example,
        # archiving a group cancels its queued mail even when it is held for handoff.
        _drop_closed(store, db, now)
        # A live role is required to issue an offer, but an idle role still owns
        # its outstanding offer. Only a real role change or terminal delivery ends it.
        for row in db.execute(
            "SELECT h.* FROM session_handoffs h JOIN session_bindings b ON b.id = h.target_id"
            " JOIN deliveries d ON d.message_id = h.offer_id AND d.binding_id = h.target_id"
            " WHERE h.offer_id IS NOT NULL"
            " AND (b.active = 0 OR COALESCE(b.last_activity_at, b.created_at) < ?"
            " OR (h.acknowledged_at IS NULL AND (h.target_id IS NOT"
            " (SELECT binding_id FROM session_roles WHERE role = ?)"
            " OR d.state IN ('cancelled', 'failed', 'uncertain')))) ORDER BY h.created_at, h.id",
            (cutoff, ORCHESTRATOR_ROLE),
        ).fetchall():
            if row["acknowledged_at"] is None or _open_after_receipt(store, db, row, now):
                _withdraw_offer(store, db, row)
        role = store._orchestrator_role(db, now)
        if role.binding_id is None:
            return 0
        target = store._binding(db, role.binding_id)
        if target.proxy_only or target.held_at is not None or runtime_hold(db, target) is not None:
            return 0
        outstanding = db.execute(
            "SELECT COUNT(*) FROM session_handoffs"
            " WHERE target_id = ? AND offer_id IS NOT NULL AND acknowledged_at IS NULL",
            (target.id,),
        ).fetchone()[0]
        limit = max(0, OFFER_BATCH - outstanding)
        count = 0
        for row in db.execute(
            "SELECT * FROM session_handoffs WHERE offer_id IS NULL AND kind != 'task_delivery'"
            " AND source_id != ? AND target_id IS NOT ? AND (? OR kind NOT IN ('requester', 'assignee'))"
            " ORDER BY created_at, id LIMIT ?",
            (target.id, target.id, target.takes_tasks, limit),
        ).fetchall():
            count += store._isolated(db, partial(_offer, store, db, row, target), "offer session handoff")
        return count


def _adopt_task(store: Store, db: sqlite3.Connection, row: sqlite3.Row, target: Binding) -> str:
    task = tasks._task(db, row["item_id"])
    side = row["kind"]
    column = TASK_SIDES[side]
    task_id = reply_id(task["id"])
    detail = f"Task {task_id} is {task['status']}. Read it with bridge_task_status."
    if not _task_open(task, side):
        return detail
    previous = task[column]
    requester = target.id if side == "requester" else task["requester_id"]
    assignee = target.id if side == "assignee" else task["assignee_id"]
    db.execute(
        "UPDATE tasks SET requester_id = ?, assignee_id = ?, updated_at = ? WHERE id = ?",
        (requester, assignee, store._now(), task["id"]),
    )
    db.execute(
        "INSERT OR IGNORE INTO conversation_members VALUES (?, 'binding', ?, 'session')",
        (task["conversation_id"], target.id),
    )
    tasks._event(
        store,
        db,
        task["id"],
        "handed_off",
        BROKER,
        {
            "side": side,
            "from": previous,
            "to": target.id,
            "handoff_id": row["id"],
        },
    )
    detail = (
        f"{detail} You own its {side} duties. Check existing progress before taking action.\n\n"
        f"Task request\n{task['task'][:1000]}\n\nDone when\n{task['done_when'][:1000]}"
    )
    if side == "requester" and task["status"] in tasks.RESULT and task["result"] is not None:
        detail += f"\n\nRecorded result\n{task['result'][:1000]}"
    return detail


def _request_open(store: Store, db: sqlite3.Connection, delivery_id: str, now: float) -> bool:
    delivery = store._delivery(db, delivery_id)
    deadline = store._request_deadline(db, delivery_id)
    return now < deadline.at and request_state(delivery.state, delivery.reason, deadline.at, now) in (
        "queued",
        "delivered",
    )


def _message_context(store: Store, db: sqlite3.Connection, row: sqlite3.Row) -> str:
    delivery = store._delivery(db, row["item_id"])
    message = store._message(db, delivery.message_id)
    intro = f"Delivery {reply_id(delivery.id)} was {delivery.state}."
    if delivery.state in ("dispatching", "accepted", "consumed", "uncertain"):
        intro += " Reconcile any actions already started before proceeding."
    if is_request(db, message.id):
        deadline = store._request_deadline(db, delivery.id)
        intro += f" Service request deadline {utc_iso(deadline.at)}."
        if _request_open(store, db, delivery.id, store._now()):
            intro += " Reply to this handoff message with the service answer after reconciling the work."
        else:
            intro += " The service request is closed. Review its outcome."
    sender = store._party(db, message.actor)["title"]
    return (
        f"{intro}\nMessage {reply_id(message.id)} from {sender}"
        f" in conversation {reply_id(message.conversation_id)} at {utc_iso(message.created_at)}.\n\n"
        f"Original message\n{message.text}"
    )


def _offer(store: Store, db: sqlite3.Connection, row: sqlite3.Row, target: Binding) -> None:
    kind = row["kind"]
    source = store._binding(db, row["target_id"] or row["source_id"])
    if kind in TASK_SIDES:
        detail = _adopt_task(store, db, row, target)
    elif kind == "resume":
        resume = db.execute("SELECT * FROM scheduled_sends WHERE id = ?", (row["item_id"],)).fetchone()
        run = json.loads(resume["details"])
        detail = (
            f"Usage-limit resume {resume['id']} for run {run['run_id']} from {run['source']}. "
            f"Run failed at {utc_iso(run['failed_at'])}. Reset due {utc_iso(resume['due_at'])}. "
            "Check the run and any adopted tasks to decide what can resume."
        )
    else:
        detail = _message_context(store, db, row)
    conversation = store._open_direct(db, store.owner, target.id)
    key = f"{NOTICE}:{row['id']}:{row['offers'] + 1}"
    heading = (
        f"Duplex handoff {reply_id(row['id'])} from {source.title} ({reply_id(source.id)}). "
        "Handle this item within its recorded scope and approvals.\n\n"
    )
    if len((heading + detail).encode()) > MAX_MESSAGE_BYTES:
        _post_context(store, db, conversation, key, row["id"], detail)
        detail = f"{detail[:1000]}\n\nRead this conversation's history for the complete handoff context."
    posted = store._post_broker(
        db,
        conversation,
        key,
        heading + detail,
        (target.id,),
        {
            "kind": NOTICE,
            "handoff_id": row["id"],
            "source_id": source.id,
            "item_kind": row["kind"],
            "item_id": row["item_id"],
        },
        # Task updates belong in the active inbox. Requests and resumes can need a separate turn.
        mode="auto" if kind in TASK_SIDES or "queue" not in target.send_modes else "queue",
    )
    db.execute(
        "UPDATE session_handoffs SET target_id = ?, offer_id = ?, offers = offers + 1 WHERE id = ?",
        (target.id, posted.message.id, row["id"]),
    )


def _post_context(
    store: Store, db: sqlite3.Connection, conversation: Conversation, key: str, handoff_id: str, detail: str
) -> None:
    for index, start in enumerate(range(0, len(detail), CONTEXT_CHARS), start=1):
        store._post_broker(
            db,
            conversation,
            f"{key}:context:{index}",
            f"Handoff {reply_id(handoff_id)} context, part {index}\n{detail[start : start + CONTEXT_CHARS]}",
            (),
            {"kind": CONTEXT_NOTICE, "handoff_id": handoff_id, "part": index},
        )


def acknowledge(db: sqlite3.Connection, binding_id: str, message_id: str, at: float) -> None:
    if store_module.SCHEMA_VERSION >= 25:
        db.execute(
            "UPDATE session_handoffs SET acknowledged_at = ?"
            " WHERE offer_id = ? AND target_id = ? AND acknowledged_at IS NULL",
            (at, message_id, binding_id),
        )


def answer(store: Store, db: sqlite3.Connection, actor: Actor, offer_id: str, text: str) -> None:
    if store_module.SCHEMA_VERSION < 25:
        return
    notice = store.notice_of(db, offer_id)
    if notice.get("kind") != NOTICE:
        return
    row = db.execute(
        "SELECT * FROM session_handoffs WHERE id = ? AND kind = 'delivery'", (notice.get("handoff_id"),)
    ).fetchone()
    if row is None:
        return
    delivery = store._delivery(db, row["item_id"])
    original = store._message(db, delivery.message_id)
    if not is_request(db, original.id):
        return
    if row["offer_id"] != offer_id or row["target_id"] != actor.id or row["acknowledged_at"] is None:
        raise Conflict("read your assigned handoff before answering its service request")
    if store.binding_expired(store._binding(db, actor.id)):
        raise Conflict("this session's handoff is awaiting reassignment")
    conversation = store._conversation(db, original.conversation_id)
    if conversation.paused or not _request_open(store, db, delivery.id, store._now()):
        raise Invalid("this service request is closed and takes no answer")
    root, depth = store._chain(original)
    store._insert_message(
        db, actor, conversation, f"{NOTICE}-answer:{row['id']}", text, (), original.id, root, depth
    )
    store._set_state(db, delivery.id, "responded", None, actor, reason="answered by the orchestrator")
