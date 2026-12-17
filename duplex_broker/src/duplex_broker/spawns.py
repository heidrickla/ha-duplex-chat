"""Spawned workers: a session or the owner asks a host's waker to start a new headless Claude Code or Codex
session, and gets its result back like any delegated task.

A spawn names a host, a runtime (claude or codex), a workspace path, an optional model and the initial task.
The waker on that host lists the requests for its host only, checks each against the policy file its owner
keeps there, and either fails it with the reason or claims it. A claim mints a one-time registration token,
which the worker's own `duplex` MCP server presents instead of the enrollment token; that registration is how
the broker links the spawn to its binding, and at that moment the initial text is assigned to the new session
as a delegated task from the requester (tasks.py), or, for the owner, sent as a direct message. A release asks
the waker to stop the process; the waker reports every end (released, idle, lifetime, exit), and the broker
then retires the worker's binding and fails a task it left unreported.

States: awaiting_approval (a session's request while `spawn_requires_owner` is on), requested, claimed,
starting, registered, and the ends released, failed and expired.
"""

from __future__ import annotations

import hashlib
import json
import re
import secrets
import sqlite3
import uuid
from collections.abc import Callable
from typing import Any

from . import tasks
from .ids import reply_id, stored_id, title_problem
from .store import (
    ADAPTER_PROVIDERS,
    BROKER_BINDING_ID,
    Actor,
    Binding,
    BrokerError,
    Conflict,
    Forbidden,
    Invalid,
    NotFound,
    Store,
    utc_iso,
)

BROKER = Actor.binding(BROKER_BINDING_ID)
RUNTIMES = ("claude", "codex")
OPEN = ("awaiting_approval", "requested", "claimed", "starting", "registered")
# A worker process may exist in these: the waker holds it, and stops it when the spawn leaves them.
RUNNING = ("claimed", "starting", "registered")
ENDED = ("released", "failed", "expired")
TOKEN_PREFIX = "dsp_"
HOST = re.compile(r"[a-z0-9][a-z0-9.-]{0,62}\Z")
MODEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9._\[\]-]{0,79}\Z")
CLAIM_WINDOW = 10 * 60.0  # a request no waker claims in this time expires
APPROVAL_WINDOW = 24 * 3600.0  # a request the owner does not approve in this time expires
REGISTER_WINDOW = 5 * 60.0  # a claimed worker that has not registered in this time failed
HOST_SEEN = 120.0  # a host whose waker polled for spawns this recently takes requests
MAX_OPEN_PER_HOST = 20
MAX_TASK = 20_000
MAX_DONE_WHEN = 2_000
TITLE_CHARS = 60
# How a waker says a worker ended (`ended`), and the state each leaves when no release was asked for.
END_KINDS = ("released", "idle", "lifetime", "exited", "lost")
WORKER_ENDED = "the spawned worker ended"


def _sha(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def _at(value: float | None) -> str | None:
    return None if value is None else utc_iso(value)


def _row(db: sqlite3.Connection, spawn_id: str) -> sqlite3.Row:
    row: sqlite3.Row | None = db.execute(
        "SELECT * FROM spawns WHERE id = ?", (stored_id(spawn_id),)
    ).fetchone()
    if row is None:
        raise NotFound(f"no spawn {spawn_id}")
    return row


def _title_of(db: sqlite3.Connection, kind: str, actor_id: str) -> str:
    if kind == "user":
        return actor_id
    row = db.execute("SELECT title FROM session_bindings WHERE id = ?", (actor_id,)).fetchone()
    return str(row["title"]) if row else actor_id


def _view(db: sqlite3.Connection, row: sqlite3.Row, shown: Callable[[str], str]) -> dict[str, Any]:
    return {
        "id": shown(row["id"]),
        "requester": {
            "kind": row["requester_kind"],
            "id": row["requester_id"],
            "title": _title_of(db, row["requester_kind"], row["requester_id"]),
        },
        "host": row["host"],
        "runtime": row["runtime"],
        "workspace": row["workspace"],
        "model": row["model"],
        "title": row["title"],
        "task": row["task"],
        "done_when": row["done_when"],
        "state": row["state"],
        "reason": row["reason"],
        "binding_id": row["binding_id"],
        "task_id": shown(row["task_id"]) if row["task_id"] else None,
        "conversation_id": shown(row["conversation_id"]) if row["conversation_id"] else None,
        "pid": row["pid"],
        "release_requested": row["release_requested_at"] is not None,
        "release_reason": row["release_reason"],
        "created_at": _at(row["created_at"]),
        "expires_at": _at(row["expires_at"]) if row["state"] in ("awaiting_approval", "requested") else None,
        "claimed_at": _at(row["claimed_at"]),
        "started_at": _at(row["started_at"]),
        "registered_at": _at(row["registered_at"]),
        "ended_at": _at(row["ended_at"]),
    }


def _plain(value: str) -> str:
    return value


def check_host(host: str) -> str:
    if not HOST.fullmatch(host):
        raise Invalid("host must be a machine name: lower-case letters, digits, '.' and '-', at most 63")
    return host


# Requests


def create(
    store: Store,
    requester: Actor,
    *,
    host: str,
    runtime: str,
    workspace: str,
    task: str,
    done_when: str | None,
    model: str | None,
    title: str | None,
    requires_owner: bool,
) -> dict[str, Any]:
    """A new spawn request. A session's request waits for the owner when `requires_owner` is on. The host must
    have a waker polling for spawns; what that waker's policy allows is for the waker to judge, so a request
    outside it fails there, with the waker's reason."""
    check_host(host)
    if runtime not in RUNTIMES:
        raise Invalid(f"runtime must be one of {', '.join(RUNTIMES)}")
    workspace = workspace.strip()
    if not workspace or len(workspace) > 1000 or "\x00" in workspace:
        raise Invalid("workspace must be a path of 1 to 1000 characters")
    if model is not None and not MODEL.fullmatch(model):
        raise Invalid("model must be a model name: letters, digits, '.', '_', '-', '[' and ']'")
    task = task.strip()
    if not task or len(task) > MAX_TASK:
        raise Invalid(f"task must be 1 to {MAX_TASK} characters")
    done_when = (done_when or "").strip() or "the task is done and its result reported"
    if len(done_when) > MAX_DONE_WHEN:
        raise Invalid(f"done_when must be at most {MAX_DONE_WHEN} characters")
    title = " ".join((title or "").split()) or "Worker: " + " ".join(task.split())[:TITLE_CHARS].rstrip()
    if problem := title_problem(title):
        raise Invalid(f"title: {problem}")
    with store._write() as db:
        now = store._now()
        _sweep(store, db, now)
        if requester.kind == "binding":
            binding = store._binding(db, requester.id)
            if (
                binding.provider not in ADAPTER_PROVIDERS
                or not binding.active
                or store.binding_expired(binding)
            ):
                raise Forbidden("only an active claude, codex or opencode session asks for a worker")
            # A spawned worker asks the session that started it for help instead: no chains of spawns.
            if db.execute("SELECT 1 FROM spawns WHERE binding_id = ?", (binding.id,)).fetchone():
                raise Forbidden("a spawned worker cannot ask for workers")
            # The worker's result comes back as a task result, so the requester must take task notices.
            store.admit(db, (binding.id,), "auto", "task_result")
            store._note_activity(db, binding.id, at=now)
        seen = db.execute("SELECT seen_at FROM spawn_hosts WHERE host = ?", (host,)).fetchone()
        if seen is None:
            raise Invalid(f"no waker on {host} takes spawns: none has polled for them")
        if now - seen["seen_at"] > HOST_SEEN:
            raise Invalid(
                f"no waker on {host} takes spawns now: its last poll was at {utc_iso(seen['seen_at'])}"
            )
        open_count = db.execute(
            f"SELECT COUNT(*) FROM spawns WHERE host = ? AND state IN ({', '.join('?' * len(OPEN))})",
            (host, *OPEN),
        ).fetchone()[0]
        if open_count >= MAX_OPEN_PER_HOST:
            raise Conflict(f"{host} already has {open_count} open spawns; release one first")
        held = requester.kind == "binding" and requires_owner
        state = "awaiting_approval" if held else "requested"
        spawn_id = uuid.uuid4().hex
        db.execute(
            "INSERT INTO spawns (id, requester_kind, requester_id, host, runtime, workspace, model, title,"
            " task, done_when, state, created_at, updated_at, expires_at)"
            " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                spawn_id,
                requester.kind,
                requester.id,
                host,
                runtime,
                workspace,
                model,
                title,
                task,
                done_when,
                state,
                now,
                now,
                now + (APPROVAL_WINDOW if held else CLAIM_WINDOW),
            ),
        )
        row = _row(db, spawn_id)
        if held:
            _tell_owner(
                store,
                db,
                f"spawn:{spawn_id}:approval",
                f"{_title_of(db, 'binding', requester.id)} asks for a {runtime} worker on {host}"
                f" in {workspace}"
                f" ({title}). Approve or release it in the panel's Spawned workers.",
            )
        return _view(db, row, _shown(requester))


def _shown(reader: Actor) -> Callable[[str], str]:
    return reply_id if reader.kind == "binding" else _plain


def _tell_owner(store: Store, db: sqlite3.Connection, key: str, text: str) -> None:
    notices = store._open_notices(db, store.owner)
    store._post(db, BROKER, notices, key, text, None, None)


def approve(store: Store, actor: Actor, spawn_id: str) -> dict[str, Any]:
    if actor.kind != "user":
        raise Forbidden("only the owner approves a spawn")
    with store._write() as db:
        row = _row(db, spawn_id)
        if row["state"] != "awaiting_approval":
            raise Conflict(f"spawn {row['id']} is {row['state']}: there is nothing to approve")
        now = store._now()
        db.execute(
            "UPDATE spawns SET state = 'requested', expires_at = ?, updated_at = ? WHERE id = ?",
            (now + CLAIM_WINDOW, now, row["id"]),
        )
        return _view(db, _row(db, row["id"]), _plain)


def release(store: Store, actor: Actor, spawn_id: str, reason: str | None) -> dict[str, Any]:
    """The requester or the owner lets a worker go. One never started ends at once; one that may be running is
    marked, and the waker stops it and reports the end."""
    with store._write() as db:
        row = _row(db, spawn_id)
        if actor.kind == "binding" and (row["requester_kind"], row["requester_id"]) != ("binding", actor.id):
            raise Forbidden("only the requester or the owner releases a spawn")
        if row["state"] in ENDED:
            raise Conflict(f"spawn {reply_id(row['id'])} is {row['state']}")
        now = store._now()
        why = (reason or "").strip()[:500] or None
        if row["state"] in ("awaiting_approval", "requested"):
            db.execute(
                "UPDATE spawns SET state = 'released', reason = ?, release_requested_at = ?,"
                " release_reason = ?,"
                " ended_at = ?, updated_at = ? WHERE id = ?",
                ("released before a worker started", now, why, now, now, row["id"]),
            )
        elif row["release_requested_at"] is None:
            db.execute(
                "UPDATE spawns SET release_requested_at = ?, release_reason = ?, updated_at = ? WHERE id = ?",
                (now, why, now, row["id"]),
            )
        return _view(db, _row(db, row["id"]), _shown(actor))


# Reading


def get(store: Store, reader: Actor, spawn_id: str) -> dict[str, Any]:
    with store._write() as db:
        _sweep(store, db, store._now())
        row = _row(db, spawn_id)
        if reader.kind == "binding" and (row["requester_kind"], row["requester_id"]) != (
            "binding",
            reader.id,
        ):
            raise Forbidden("only the requester or the owner reads a spawn")
        return _view(db, row, _shown(reader))


def list_for(store: Store, reader: Actor, open_only: bool) -> list[dict[str, Any]]:
    """The reader's own spawns, or every spawn for the owner: the newest 200, oldest first."""
    with store._write() as db:
        _sweep(store, db, store._now())
        where, args = "1", tuple[str, ...]()
        if reader.kind == "binding":
            where, args = "requester_kind = 'binding' AND requester_id = ?", (reader.id,)
        if open_only:
            where += f" AND state IN ({', '.join('?' * len(OPEN))})"
            args = (*args, *OPEN)
        rows = db.execute(
            f"SELECT * FROM spawns WHERE {where} ORDER BY created_at DESC, id DESC LIMIT 200", args
        ).fetchall()
        return [_view(db, row, _shown(reader)) for row in reversed(rows)]


def hosts(store: Store) -> list[dict[str, Any]]:
    """The hosts whose wakers poll for spawns, with what each said of its policy."""
    with store._read() as db:
        rows = db.execute("SELECT * FROM spawn_hosts ORDER BY host").fetchall()
        now = store._now()
        return [
            {
                "host": row["host"],
                "seen_at": utc_iso(row["seen_at"]),
                "taking": now - row["seen_at"] <= HOST_SEEN,
                "policy": json.loads(row["policy"]),
            }
            for row in rows
        ]


# The waker


def poll(store: Store, host: str, policy: dict[str, Any]) -> dict[str, Any]:
    """One waker poll for its host: the requests to judge, oldest first, and every spawn that may have a
    process there, with whether a release was asked for. The waker stops any process of its own whose spawn
    is not in `running`."""
    check_host(host)
    with store._write() as db:
        now = store._now()
        db.execute(
            "INSERT INTO spawn_hosts (host, seen_at, policy) VALUES (?, ?, ?)"
            " ON CONFLICT (host) DO UPDATE SET seen_at = excluded.seen_at, policy = excluded.policy",
            (host, now, json.dumps(policy, sort_keys=True)[:4000]),
        )
        _sweep(store, db, now)
        requested = db.execute(
            "SELECT * FROM spawns WHERE host = ? AND state = 'requested' ORDER BY created_at, id", (host,)
        ).fetchall()
        running = db.execute(
            f"SELECT * FROM spawns WHERE host = ? AND state IN ({', '.join('?' * len(RUNNING))})"
            " ORDER BY created_at, id",
            (host, *RUNNING),
        ).fetchall()
        return {
            "requests": [_waker_view(row) for row in requested],
            "running": [
                {**_waker_view(row), "release": row["release_requested_at"] is not None} for row in running
            ],
        }


def _waker_view(row: sqlite3.Row) -> dict[str, Any]:
    return {
        "id": row["id"],
        "runtime": row["runtime"],
        "workspace": row["workspace"],
        "model": row["model"],
        "title": row["title"],
        "state": row["state"],
        "binding_id": row["binding_id"],
    }


def _own(db: sqlite3.Connection, host: str, spawn_id: str) -> sqlite3.Row:
    row = _row(db, spawn_id)
    if row["host"] != host:
        raise Forbidden(f"spawn {spawn_id} is for another host")
    return row


def claim(store: Store, host: str, spawn_id: str) -> tuple[dict[str, Any], str]:
    """The waker on the spawn's host takes it, after its policy allowed it. The answer carries the worker's
    one-time registration token, shown this once."""
    check_host(host)
    with store._write() as db:
        _sweep(store, db, store._now())
        row = _own(db, host, spawn_id)
        if row["state"] != "requested":
            raise Conflict(f"spawn {spawn_id} is {row['state']}: it cannot be claimed")
        token = TOKEN_PREFIX + secrets.token_urlsafe(32)
        now = store._now()
        db.execute(
            "UPDATE spawns SET state = 'claimed', token_sha = ?, claimed_at = ?, expires_at = ?,"
            " updated_at = ?"
            " WHERE id = ?",
            (_sha(token), now, now + REGISTER_WINDOW, now, row["id"]),
        )
        return _waker_view(_row(db, row["id"])), token


def fail(store: Store, host: str, spawn_id: str, reason: str) -> dict[str, Any]:
    """The waker could not or would not start the worker: outside its policy, or the start failed."""
    check_host(host)
    with store._write() as db:
        row = _own(db, host, spawn_id)
        if row["state"] not in ("requested", "claimed", "starting"):
            raise Conflict(f"spawn {spawn_id} is {row['state']}")
        _end(store, db, row, "failed", reason.strip()[:500] or "the waker gave no reason")
        return _waker_view(_row(db, row["id"]))


def started(store: Store, host: str, spawn_id: str, pid: int) -> dict[str, Any]:
    check_host(host)
    with store._write() as db:
        row = _own(db, host, spawn_id)
        if row["state"] not in ("claimed", "starting"):
            raise Conflict(f"spawn {spawn_id} is {row['state']}")
        now = store._now()
        db.execute(
            "UPDATE spawns SET state = CASE WHEN state = 'claimed' THEN 'starting' ELSE state END, pid = ?,"
            " started_at = COALESCE(started_at, ?), updated_at = ? WHERE id = ?",
            (pid, now, now, row["id"]),
        )
        return _waker_view(_row(db, row["id"]))


def ended(store: Store, host: str, spawn_id: str, how: str, detail: str) -> dict[str, Any]:
    """The waker's worker process ended. A release asked for makes it released; idle or lifetime limits make
    it expired; a worker that ended before it registered failed; one that ended by itself after registering
    (a one-shot Codex run that finished) is released. A repeat for an ended spawn answers it unchanged."""
    check_host(host)
    if how not in END_KINDS:
        raise Invalid(f"how must be one of {', '.join(END_KINDS)}")
    with store._write() as db:
        row = _own(db, host, spawn_id)
        if row["state"] in ENDED:
            return _waker_view(row)
        detail = detail.strip()[:300]
        if row["release_requested_at"] is not None:
            state, why = (
                "released",
                "released" + (f": {row['release_reason']}" if row["release_reason"] else ""),
            )
        elif how in ("idle", "lifetime"):
            state, why = "expired", f"stopped at its {how} limit"
        elif row["state"] != "registered":
            state, why = "failed", "the worker ended before it registered"
        else:
            state, why = "released", "the worker ended by itself"
        if detail:
            why += f" ({detail})"
        _end(store, db, row, state, why)
        return _waker_view(_row(db, row["id"]))


def _end(store: Store, db: sqlite3.Connection, row: sqlite3.Row, state: str, reason: str) -> None:
    """A spawn ends: its token stops working, its worker's binding is retired, and a task it was given and
    left unreported fails, so the requester hears."""
    now = store._now()
    db.execute(
        "UPDATE spawns SET state = ?, reason = ?, token_sha = NULL, ended_at = ?, updated_at = ?"
        " WHERE id = ?",
        (state, reason, now, now, row["id"]),
    )
    if row["task_id"]:
        tasks.fail_open(store, db, row["task_id"], f"The spawned worker ended ({state}: {reason}).")
    if row["binding_id"]:
        binding = store._binding(db, row["binding_id"])
        if binding.active:
            store._retire_binding(db, BROKER, binding.id, reason=f"{WORKER_ENDED}: {reason}")


def _sweep(store: Store, db: sqlite3.Connection, now: float) -> None:
    for row in db.execute(
        "SELECT * FROM spawns WHERE state IN ('awaiting_approval', 'requested', 'claimed', 'starting')"
        " AND expires_at <= ?",
        (now,),
    ).fetchall():
        if row["state"] == "awaiting_approval":
            _end(store, db, row, "expired", "the owner did not approve it within 24 hours")
        elif row["state"] == "requested":
            _end(store, db, row, "expired", f"no waker on {row['host']} claimed it within 10 minutes")
        else:
            _end(store, db, row, "failed", "the worker did not register within 5 minutes of its claim")


def sweep(store: Store) -> None:
    with store._write() as db:
        _sweep(store, db, store._now())


# Registration


def for_token(store: Store, token: str) -> sqlite3.Row | None:
    """The spawn whose worker may register with this token: claimed, starting or registered."""
    if not token.startswith(TOKEN_PREFIX):
        return None
    with store._read() as db:
        row: sqlite3.Row | None = db.execute(
            f"SELECT * FROM spawns WHERE token_sha = ? AND state IN ({', '.join('?' * len(RUNNING))})",
            (_sha(token), *RUNNING),
        ).fetchone()
        return row


def check_registration(spawn: sqlite3.Row, provider: str, native_id: str) -> None:
    """A spawn token registers one session of the spawn's runtime; once registered, only that one again."""
    if provider != spawn["runtime"]:
        raise Forbidden(f"this spawn's worker is a {spawn['runtime']} session")
    if spawn["native_id"] is not None and spawn["native_id"] != native_id:
        raise Forbidden("this spawn token already registered another session")


def link(store: Store, spawn_id: str, binding: Binding) -> None:
    """The worker registered: the spawn is linked to its binding and the initial text assigned to it. A
    re-registration of the same worker assigns nothing again."""
    with store._write() as db:
        row = _row(db, spawn_id)
        if row["state"] not in ("claimed", "starting"):
            return
        now = store._now()
        db.execute(
            "UPDATE spawns SET state = 'registered', native_id = ?, binding_id = ?, registered_at = ?,"
            " expires_at = NULL, updated_at = ? WHERE id = ?",
            (binding.native_id, binding.id, now, now, row["id"]),
        )
    _assign(store, spawn_id, binding)


def _assign(store: Store, spawn_id: str, binding: Binding) -> None:
    with store._read() as db:
        row = _row(db, spawn_id)
    text = row["task"]
    try:
        if row["requester_kind"] == "binding":
            requester = store.get_binding(row["requester_id"])
            created = tasks.create_task(store, requester, binding.id, text, row["done_when"], None, "auto")
            column, value = "task_id", stored_id(created["id"])
        else:
            conversation = store.open_direct(row["requester_id"], binding.id)
            store.post_message(
                Actor.user(row["requester_id"]),
                conversation.id,
                f"spawn:{row['id']}:task",
                f"{text}\n\nDone when: {row['done_when']}. Reply here with the result.",
            )
            column, value = "conversation_id", conversation.id
    except BrokerError as refused:
        with store._write() as db:
            db.execute(
                "UPDATE spawns SET reason = ?, updated_at = ? WHERE id = ?",
                (f"the initial task could not be assigned: {refused}", store._now(), row["id"]),
            )
        return
    with store._write() as db:
        db.execute(
            # column is one of the two names set above
            f"UPDATE spawns SET {column} = ?, updated_at = ? WHERE id = ?",
            (value, store._now(), row["id"]),
        )
