"""Flows: a workflow whose steps the broker enforces instead of a prompt hoping for them.

A flow definition (flowdef.py) names its steps: delegated tasks, checks a flow runner runs on a named host,
owner gates and notices. A session may propose a definition and start an approved one, nothing more. The
owner approves a definition by its digest; a changed definition is a new digest and needs approval again,
and both the broker and the runner hash the approved text again before a check runs. The broker never runs a
command: a runner, holding a token the owner issued for its host, claims the checks for that host and
reports each exit code and the tail of its output, which is redacted and capped here.

A run has its own conversation, and every transition is an event there (`flow.*`). Every step is required:
a run is done when each step passed, and ends failed at the first step that fails (a task's result failed or
cancelled, a check that failed with no attempt left, a gate the owner rejected) or cancelled by the owner.
A task step's checks run when its task reports done; a failed check sends the task back to its assignee
with the check's output, up to the step's `max_attempts`.
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import secrets
import sqlite3
import uuid
from collections.abc import Callable
from typing import Any

from . import flowdef, tasks
from . import store as store_module
from .ids import match_sessions, reply_id, stored_id
from .redact import redact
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
RUNNER_TOKEN_PREFIX = "dfr_"
OUTPUT_KEEP = 16_000  # characters of a check's output the broker keeps, from its end
OUTPUT_TAIL = 3_000  # characters of it a rework notice and an event carry
STALE_GRACE = 120.0  # seconds past its timeout before a claimed check goes back to the queue
RUNS_LISTED = 50
OPEN_STEP = ("running", "checking", "waiting")


def _new_id() -> str:
    return uuid.uuid4().hex


def _at(value: float | None) -> str | None:
    return None if value is None else utc_iso(value)


def _sha(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def _labelled(digest: str | None) -> str | None:
    """A digest as every surface shows it: labelled, so a redactor that drops long hex runs keeps it."""
    return None if digest is None else f"sha256:{digest}"


def _bare(digest: str) -> str:
    return digest.removeprefix("sha256:").strip().lower()


def _tail(text: str, limit: int) -> str:
    return text if len(text) <= limit else "[...]" + text[-limit:]


# Definitions


def _definition(db: sqlite3.Connection, definition_id: str) -> sqlite3.Row:
    row: sqlite3.Row | None = db.execute(
        "SELECT * FROM flow_definitions WHERE id = ?", (stored_id(definition_id),)
    ).fetchone()
    if row is None:
        raise NotFound(f"flow definition {definition_id}")
    return row


def _verified(row: sqlite3.Row) -> bool:
    """Whether a definition still is what the owner approved: its text hashes to its digest, which is the
    digest the approval names."""
    return (
        row["approved_digest"] is not None
        and row["approved_digest"] == row["digest"]
        and flowdef.digest(row["canonical"]) == row["digest"]
    )


def _party(db: sqlite3.Connection, kind: str, ident: str) -> dict[str, Any]:
    party: dict[str, Any] = {"kind": kind, "id": ident}
    if kind == "binding":
        row = db.execute("SELECT title FROM session_bindings WHERE id = ?", (ident,)).fetchone()
        party["title"] = row["title"] if row else ident
    return party


def _definition_view(db: sqlite3.Connection, row: sqlite3.Row, shown: Any = reply_id) -> dict[str, Any]:
    body = json.loads(row["canonical"])
    return {
        "id": shown(row["id"]),
        "name": row["name"],
        "digest": _labelled(row["digest"]),
        "state": row["state"],
        "description": body["description"],
        "schedule": body["schedule"],
        "next_run_at": _at(row["next_run_at"]),
        "inputs": body["inputs"],
        "steps": body["steps"],
        "source": row["source"],
        "proposed_by": _party(db, row["proposed_by_kind"], row["proposed_by_id"]),
        "decided_by": row["decided_by"],
        "decided_at": _at(row["decided_at"]),
        "note": row["note"],
        "created_at": _at(row["created_at"]),
    }


def _tell_owner(store: Store, db: sqlite3.Connection, key: str, text: str) -> None:
    """A line in the owner's direct conversation with the broker, once per key."""
    notices = store._open_notices(db, store.owner)
    store._post(db, BROKER, notices, key, text, None, None)


def propose(store: Store, actor: Actor, source: str) -> tuple[dict[str, Any], bool]:
    """Keep a definition for the owner to approve. The same name and digest again is the first proposal."""
    definition = flowdef.parse(source)
    text = flowdef.canonical(definition)
    digest = flowdef.digest(text)
    with store._write() as db:
        existing = db.execute(
            "SELECT * FROM flow_definitions WHERE name = ? AND digest = ?", (definition["name"], digest)
        ).fetchone()
        if existing is not None:
            return _definition_view(db, existing), False
        definition_id = _new_id()
        db.execute(
            "INSERT INTO flow_definitions (id, name, digest, source, canonical, state, proposed_by_kind,"
            " proposed_by_id, created_at) VALUES (?, ?, ?, ?, ?, 'proposed', ?, ?, ?)",
            (definition_id, definition["name"], digest, source, text, actor.kind, actor.id, store._now()),
        )
        if actor.kind == "binding":
            store._note_activity(db, actor.id)
            who = _party(db, actor.kind, actor.id)["title"]
            _tell_owner(
                store,
                db,
                f"flow-definition:{definition_id}:proposed",
                f"{who} proposed the flow {definition['name']} (sha256:{digest[:12]})."
                " Nothing of it runs until you approve it in Flows.",
            )
        return _definition_view(db, _definition(db, definition_id)), True


def definitions(store: Store, reader: Binding | None = None) -> list[dict[str, Any]]:
    """Every definition for the owner, newest first; a session sees the approved ones and its own."""
    with store._read() as db:
        if reader is None:
            rows = db.execute("SELECT * FROM flow_definitions ORDER BY created_at DESC, id").fetchall()
            return [_definition_view(db, row, str) for row in rows]
        rows = db.execute(
            "SELECT * FROM flow_definitions WHERE state = 'approved'"
            " OR (proposed_by_kind = 'binding' AND proposed_by_id = ?) ORDER BY created_at DESC, id",
            (reader.id,),
        ).fetchall()
        return [_definition_view(db, row) for row in rows]


def definition(store: Store, definition_id: str) -> dict[str, Any]:
    with store._read() as db:
        return _definition_view(db, _definition(db, definition_id), str)


def approve(store: Store, decider: str, definition_id: str, digest: str, note: str | None) -> dict[str, Any]:
    """The owner approves exactly the digest they were shown. The name's earlier approved version retires:
    its open runs carry on, and no new run starts from it."""
    with store._write() as db:
        row = _definition(db, definition_id)
        if row["state"] != "proposed":
            raise Conflict(
                f"flow definition {row['name']} is {row['state']}: only a proposed one is approved"
            )
        if _bare(digest) != row["digest"]:
            raise Conflict(f"the definition's digest is sha256:{row['digest']}, not the one approved")
        if flowdef.digest(row["canonical"]) != row["digest"]:
            raise Conflict("the definition's text no longer matches its digest")
        now = store._now()
        db.execute(
            "UPDATE flow_definitions SET state = 'retired', next_run_at = NULL"
            " WHERE name = ? AND state = 'approved'",
            (row["name"],),
        )
        schedule = json.loads(row["canonical"])["schedule"]
        next_run = flowdef.Cron(schedule).next_after(now) if schedule else None
        db.execute(
            "UPDATE flow_definitions SET state = 'approved', approved_digest = ?, decided_by = ?,"
            " decided_at = ?, note = ?, next_run_at = ? WHERE id = ?",
            (row["digest"], decider, now, note, next_run, row["id"]),
        )
        return _definition_view(db, _definition(db, row["id"]), str)


def reject(store: Store, decider: str, definition_id: str, note: str | None) -> dict[str, Any]:
    with store._write() as db:
        row = _definition(db, definition_id)
        if row["state"] != "proposed":
            raise Conflict(
                f"flow definition {row['name']} is {row['state']}: only a proposed one is rejected"
            )
        db.execute(
            "UPDATE flow_definitions SET state = 'rejected', decided_by = ?, decided_at = ?, note = ?"
            " WHERE id = ?",
            (decider, store._now(), note, row["id"]),
        )
        return _definition_view(db, _definition(db, row["id"]), str)


def revoke(store: Store, decider: str, definition_id: str, note: str | None) -> dict[str, Any]:
    """Withdraw an approval: nothing of the definition runs again, and its open runs are cancelled."""
    with store._write() as db:
        row = _definition(db, definition_id)
        if row["state"] not in ("approved", "retired"):
            raise Conflict(f"flow definition {row['name']} is {row['state']}, not approved")
        db.execute(
            "UPDATE flow_definitions SET state = 'revoked', next_run_at = NULL, decided_by = ?,"
            " decided_at = ?, note = ? WHERE id = ?",
            (decider, store._now(), note, row["id"]),
        )
        for run in db.execute(
            "SELECT * FROM flow_runs WHERE definition_id = ? AND status = 'running'", (row["id"],)
        ).fetchall():
            _finish(store, db, run, "cancelled", "the owner revoked the flow's approval", Actor.user(decider))
        return _definition_view(db, _definition(db, row["id"]), str)


# Runs


def _run(db: sqlite3.Connection, run_id: str) -> sqlite3.Row:
    row: sqlite3.Row | None = db.execute(
        "SELECT * FROM flow_runs WHERE id = ?", (stored_id(run_id),)
    ).fetchone()
    if row is None:
        raise NotFound(f"flow run {run_id}")
    return row


def _spec(db: sqlite3.Connection, run: sqlite3.Row) -> dict[str, Any]:
    row = db.execute(
        "SELECT canonical FROM flow_definitions WHERE id = ?", (run["definition_id"],)
    ).fetchone()
    spec: dict[str, Any] = json.loads(row["canonical"])
    return spec


def _steps(db: sqlite3.Connection, run_id: str) -> dict[str, sqlite3.Row]:
    return {
        row["step_id"]: row
        for row in db.execute("SELECT * FROM flow_steps WHERE run_id = ? ORDER BY position", (run_id,))
    }


def _event(
    store: Store, db: sqlite3.Connection, run: sqlite3.Row, type_: str, actor: Actor, payload: dict[str, Any]
) -> None:
    store._append(db, run["conversation_id"], f"flow.{type_}", actor, None, {"run_id": run["id"], **payload})


def _set_step(
    store: Store,
    db: sqlite3.Connection,
    run: sqlite3.Row,
    step_id: str,
    state: str,
    actor: Actor = BROKER,
    **fields: Any,
) -> None:
    columns = {"state": state, "updated_at": store._now(), **fields}
    db.execute(
        f"UPDATE flow_steps SET {', '.join(f'{k} = ?' for k in columns)} WHERE run_id = ? AND step_id = ?",
        (*columns.values(), run["id"], step_id),
    )
    row = db.execute(
        "SELECT * FROM flow_steps WHERE run_id = ? AND step_id = ?", (run["id"], step_id)
    ).fetchone()
    _event(
        store,
        db,
        run,
        "step",
        actor,
        {
            "step_id": step_id,
            "kind": row["kind"],
            "state": state,
            "attempt": row["attempt"],
            "task_id": row["task_id"],
            "detail": row["detail"],
        },
    )


def start(store: Store, starter: Actor, name: str, given: dict[str, Any]) -> dict[str, Any]:
    """Start the approved definition of a name. A definition that is only proposed does not start."""
    with store._write() as db:
        row = db.execute(
            "SELECT * FROM flow_definitions WHERE name = ? AND state = 'approved'", (name,)
        ).fetchone()
        if row is None:
            waiting = db.execute(
                "SELECT 1 FROM flow_definitions WHERE name = ? AND state = 'proposed'", (name,)
            ).fetchone()
            if waiting is not None:
                raise Forbidden(f"the flow {name} awaits the owner's approval; it cannot start before")
            raise NotFound(f"no approved flow is named {name!r}")
        run_id = _start(store, db, row, starter, given)
        return _run_view(db, _run(db, run_id), str if starter.kind != "binding" else reply_id)


def _start(
    store: Store, db: sqlite3.Connection, row: sqlite3.Row, starter: Actor, given: dict[str, Any]
) -> str:
    if not _verified(row):
        raise Conflict(f"the flow {row['name']} no longer matches its approval")
    spec = json.loads(row["canonical"])
    values = flowdef.resolve_inputs(spec, given)
    now = store._now()
    store._broker_member(db)
    conversation_id = store._insert_group(db, store.owner, f"Flow: {row['name']}", "user_directed")
    members = [(conversation_id, BROKER_BINDING_ID)]
    if starter.kind == "binding" and starter.id != BROKER_BINDING_ID:
        members.append((conversation_id, starter.id))
        store._note_activity(db, starter.id)
    db.executemany("INSERT INTO conversation_members VALUES (?, 'binding', ?, 'session')", members)
    run_id = _new_id()
    db.execute(
        "INSERT INTO flow_runs (id, definition_id, conversation_id, inputs, started_by_kind, started_by_id,"
        " status, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, 'running', ?, ?)",
        (run_id, row["id"], conversation_id, json.dumps(values), starter.kind, starter.id, now, now),
    )
    db.executemany(
        "INSERT INTO flow_steps (run_id, step_id, kind, position, state, updated_at)"
        " VALUES (?, ?, ?, ?, 'pending', ?)",
        [(run_id, step["id"], step["kind"], i, now) for i, step in enumerate(spec["steps"])],
    )
    run = _run(db, run_id)
    _event(
        store,
        db,
        run,
        "started",
        starter,
        {"flow": row["name"], "digest": _labelled(row["digest"]), "inputs": values},
    )
    _advance(store, db, run_id)
    return run_id


def _advance(store: Store, db: sqlite3.Connection, run_id: str) -> None:
    """Start every step whose needs have passed, until nothing changes; then end the run if it is over."""
    while True:
        run = _run(db, run_id)
        if run["status"] != "running":
            return
        steps = _steps(db, run_id)
        failed = [s for s in steps.values() if s["state"] == "failed"]
        if failed:
            first = failed[0]
            _finish(
                store, db, run, "failed", f"step {first['step_id']} failed: {first['detail'] or ''}".strip()
            )
            return
        if all(s["state"] == "passed" for s in steps.values()):
            _finish(store, db, run, "done", None)
            return
        spec = _spec(db, run)
        ready = [
            step
            for step in spec["steps"]
            if steps[step["id"]]["state"] == "pending"
            and "of_task" not in step
            and all(steps[need]["state"] == "passed" for need in step["needs"])
        ]
        if not ready:
            return
        for step in ready:
            _start_step(store, db, run, step, json.loads(run["inputs"]))


def _candidates(
    store: Store, db: sqlite3.Connection, selector: dict[str, str], tasks_only: bool
) -> list[Binding]:
    found = [
        b
        for b in store._active_bindings(db, state="available")
        if b.provider in ADAPTER_PROVIDERS and (b.takes_tasks or not tasks_only)
    ]
    if "name" in selector:
        found = match_sessions(found, selector["name"])
    if "provider" in selector:
        found = [b for b in found if b.provider == selector["provider"]]
    if "workspace" in selector:
        found = [b for b in found if b.workspace == selector["workspace"]]
    if "role" in selector:
        role = store._orchestrator_role(db, store._now())
        if selector["role"] != "ha-management-orchestrator" or role.binding_id is None:
            return []
        found = [b for b in found if b.id == role.binding_id]
    return found


def _pick(store: Store, db: sqlite3.Connection, selector: dict[str, str], tasks_only: bool) -> Binding:
    """The one session a selector names. A name or a role must name exactly one; a provider or workspace
    alone picks the session heard from most recently among those it matches."""
    found = _candidates(store, db, selector, tasks_only)
    shown = ", ".join(f"{k}={v}" for k, v in selector.items())
    if not found:
        kind = "live session with task tools" if tasks_only else "live session"
        raise Invalid(f"no {kind} matches {shown}")
    if len(found) > 1 and ("name" in selector or "role" in selector):
        raise Invalid(f"{shown} matches {len(found)} sessions")
    return max(found, key=lambda b: (b.last_contact, b.id))


def _guarded[T](store: Store, db: sqlite3.Connection, step: Callable[[], T]) -> T:
    """Run a step behind a savepoint: a refusal undoes its own writes and events and is raised."""
    pending = len(store._pending)
    db.execute("SAVEPOINT flow_step")
    try:
        result = step()
    except BrokerError:
        db.execute("ROLLBACK TO flow_step")
        del store._pending[pending:]
        db.execute("RELEASE flow_step")
        raise
    db.execute("RELEASE flow_step")
    return result


def _fail_step(store: Store, db: sqlite3.Connection, run: sqlite3.Row, step_id: str, why: str) -> None:
    _set_step(store, db, run, step_id, "failed", detail=why)


def _start_step(
    store: Store, db: sqlite3.Connection, run: sqlite3.Row, step: dict[str, Any], values: dict[str, str]
) -> None:
    kind = step["kind"]
    flow = _spec(db, run)["name"]
    if kind == "task":
        try:
            assignee = _pick(store, db, step["to"], tasks_only=True)
            task = _guarded(
                store,
                db,
                lambda: tasks.create_for_flow(
                    store,
                    db,
                    assignee,
                    flowdef.substitute(step["text"], values),
                    flowdef.substitute(step["done_when"], values),
                    flow,
                ),
            )
        except BrokerError as refused:
            _fail_step(store, db, run, step["id"], str(refused))
            return
        _set_step(
            store,
            db,
            run,
            step["id"],
            "running",
            attempt=1,
            task_id=task["id"],
            detail=f"to {assignee.title}",
        )
    elif kind == "check":
        attempt = db.execute(
            "SELECT attempt FROM flow_steps WHERE run_id = ? AND step_id = ?", (run["id"], step["id"])
        ).fetchone()[0]
        _queue_check(store, db, run, step, attempt + 1)
        _set_step(
            store, db, run, step["id"], "running", attempt=attempt + 1, detail=f"queued for {step['host']}"
        )
    elif kind == "gate":
        text = flowdef.substitute(step["text"], values)
        _set_step(store, db, run, step["id"], "waiting", detail=text)
        _tell_owner(
            store,
            db,
            f"flow:{run['id']}:{step['id']}:gate",
            f"The flow {flow} waits for your decision at {step['id']}: {text} Approve or reject it in Flows.",
        )
    else:
        _notify(store, db, run, step, flowdef.substitute(step["text"], values), flow)


def _notify(
    store: Store, db: sqlite3.Connection, run: sqlite3.Row, step: dict[str, Any], text: str, flow: str
) -> None:
    key = f"flow:{run['id']}:{step['id']}:notify"
    if step["to"] == flowdef.OWNER:
        _tell_owner(store, db, key, f"[flow {flow}] {text}")
        _set_step(store, db, run, step["id"], "passed", detail="to the owner")
        return
    try:
        target = _pick(store, db, step["to"], tasks_only=False)

        def post() -> None:
            db.execute(
                "INSERT OR IGNORE INTO conversation_members VALUES (?, 'binding', ?, 'session')",
                (run["conversation_id"], target.id),
            )
            store._post_broker(
                db,
                store._conversation(db, run["conversation_id"]),
                key,
                f"[flow {flow}] {text}",
                (target.id,),
                {"kind": "flow_notify", "run_id": run["id"], "step_id": step["id"]},
            )

        _guarded(store, db, post)
    except BrokerError as refused:
        _fail_step(store, db, run, step["id"], str(refused))
        return
    _set_step(store, db, run, step["id"], "passed", detail=f"to {target.title}")


def _queue_check(
    store: Store, db: sqlite3.Connection, run: sqlite3.Row, step: dict[str, Any], attempt: int
) -> None:
    check_id = _new_id()
    db.execute(
        "INSERT INTO flow_checks (id, run_id, step_id, attempt, host, state, timeout, created_at)"
        " VALUES (?, ?, ?, ?, ?, 'queued', ?, ?)",
        (check_id, run["id"], step["id"], attempt, step["host"], step["timeout"], store._now()),
    )
    _event(
        store,
        db,
        run,
        "check_queued",
        BROKER,
        {"check_id": check_id, "step_id": step["id"], "attempt": attempt, "host": step["host"]},
    )


def _finish(
    store: Store,
    db: sqlite3.Connection,
    run: sqlite3.Row,
    status: str,
    reason: str | None,
    actor: Actor = BROKER,
) -> None:
    """End a run. Whatever of it is still open stops: its live tasks are cancelled, its checks leave the
    queue and its gates close. The session that started it is told."""
    flow = _spec(db, run)["name"]
    now = store._now()
    db.execute(
        "UPDATE flow_runs SET status = ?, reason = ?, updated_at = ?, ended_at = ? WHERE id = ?",
        (status, reason, now, now, run["id"]),
    )
    db.execute(
        "UPDATE flow_checks SET state = 'cancelled', finished_at = ? WHERE run_id = ? AND state IN"
        " ('queued', 'running')",
        (now, run["id"]),
    )
    for step in _steps(db, run["id"]).values():
        if step["task_id"] is not None:
            task = db.execute("SELECT * FROM tasks WHERE id = ?", (step["task_id"],)).fetchone()
            if task["status"] in tasks.LIVE:
                for live in [task, *tasks._descendants(db, task["id"])]:
                    tasks._cancel_task(store, db, live, actor, f"the flow {flow}", reason, below=False)
            else:
                tasks.accept_for_flow(store, db, task["id"])  # an ended task's result is the flow's now
        if step["state"] not in ("passed", "failed"):
            _set_step(store, db, run, step["step_id"], "cancelled", actor)
    _event(store, db, run, "ended", actor, {"status": status, "reason": reason})
    if status == "failed":
        _tell_owner(store, db, f"flow:{run['id']}:ended", f"The flow {flow} failed: {reason}")
    if run["started_by_kind"] == "binding" and run["started_by_id"] != BROKER_BINDING_ID:
        text = f"The flow {flow} you started ended {status}" + (f": {reason}" if reason else ".")
        # A starter that cannot take it reads the run with bridge_flow_status.
        with contextlib.suppress(BrokerError):
            store._post_broker(
                db,
                store._conversation(db, run["conversation_id"]),
                f"flow:{run['id']}:ended",
                text,
                (run["started_by_id"],),
                {"kind": "flow_ended", "run_id": run["id"], "status": status},
            )


def cancel(store: Store, actor: Actor, run_id: str, reason: str | None) -> dict[str, Any]:
    with store._write() as db:
        run = _run(db, run_id)
        if run["status"] != "running":
            raise Conflict(f"flow run {run_id} is {run['status']}")
        _finish(store, db, run, "cancelled", reason or "cancelled by the owner", actor)
        return _run_view(db, _run(db, run["id"]), str)


# Tasks


def task_ended(store: Store, db: sqlite3.Connection, task_id: str) -> None:
    """A task a step delegated ended (tasks.py calls this in its transaction). A done result goes to the
    step's checks, or passes the step when it has none; a failed or cancelled task fails the step."""
    if store_module.SCHEMA_VERSION < 27:
        return  # a broker held at an older schema (its tests) has no flows
    step = db.execute("SELECT * FROM flow_steps WHERE task_id = ?", (task_id,)).fetchone()
    if step is None:
        return
    run = _run(db, step["run_id"])
    if run["status"] != "running" or step["state"] != "running":
        return
    task = db.execute("SELECT * FROM tasks WHERE id = ?", (task_id,)).fetchone()
    if task["status"] == "cancelled":
        _fail_step(store, db, run, step["step_id"], "its task was cancelled")
    elif task["outcome"] != "done":
        _fail_step(
            store,
            db,
            run,
            step["step_id"],
            "the assignee reported it failed: " + _tail(task["result"] or "", 500),
        )
    else:
        spec = next(s for s in _spec(db, run)["steps"] if s["id"] == step["step_id"])
        if spec["checks"]:
            _set_step(store, db, run, step["step_id"], "checking", detail="its checks run")
            checks = {s["id"]: s for s in _spec(db, run)["steps"]}
            for check_id in spec["checks"]:
                _queue_check(store, db, run, checks[check_id], step["attempt"])
                _set_step(
                    store,
                    db,
                    run,
                    check_id,
                    "running",
                    attempt=step["attempt"],
                    detail=f"queued for {checks[check_id]['host']}",
                )
        else:
            tasks.accept_for_flow(store, db, task_id)
            _set_step(store, db, run, step["step_id"], "passed", detail="its result was accepted")
    _advance(store, db, run["id"])


# Runners


def _runner_view(row: sqlite3.Row) -> dict[str, Any]:
    return {
        "id": row["id"],
        "host": row["host"],
        "revoked": bool(row["revoked"]),
        "created_at": _at(row["created_at"]),
        "last_seen_at": _at(row["last_seen_at"]),
    }


def issue_runner(store: Store, host: str) -> tuple[dict[str, Any], str]:
    """A runner token for one host, shown once; the broker keeps its hash."""
    if not flowdef.HOST.fullmatch(host):
        raise Invalid("host must be a host name")
    token = RUNNER_TOKEN_PREFIX + secrets.token_urlsafe(32)
    runner_id = _new_id()
    with store._write() as db:
        db.execute(
            "INSERT INTO flow_runners (id, host, token_sha, created_at) VALUES (?, ?, ?, ?)",
            (runner_id, host, _sha(token), store._now()),
        )
        row = db.execute("SELECT * FROM flow_runners WHERE id = ?", (runner_id,)).fetchone()
        return _runner_view(row), token


def runners(store: Store) -> list[dict[str, Any]]:
    with store._read() as db:
        return [_runner_view(r) for r in db.execute("SELECT * FROM flow_runners ORDER BY created_at, id")]


def revoke_runner(store: Store, runner_id: str) -> dict[str, Any]:
    with store._write() as db:
        if db.execute("UPDATE flow_runners SET revoked = 1 WHERE id = ?", (runner_id,)).rowcount == 0:
            raise NotFound(f"flow runner {runner_id}")
        return _runner_view(db.execute("SELECT * FROM flow_runners WHERE id = ?", (runner_id,)).fetchone())


def authenticate_runner(store: Store, token: str) -> dict[str, Any]:
    with store._write() as db:
        row = db.execute("SELECT * FROM flow_runners WHERE token_sha = ?", (_sha(token),)).fetchone()
        if row is None or row["revoked"]:
            raise Forbidden("unknown or revoked flow runner token")
        db.execute("UPDATE flow_runners SET last_seen_at = ? WHERE id = ?", (store._now(), row["id"]))
        return _runner_view(row)


def claim(store: Store, runner: dict[str, Any]) -> dict[str, Any] | None:
    """The oldest queued check for the runner's host, from a run still running. Its definition is verified
    against its approval first; one that fails is refused here and its run fails."""
    with store._write() as db:
        rows = db.execute(
            "SELECT c.* FROM flow_checks c JOIN flow_runs r ON r.id = c.run_id"
            " WHERE c.state = 'queued' AND c.host = ? AND r.status = 'running' ORDER BY c.created_at, c.id",
            (runner["host"],),
        ).fetchall()
        for check in rows:
            run = _run(db, check["run_id"])
            row = db.execute(
                "SELECT * FROM flow_definitions WHERE id = ?", (run["definition_id"],)
            ).fetchone()
            if row["state"] not in ("approved", "retired") or not _verified(row):
                why = (
                    f"the flow {row['name']} is {row['state']}, not approved"
                    if row["state"] not in ("approved", "retired")
                    else f"the flow {row['name']} changed after its approval"
                )
                _end_check(store, db, check, "refused", None, why, BROKER)
                _advance(store, db, run["id"])
                continue
            now = store._now()
            db.execute(
                "UPDATE flow_checks SET state = 'running', runner_id = ?, claimed_at = ? WHERE id = ?",
                (runner["id"], now, check["id"]),
            )
            _event(
                store,
                db,
                run,
                "check_claimed",
                Actor.service(f"runner:{runner['host']}"),
                {"check_id": check["id"], "step_id": check["step_id"], "attempt": check["attempt"]},
            )
            return {
                "check_id": check["id"],
                "run_id": run["id"],
                "step_id": check["step_id"],
                "attempt": check["attempt"],
                "host": check["host"],
                "definition": {
                    "id": row["id"],
                    "name": row["name"],
                    "state": row["state"],
                    "digest": row["digest"],
                    "approved_digest": row["approved_digest"],
                    "canonical": row["canonical"],
                },
            }
        return None


def _claimed(db: sqlite3.Connection, runner: dict[str, Any], check_id: str) -> sqlite3.Row:
    check: sqlite3.Row | None = db.execute("SELECT * FROM flow_checks WHERE id = ?", (check_id,)).fetchone()
    if check is None:
        raise NotFound(f"flow check {check_id}")
    if check["runner_id"] != runner["id"]:
        raise Forbidden("this check was claimed by another runner")
    if check["state"] != "running":
        raise Conflict(f"flow check {check_id} is {check['state']}")
    return check


def finish_check(
    store: Store, runner: dict[str, Any], check_id: str, exit_code: int | None, output: str, timed_out: bool
) -> dict[str, Any]:
    """A runner's result. It passes on exit 0 alone; the output is redacted and only its end is kept."""
    with store._write() as db:
        check = _claimed(db, runner, check_id)
        passed = exit_code == 0 and not timed_out
        text = _tail(redact(output), OUTPUT_KEEP)
        if timed_out:
            text += "\n[the check ran past its timeout and was stopped]"
        actor = Actor.service(f"runner:{runner['host']}")
        _end_check(store, db, check, "passed" if passed else "failed", exit_code, text, actor)
        _advance(store, db, check["run_id"])
        return _check_view(db.execute("SELECT * FROM flow_checks WHERE id = ?", (check_id,)).fetchone())


def refuse_check(store: Store, runner: dict[str, Any], check_id: str, reason: str) -> dict[str, Any]:
    """The runner would not run the check: its own verification of the definition failed. The run fails."""
    with store._write() as db:
        check = _claimed(db, runner, check_id)
        why = "the runner refused it: " + redact(reason)[:500]
        _end_check(store, db, check, "refused", None, why, Actor.service(f"runner:{runner['host']}"))
        _advance(store, db, check["run_id"])
        return _check_view(db.execute("SELECT * FROM flow_checks WHERE id = ?", (check_id,)).fetchone())


def _end_check(
    store: Store,
    db: sqlite3.Connection,
    check: sqlite3.Row,
    state: str,
    exit_code: int | None,
    output: str,
    actor: Actor,
) -> None:
    now = store._now()
    db.execute(
        "UPDATE flow_checks SET state = ?, exit_code = ?, output = ?, finished_at = ? WHERE id = ?",
        (state, exit_code, output, now, check["id"]),
    )
    run = _run(db, check["run_id"])
    _event(
        store,
        db,
        run,
        "check_finished",
        actor,
        {
            "check_id": check["id"],
            "step_id": check["step_id"],
            "attempt": check["attempt"],
            "state": state,
            "exit_code": exit_code,
            "output_tail": _tail(output, 600),
        },
    )
    if run["status"] != "running":
        return
    steps = _steps(db, run["id"])
    spec = {s["id"]: s for s in _spec(db, run)["steps"]}
    own = spec[check["step_id"]].get("of_task")
    if own is None:
        step = steps[check["step_id"]]
        if step["state"] == "running" and step["attempt"] == check["attempt"]:
            if state == "passed":
                _set_step(store, db, run, check["step_id"], "passed", detail=f"exit {exit_code}")
            else:
                _fail_step(store, db, run, check["step_id"], _check_why(state, exit_code, output))
        return
    task_step = steps[own]
    if task_step["state"] != "checking" or task_step["attempt"] != check["attempt"]:
        return  # a result from an attempt already settled
    if state == "passed":
        _set_step(store, db, run, check["step_id"], "passed", detail=f"exit {exit_code}")
        if all(_steps(db, run["id"])[c]["state"] == "passed" for c in spec[own]["checks"]):
            tasks.accept_for_flow(store, db, task_step["task_id"])
            _set_step(store, db, run, own, "passed", detail="its result passed its checks")
        return
    # One failed check settles the attempt: the rest of it leaves the queue.
    db.execute(
        "UPDATE flow_checks SET state = 'cancelled', finished_at = ? WHERE run_id = ? AND attempt = ?"
        " AND state IN ('queued', 'running') AND step_id IN (SELECT value FROM json_each(?))",
        (store._now(), run["id"], check["attempt"], json.dumps(spec[own]["checks"])),
    )
    why = _check_why(state, exit_code, output)
    if state == "refused" or task_step["attempt"] >= spec[own]["max_attempts"]:
        _fail_step(store, db, run, check["step_id"], why)
        _set_step(
            store,
            db,
            run,
            own,
            "failed",
            detail=f"check {check['step_id']} failed on attempt {task_step['attempt']}"
            f" of {spec[own]['max_attempts']}",
        )
        return
    attempt = task_step["attempt"] + 1
    text = (
        f"Task {reply_id(task_step['task_id'])} goes back to you: its check {check['step_id']} failed"
        f" ({why}). Attempt {attempt} of {spec[own]['max_attempts']}. Fix it and report the result again with"
        f" bridge_task_report. The check's output, from its end:\n{_tail(output, OUTPUT_TAIL)}"
    )
    if not tasks.reopen(store, db, task_step["task_id"], attempt, text):
        _set_step(store, db, run, own, "failed", detail="its assignee could not be told of the failed check")
        return
    for check_step in spec[own]["checks"]:
        _set_step(store, db, run, check_step, "pending", detail=f"attempt {check['attempt']}: {why}")
    _set_step(store, db, run, own, "running", attempt=attempt, detail=f"sent back: check {check['step_id']}")
    _event(
        store,
        db,
        run,
        "task_sent_back",
        BROKER,
        {"step_id": own, "task_id": task_step["task_id"], "attempt": attempt, "check": check["step_id"]},
    )


def _check_why(state: str, exit_code: int | None, output: str) -> str:
    if state == "refused":
        return output
    if exit_code is None:
        return "it did not exit normally"
    return f"exit {exit_code}"


def _check_view(row: sqlite3.Row, shown: Any = str) -> dict[str, Any]:
    return {
        "id": shown(row["id"]),
        "step_id": row["step_id"],
        "attempt": row["attempt"],
        "host": row["host"],
        "state": row["state"],
        "exit_code": row["exit_code"],
        "output": row["output"],
        "created_at": _at(row["created_at"]),
        "claimed_at": _at(row["claimed_at"]),
        "finished_at": _at(row["finished_at"]),
    }


# Gates


def decide_gate(
    store: Store, decider: str, run_id: str, step_id: str, decision: str, note: str | None
) -> dict[str, Any]:
    """The owner's decision at a gate. The caller has already established that an owner made it."""
    with store._write() as db:
        run = _run(db, run_id)
        step = db.execute(
            "SELECT * FROM flow_steps WHERE run_id = ? AND step_id = ?", (run["id"], step_id)
        ).fetchone()
        if step is None or step["kind"] != "gate":
            raise NotFound(f"no gate {step_id} in flow run {run_id}")
        if run["status"] != "running" or step["state"] != "waiting":
            raise Conflict(f"gate {step_id} is {step['state']} in a run that is {run['status']}")
        actor = Actor.user(store.owner)
        detail = ("approved" if decision == "approve" else "rejected") + (f": {note}" if note else "")
        _set_step(
            store,
            db,
            run,
            step_id,
            "passed" if decision == "approve" else "failed",
            actor,
            decision=decision,
            decided_by=decider,
            note=note,
            detail=detail,
        )
        _event(
            store, db, run, "gate_decided", actor, {"step_id": step_id, "decision": decision, "note": note}
        )
        _advance(store, db, run["id"])
        return _run_view(db, _run(db, run["id"]), str)


def set_gate_device(store: Store, device_id: str, allowed: bool) -> dict[str, Any]:
    with store._write() as db:
        if (
            db.execute(
                "UPDATE devices SET decides_gates = ? WHERE id = ?", (int(allowed), device_id)
            ).rowcount
            == 0
        ):
            raise NotFound(f"device {device_id}")
        row = db.execute("SELECT id, label, decides_gates FROM devices WHERE id = ?", (device_id,)).fetchone()
        return {"id": row["id"], "label": row["label"], "decides_gates": bool(row["decides_gates"])}


def gate_devices(store: Store) -> list[dict[str, Any]]:
    with store._read() as db:
        return [
            {
                "id": r["id"],
                "label": r["label"],
                "disabled": bool(r["disabled"]),
                "decides_gates": bool(r["decides_gates"]),
            }
            for r in db.execute("SELECT * FROM devices ORDER BY created_at, id")
        ]


def device_decides(store: Store, device_id: str) -> bool:
    with store._read() as db:
        row = db.execute("SELECT decides_gates FROM devices WHERE id = ?", (device_id,)).fetchone()
        return row is not None and bool(row["decides_gates"])


# Reading


def _run_view(db: sqlite3.Connection, run: sqlite3.Row, shown: Any) -> dict[str, Any]:
    definition_row = db.execute(
        "SELECT * FROM flow_definitions WHERE id = ?", (run["definition_id"],)
    ).fetchone()
    spec = json.loads(definition_row["canonical"])
    by_id = {s["id"]: s for s in spec["steps"]}
    steps = []
    for row in _steps(db, run["id"]).values():
        step = by_id[row["step_id"]]
        view: dict[str, Any] = {
            "id": row["step_id"],
            "kind": row["kind"],
            "state": row["state"],
            "needs": step["needs"],
            "attempt": row["attempt"],
            "detail": row["detail"],
        }
        if row["kind"] == "task":
            view["task_id"] = shown(row["task_id"]) if row["task_id"] else None
            view["max_attempts"] = step["max_attempts"]
            view["checks"] = step["checks"]
        elif row["kind"] == "check":
            view["host"] = step["host"]
            view["argv"] = step["argv"]
        elif row["kind"] == "gate":
            view["decision"] = row["decision"]
            view["decided_by"] = row["decided_by"]
            view["note"] = row["note"]
        steps.append(view)
    checks = [
        _check_view(c, shown)
        for c in db.execute(
            "SELECT * FROM flow_checks WHERE run_id = ? ORDER BY created_at, id", (run["id"],)
        )
    ]
    return {
        "id": shown(run["id"]),
        "flow": definition_row["name"],
        "definition_id": shown(definition_row["id"]),
        "digest": _labelled(definition_row["digest"]),
        "status": run["status"],
        "reason": run["reason"],
        "inputs": json.loads(run["inputs"]),
        "started_by": _party(db, run["started_by_kind"], run["started_by_id"]),
        "conversation_id": shown(run["conversation_id"]),
        "steps": steps,
        "checks": checks,
        "created_at": _at(run["created_at"]),
        "updated_at": _at(run["updated_at"]),
        "ended_at": _at(run["ended_at"]),
    }


def _events(db: sqlite3.Connection, run: sqlite3.Row) -> list[dict[str, Any]]:
    return [
        {
            "seq": e["seq"],
            "type": e["type"],
            "actor": {"kind": e["actor_kind"], "id": e["actor_id"]},
            "message_id": e["message_id"],
            "payload": json.loads(e["payload"]),
            "created_at": _at(e["created_at"]),
        }
        for e in db.execute(
            "SELECT * FROM events WHERE conversation_id = ? ORDER BY seq", (run["conversation_id"],)
        )
    ]


def owner_runs(store: Store, open_only: bool) -> list[dict[str, Any]]:
    with store._read() as db:
        where = "WHERE status = 'running' " if open_only else ""
        # nosemgrep: formatted-sql-query -- the WHERE clause is one of two constants
        rows = db.execute(
            f"SELECT * FROM flow_runs {where}ORDER BY created_at DESC, id LIMIT ?", (RUNS_LISTED,)
        )
        return [_run_view(db, row, str) for row in rows.fetchall()]


def owner_run(store: Store, run_id: str) -> dict[str, Any]:
    with store._read() as db:
        run = _run(db, run_id)
        return {**_run_view(db, run, str), "events": _events(db, run)}


def _readable(db: sqlite3.Connection, reader: Binding, run: sqlite3.Row) -> bool:
    if run["started_by_kind"] == "binding" and run["started_by_id"] == reader.id:
        return True
    return (
        db.execute(
            "SELECT 1 FROM flow_steps s JOIN tasks t ON t.id = s.task_id"
            " WHERE s.run_id = ? AND t.assignee_id = ?",
            (run["id"], reader.id),
        ).fetchone()
        is not None
    )


def session_run(store: Store, reader: Binding, run_id: str) -> dict[str, Any]:
    """A run for the session that started it or one working a task of it."""
    with store._read() as db:
        run = _run(db, run_id)
        if not _readable(db, reader, run):
            raise Forbidden("only the session that started a flow run, or one working a task of it, reads it")
        return _run_view(db, run, reply_id)


def session_overview(store: Store, reader: Binding) -> dict[str, Any]:
    """The flows a session may start and the runs it started, newest first."""
    with store._read() as db:
        startable = [
            {
                "name": row["name"],
                "description": json.loads(row["canonical"])["description"],
                "inputs": json.loads(row["canonical"])["inputs"],
                "digest": _labelled(row["digest"]),
            }
            for row in db.execute("SELECT * FROM flow_definitions WHERE state = 'approved' ORDER BY name")
        ]
        proposed = [
            {
                "id": reply_id(row["id"]),
                "name": row["name"],
                "state": row["state"],
                "digest": _labelled(row["digest"]),
            }
            for row in db.execute(
                "SELECT * FROM flow_definitions WHERE proposed_by_kind = 'binding' AND proposed_by_id = ?"
                " AND state IN ('proposed', 'rejected') ORDER BY created_at DESC LIMIT 20",
                (reader.id,),
            )
        ]
        runs = [
            {
                "id": reply_id(row["id"]),
                "flow": db.execute(
                    "SELECT name FROM flow_definitions WHERE id = ?", (row["definition_id"],)
                ).fetchone()[0],
                "status": row["status"],
                "reason": row["reason"],
                "created_at": _at(row["created_at"]),
            }
            for row in db.execute(
                "SELECT * FROM flow_runs WHERE started_by_kind = 'binding' AND started_by_id = ?"
                " ORDER BY created_at DESC LIMIT 20",
                (reader.id,),
            )
        ]
        return {"flows": startable, "proposed": proposed, "runs": runs}


# The sweep


def sweep(store: Store) -> int:
    """Start the scheduled runs that are due and put back in the queue a claimed check whose runner went
    silent past its timeout. Returns how many runs started."""
    started = 0
    with store._write() as db:
        now = store._now()
        for check in db.execute(
            "SELECT * FROM flow_checks WHERE state = 'running' AND claimed_at + timeout + ? < ?",
            (STALE_GRACE, now),
        ).fetchall():
            # The same runner can reclaim this attempt. Its old process must not be
            # able to finish the replacement with a late result or refusal.
            replacement = _new_id()
            db.execute(
                "UPDATE flow_checks SET id = ?, state = 'queued', runner_id = NULL, claimed_at = NULL"
                " WHERE id = ?",
                (replacement, check["id"]),
            )
            _event(
                store,
                db,
                _run(db, check["run_id"]),
                "check_requeued",
                BROKER,
                {
                    "check_id": check["id"],
                    "step_id": check["step_id"],
                    "replacement_check_id": replacement,
                    "why": "its runner did not report in time",
                },
            )
        for row in db.execute(
            "SELECT * FROM flow_definitions WHERE state = 'approved' AND next_run_at IS NOT NULL"
            " AND next_run_at <= ?",
            (now,),
        ).fetchall():
            schedule = json.loads(row["canonical"])["schedule"]
            db.execute(
                "UPDATE flow_definitions SET next_run_at = ? WHERE id = ?",
                (flowdef.Cron(schedule).next_after(now), row["id"]),
            )
            try:
                _start(store, db, row, Actor.service("schedule"), {})
                started += 1
            except BrokerError as refused:
                _tell_owner(
                    store,
                    db,
                    f"flow-schedule:{row['id']}:{int(now)}",
                    f"The scheduled flow {row['name']} did not start: {refused}",
                )
    return started
