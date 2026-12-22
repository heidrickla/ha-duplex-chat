"""Flows: definitions approved by digest, runs whose steps the broker enforces, checks a runner runs,
and gates only the owner decides."""

from __future__ import annotations

import calendar
import itertools
import sqlite3
import uuid
from collections.abc import Iterator
from datetime import UTC, datetime
from typing import Any

import pytest
from fastapi.testclient import TestClient

from duplex_broker import flowdef, flows
from duplex_broker.api import Settings, create_app
from duplex_broker.store import Actor, Invalid, NotFound, Store

CODE = "pair-me"
ENROLL = "enroll-me"
Headers = dict[str, str]
SEQ = itertools.count(1)

FLOW = """
name = "ship-fix"
description = "A fix, its tests, the owner's yes, and word back."

[inputs.repo]
description = "Which repository"
required = true

[[steps]]
id = "fix"
kind = "task"
to = "worker"
text = "Fix the bug in {repo}"
done_when = "the tests pass"
checks = ["tests"]
max_attempts = 3

[[steps]]
id = "tests"
kind = "check"
host = "builder"
argv = ["cargo", "test"]
cwd = "/work"
env = ["PATH"]
timeout = 60

[[steps]]
id = "ship"
kind = "gate"
needs = ["tests"]
text = "Ship the fix to {repo}?"

[[steps]]
id = "tell"
kind = "notify"
needs = ["ship"]
to = "boss"
text = "The fix to {repo} shipped."
"""


@pytest.fixture
def store() -> Iterator[Store]:
    s = Store(":memory:")
    yield s
    s.close()


@pytest.fixture
def client(store: Store) -> Iterator[TestClient]:
    app = create_app(store, Settings(pairing_code=CODE, enrollment_token=ENROLL))
    with TestClient(app) as c:
        yield c


def register(client: TestClient, title: str, tasks: bool = True) -> tuple[str, Headers]:
    r = client.post(
        "/api/adapter/register",
        headers={"authorization": f"Bearer {ENROLL}"},
        json={
            "provider": "claude",
            "native_id": uuid.uuid4().hex,
            "title": title,
            "workspace": "w",
            "endpoint_ref": "e",
            "capabilities": {"receive_messages": "verified", "send_modes": ["auto"], "tasks": tasks},
        },
    )
    assert r.status_code == 201, r.text
    body = r.json()
    return body["binding"]["id"], {"authorization": f"Bearer {body['token']}"}


def browser(client: TestClient) -> Headers:
    return {"x-csrf-token": client.post("/api/pair", json={"code": CODE}).json()["csrf"]}


def device(client: TestClient) -> tuple[str, Headers]:
    r = client.post("/api/device/enroll", json={"pairing_code": CODE, "device_name": "phone"})
    assert r.status_code in (200, 201), r.text
    return r.json()["id"], {"authorization": f"Bearer {r.json()['token']}"}


def runner(client: TestClient, owner: Headers, host: str = "builder") -> Headers:
    r = client.post("/api/flows/runners", json={"host": host}, headers=owner)
    assert r.status_code == 201, r.text
    return {"authorization": f"Bearer {r.json()['token']}"}


def claim(client: TestClient, headers: Headers) -> dict[str, Any]:
    r = client.post("/api/adapter/claim", headers=headers)
    assert r.status_code == 200, r.text
    body: dict[str, Any] = r.json()
    return body


def read_all(client: TestClient, headers: Headers) -> list[dict[str, Any]]:
    """Claim and mark read every delivery waiting for a session."""
    seen: list[dict[str, Any]] = []
    while True:
        claimed = client.post("/api/adapter/claim", headers=headers)
        if claimed.status_code == 204 or not claimed.content or claimed.json() is None:
            return seen
        body = claimed.json()
        if not body.get("delivery"):
            return seen
        delivery = body["delivery"]["id"]
        for state in ("accepted", "consumed"):
            moved = client.post(
                f"/api/adapter/deliveries/{delivery}/state", json={"state": state}, headers=headers
            )
            assert moved.status_code == 200, moved.text
        seen.append(body)


def approve(client: TestClient, owner: Headers, definition: dict[str, Any]) -> dict[str, Any]:
    r = client.post(
        f"/api/flows/definitions/{definition['id']}/approve",
        json={"digest": definition["digest"]},
        headers=owner,
    )
    assert r.status_code == 200, r.text
    body: dict[str, Any] = r.json()
    return body


def propose(client: TestClient, headers: Headers, source: str = FLOW) -> dict[str, Any]:
    r = client.post("/api/adapter/flows/definitions", json={"source": source}, headers=headers)
    assert r.status_code in (200, 201), r.text
    body: dict[str, Any] = r.json()
    return body


def run_check(client: TestClient, headers: Headers, exit_code: int, output: str = "") -> dict[str, Any]:
    claimed = client.post("/api/flow-runner/claim", headers=headers)
    assert claimed.status_code == 200, claimed.text
    job: dict[str, Any] = claimed.json()
    done = client.post(
        f"/api/flow-runner/checks/{job['check_id']}/result",
        json={"exit_code": exit_code, "output": output},
        headers=headers,
    )
    assert done.status_code == 200, done.text
    return job


def run_of(client: TestClient, owner: Headers, run_id: str) -> dict[str, Any]:
    r = client.get(f"/api/flows/runs/{run_id}", headers=owner)
    assert r.status_code == 200, r.text
    body: dict[str, Any] = r.json()
    return body


def states(run: dict[str, Any]) -> dict[str, str]:
    return {s["id"]: s["state"] for s in run["steps"]}


# Definitions


def test_a_definition_is_checked_and_filled_in() -> None:
    parsed = flowdef.parse(FLOW)
    tests = next(s for s in parsed["steps"] if s["id"] == "tests")
    assert tests["needs"] == ["fix"] and tests["of_task"] == "fix"
    assert parsed["inputs"]["repo"] == {"description": "Which repository", "required": True, "default": None}
    text = flowdef.canonical(parsed)
    assert flowdef.digest(text) == flowdef.digest(flowdef.canonical(flowdef.parse(FLOW + "\n# a comment\n")))


@pytest.mark.parametrize(
    ("source", "why"),
    [
        ('name = "x"\n[[steps]]\nid = "a"\nkind = "gate"\ntext = "t"\nneeds = ["a"]', "loop"),
        ('name = "x"\n[[steps]]\nid = "a"\nkind = "gate"\ntext = "t"\nneeds = ["b"]', "not a step"),
        ('name = "x"\n[[steps]]\nid = "a"\nkind = "check"\nhost = "h"\nargv = "ls -l"', "argv"),
        (
            'name = "x"\n[[steps]]\nid = "a"\nkind = "check"\nhost = "h"\nargv = ["ls"]\nshell = true',
            "unknown",
        ),
        (
            'name = "x"\n[[steps]]\nid = "a"\nkind = "check"\nhost = "h"\nargv = ["ls"]\ncwd = "work"',
            "absolute",
        ),
        ('name = "x"\n[[steps]]\nid = "a"\nkind = "check"\nhost = "h x"\nargv = ["ls"]', "host"),
        ('name = "x"\n[[steps]]\nid = "a"\nkind = "gate"\ntext = "{nope}"', "not an input"),
        ('name = "x"\n[[steps]]\nid = "a"\nkind = "fly"', "kind"),
        ('name = "x"\nschedule = "61 * * * *"\n[[steps]]\nid = "a"\nkind = "gate"\ntext = "t"', "range"),
        ('name = "x"\nschedule = "0 0 31 2 *"\n[[steps]]\nid = "a"\nkind = "gate"\ntext = "t"', "never"),
        (
            'name = "x"\nschedule = "0 * * * *"\n[inputs.r]\n'
            '[[steps]]\nid = "a"\nkind = "gate"\ntext = "{r}"',
            "defaults",
        ),
        (
            'name = "x"\n[[steps]]\nid = "t"\nkind = "task"\nto = "w"\ntext = "x"\ndone_when = "y"\n'
            'checks = ["c"]\n[[steps]]\nid = "g"\nkind = "gate"\ntext = "t"\n'
            '[[steps]]\nid = "c"\nkind = "check"\nhost = "h"\nargv = ["true"]\nneeds = ["g"]',
            "belongs to task",
        ),
    ],
)
def test_a_bad_definition_is_refused_with_its_reason(source: str, why: str) -> None:
    with pytest.raises(Invalid, match=why):
        flowdef.parse(source)


def test_a_check_s_cwd_is_absolute_on_either_kind_of_host() -> None:
    for cwd in ("/work", "C:\\\\work", "C:/work"):
        source = f'name = "x"\n[[steps]]\nid = "a"\nkind = "check"\nhost = "h"\nargv = ["ls"]\ncwd = "{cwd}"'
        assert flowdef.parse(source)["steps"][0]["cwd"] == cwd.replace("\\\\", "\\")


def _utc(at: float) -> datetime:
    return datetime.fromtimestamp(at, UTC).replace(tzinfo=None)


def test_a_schedule_names_the_next_minute_it_fires() -> None:
    at = calendar.timegm(datetime(2026, 12, 17, 10, 7).timetuple())
    cron = flowdef.Cron("*/15 9-17 * * 1-5")
    assert _utc(cron.next_after(at)) == datetime(2026, 12, 17, 10, 15)
    friday_night = calendar.timegm(datetime(2026, 12, 18, 17, 50).timetuple())
    assert _utc(cron.next_after(friday_night)) == datetime(2026, 12, 21, 9, 0)
    assert _utc(flowdef.Cron("0 6 1 * 0").next_after(at)) == datetime(2026, 12, 20, 6, 0)


# The whole flow


def test_a_flow_runs_its_task_check_gate_and_notice_and_sends_the_task_back_once(client: TestClient) -> None:
    owner = browser(client)
    boss, boss_h = register(client, "boss")
    worker, worker_h = register(client, "worker")
    definition = propose(client, boss_h)
    assert definition["state"] == "proposed" and definition["digest"].startswith("sha256:")
    assert propose(client, boss_h)["id"] == definition["id"]  # the same text is the same proposal

    # Nothing starts before the owner approves, and a session cannot approve.
    refused = client.post(
        "/api/adapter/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=boss_h
    )
    assert refused.status_code == 403 and "approval" in refused.json()["detail"]
    by_session = client.post(
        f"/api/flows/definitions/{definition['id']}/approve",
        json={"digest": definition["digest"]},
        headers=boss_h,
    )
    assert by_session.status_code == 403
    wrong = client.post(
        f"/api/flows/definitions/{definition['id']}/approve",
        json={"digest": "sha256:" + "0" * 64},
        headers=owner,
    )
    assert wrong.status_code == 409
    assert approve(client, owner, definition)["state"] == "approved"
    checker = runner(client, owner)
    elsewhere = runner(client, owner, host="other")

    started = client.post(
        "/api/adapter/flows/start", json={"name": "ship-fix", "inputs": {"repo": "duplex"}}, headers=boss_h
    )
    assert started.status_code == 201, started.text
    run_id = started.json()["id"]
    run = run_of(client, owner, run_id)
    assert states(run) == {"fix": "running", "tests": "pending", "ship": "pending", "tell": "pending"}
    task_id = next(s["task_id"] for s in run["steps"] if s["id"] == "fix")

    # The worker gets the task; the runner has nothing until it reports.
    assigned = read_all(client, worker_h)
    assert [m["message"]["notice"]["kind"] for m in assigned] == ["task_assigned"]
    assert "Fix the bug in duplex" in assigned[0]["message"]["text"]
    assert client.post("/api/flow-runner/claim", headers=checker).status_code == 204
    cancel = client.post(f"/api/adapter/tasks/{task_id}/cancel", headers=worker_h)
    assert cancel.status_code == 403  # the flow is the requester; no session cancels its task

    # Done, but the check fails: the task goes back with the check's output.
    reported = client.post(
        f"/api/adapter/tasks/{task_id}/report", json={"outcome": "done", "result": "fixed"}, headers=worker_h
    )
    assert reported.status_code == 200
    assert states(run_of(client, owner, run_id))["fix"] == "checking"
    assert client.post("/api/flow-runner/claim", headers=elsewhere).status_code == 204  # not its host
    job = run_check(client, checker, 101, "test result: FAILED. 1 failed\ntoken=ghp_" + "a" * 36)
    assert job["definition"]["digest"] == definition["digest"].removeprefix("sha256:")
    assert job["step_id"] == "tests" and job["attempt"] == 1
    run = run_of(client, owner, run_id)
    assert states(run)["fix"] == "running" and run["steps"][0]["attempt"] == 2
    assert "ghp_" not in run["checks"][0]["output"]
    rework = read_all(client, worker_h)
    assert [m["message"]["notice"]["kind"] for m in rework] == ["task_rework"]
    assert "1 failed" in rework[0]["message"]["text"] and "Attempt 2 of 3" in rework[0]["message"]["text"]

    # Reported again, the check passes, and the gate waits for the owner alone.
    client.post(
        f"/api/adapter/tasks/{task_id}/report", json={"outcome": "done", "result": "fixed"}, headers=worker_h
    )
    assert run_check(client, checker, 0, "ok")["attempt"] == 2
    run = run_of(client, owner, run_id)
    assert states(run) == {"fix": "passed", "tests": "passed", "ship": "waiting", "tell": "pending"}
    gate = f"/api/flows/runs/{run_id}/gates/ship"
    assert client.post(gate, json={"decision": "approve"}, headers=boss_h).status_code == 403
    assert client.post(gate, json={"decision": "approve"}, headers=checker).status_code == 403
    device_id, phone = device(client)
    assert client.post(gate, json={"decision": "approve"}, headers=phone).status_code == 403
    allow = client.post(f"/api/flows/gate-devices/{device_id}", json={"decides_gates": True}, headers=phone)
    assert allow.status_code == 403  # a device cannot allow itself
    allowed = client.post(f"/api/flows/gate-devices/{device_id}", json={"decides_gates": True}, headers=owner)
    assert allowed.status_code == 200 and allowed.json()["decides_gates"] is True
    as_session = {**phone, "estate-client": "claude", "estate-orch": "s1"}
    assert client.post(gate, json={"decision": "approve"}, headers=as_session).status_code == 403
    decided = client.post(gate, json={"decision": "approve", "note": "go"}, headers=phone)
    assert decided.status_code == 200, decided.text
    assert decided.json()["status"] == "done"
    assert states(decided.json()) == dict.fromkeys(("fix", "tests", "ship", "tell"), "passed")

    # The notice reached the boss, who also hears the run ended; the task's result is the flow's.
    told = read_all(client, boss_h)
    kinds = [m["message"]["notice"]["kind"] for m in told]
    assert kinds == ["flow_notify", "flow_ended"], kinds
    assert told[0]["message"]["text"] == "[flow ship-fix] The fix to duplex shipped."
    task = client.get(f"/api/tasks/{task_id}", headers=owner).json()
    assert task["status"] == "result_available" and task["delivered_at"] is not None
    events = [e["type"] for e in run_of(client, owner, run_id)["events"] if e["type"].startswith("flow.")]
    assert events[0] == "flow.started" and events[-1] == "flow.ended"
    assert "flow.task_sent_back" in events and "flow.gate_decided" in events
    assert client.get(f"/api/adapter/flows/runs/{run_id}", headers=boss_h).status_code == 200
    _, stranger_h = register(client, "stranger")
    assert client.get(f"/api/adapter/flows/runs/{run_id}", headers=stranger_h).status_code == 403
    overview = client.get("/api/adapter/flows", headers=boss_h).json()
    assert [f["name"] for f in overview["flows"]] == ["ship-fix"] and overview["runs"][0]["status"] == "done"
    assert boss and worker


def test_the_last_attempt_failing_fails_the_run_and_a_rejected_gate_fails_it_too(client: TestClient) -> None:
    owner = browser(client)
    _, boss_h = register(client, "boss")
    _, worker_h = register(client, "worker")
    approve(client, owner, propose(client, boss_h, FLOW.replace("max_attempts = 3", "max_attempts = 1")))
    checker = runner(client, owner)
    run_id = client.post(
        "/api/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=owner
    ).json()["id"]
    task_id = run_of(client, owner, run_id)["steps"][0]["task_id"]
    client.post(
        f"/api/adapter/tasks/{task_id}/report", json={"outcome": "done", "result": "x"}, headers=worker_h
    )
    run_check(client, checker, 1, "boom")
    run = run_of(client, owner, run_id)
    assert run["status"] == "failed" and "tests" in run["reason"]
    assert states(run) == {"fix": "failed", "tests": "failed", "ship": "cancelled", "tell": "cancelled"}

    run_id = client.post(
        "/api/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=owner
    ).json()["id"]
    task_id = run_of(client, owner, run_id)["steps"][0]["task_id"]
    client.post(
        f"/api/adapter/tasks/{task_id}/report", json={"outcome": "done", "result": "x"}, headers=worker_h
    )
    run_check(client, checker, 0)
    rejected = client.post(f"/api/flows/runs/{run_id}/gates/ship", json={"decision": "reject"}, headers=owner)
    assert rejected.json()["status"] == "failed" and states(rejected.json())["ship"] == "failed"


def test_a_cancelled_run_cancels_its_task_and_its_assignee_hears(client: TestClient) -> None:
    owner = browser(client)
    _, boss_h = register(client, "boss")
    _, worker_h = register(client, "worker")
    approve(client, owner, propose(client, boss_h))
    run_id = client.post(
        "/api/adapter/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=boss_h
    ).json()["id"]
    read_all(client, worker_h)
    cancelled = client.post(f"/api/flows/runs/{run_id}/cancel", json={"note": "not now"}, headers=owner)
    assert cancelled.json()["status"] == "cancelled"
    assert [m["message"]["notice"]["kind"] for m in read_all(client, worker_h)] == ["task_cancelled"]
    assert client.post(f"/api/flows/runs/{run_id}/cancel", headers=owner).status_code == 409


def test_a_definition_changed_after_its_approval_is_refused_before_it_runs(
    client: TestClient, store: Store
) -> None:
    owner = browser(client)
    _, boss_h = register(client, "boss")
    _, worker_h = register(client, "worker")
    definition = approve(client, owner, propose(client, boss_h))
    checker = runner(client, owner)
    run_id = client.post(
        "/api/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=owner
    ).json()["id"]
    task_id = run_of(client, owner, run_id)["steps"][0]["task_id"]
    with store._write() as db:
        db.execute(
            "UPDATE flow_definitions SET canonical = replace(canonical, '\"cargo\"', '\"rm\"') WHERE id = ?",
            (definition["id"],),
        )
    client.post(
        f"/api/adapter/tasks/{task_id}/report", json={"outcome": "done", "result": "x"}, headers=worker_h
    )
    assert client.post("/api/flow-runner/claim", headers=checker).status_code == 204
    run = run_of(client, owner, run_id)
    assert run["status"] == "failed" and run["checks"][0]["state"] == "refused"
    assert "changed after its approval" in run["checks"][0]["output"]
    # And the name no longer starts.
    again = client.post("/api/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=owner)
    assert again.status_code == 409


def test_a_new_version_needs_approval_and_retires_the_old_one(client: TestClient) -> None:
    owner = browser(client)
    _, boss_h = register(client, "boss")
    register(client, "worker")
    first = approve(client, owner, propose(client, boss_h))
    second = propose(client, boss_h, FLOW.replace("cargo", "make"))
    assert second["id"] != first["id"] and second["state"] == "proposed"
    started = client.post(
        "/api/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=owner
    )
    assert started.json()["digest"] == first["digest"]  # the approved version still runs
    approve(client, owner, second)
    listed = {d["id"]: d["state"] for d in client.get("/api/flows/definitions", headers=owner).json()}
    assert listed == {first["id"]: "retired", second["id"].replace("-", ""): "approved"}
    revoked = client.post(f"/api/flows/definitions/{second['id']}/revoke", headers=owner)
    assert revoked.json()["state"] == "revoked"
    assert (
        client.post(
            "/api/flows/start", json={"name": "ship-fix", "inputs": {"repo": "r"}}, headers=owner
        ).status_code
        == 404
    )


@pytest.mark.parametrize("refuse", [False, True])
def test_a_silent_runner_cannot_finish_or_refuse_its_replacement(refuse: bool) -> None:
    now = [1_800_000_000.0]
    timed = Store(":memory:", now=lambda: now[0])
    try:
        source = 'name = "c"\n[[steps]]\nid = "a"\nkind = "check"\nhost = "h"\nargv = ["true"]\ntimeout = 10'
        view, _ = flows.propose(timed, Actor.user("owner"), source)
        flows.approve(timed, "owner", view["id"], view["digest"], None)
        found, _ = flows.issue_runner(timed, "h")
        run = flows.start(timed, Actor.user("owner"), "c", {})
        job = flows.claim(timed, found)
        assert job is not None
        now[0] += 10 + flows.STALE_GRACE + 1
        flows.sweep(timed)
        again = flows.claim(timed, found)
        assert again is not None
        assert (again["run_id"], again["step_id"], again["attempt"]) == (run["id"], "a", job["attempt"])
        with pytest.raises(NotFound):
            flows.finish_check(timed, found, job["check_id"], 0, "late success", False)
        with pytest.raises(NotFound):
            flows.refuse_check(timed, found, job["check_id"], "late refusal")
        assert again["check_id"] != job["check_id"]
        current = flows.owner_run(timed, run["id"])
        assert current["status"] == "running" and current["checks"][0]["state"] == "running"
        (handoff,) = [e["payload"] for e in current["events"] if e["type"] == "flow.check_requeued"]
        assert handoff["check_id"] == job["check_id"] and handoff["replacement_check_id"] == again["check_id"]
        if refuse:
            flows.refuse_check(timed, found, again["check_id"], "digest mismatch")
            ended = flows.owner_run(timed, run["id"])
            assert ended["status"] == "failed" and "refused" in ended["reason"]
        else:
            flows.finish_check(timed, found, again["check_id"], 0, "current success", False)
            assert flows.owner_run(timed, run["id"])["status"] == "done"
    finally:
        timed.close()


def test_a_scheduled_flow_starts_itself(store: Store) -> None:
    now = [float(calendar.timegm(datetime(2026, 12, 17, 5, 59).timetuple()))]
    timed = Store(":memory:", now=lambda: now[0])
    try:
        source = (
            'name = "daily"\nschedule = "0 6 * * *"\n[[steps]]\nid = "n"\nkind = "notify"\ntext = "morning"'
        )
        view, _ = flows.propose(timed, Actor.user("owner"), source)
        approved = flows.approve(timed, "owner", view["id"], view["digest"], None)
        assert approved["next_run_at"] == "2026-12-17T06:00:00Z"
        assert flows.sweep(timed) == 0
        now[0] += 120
        assert flows.sweep(timed) == 1
        runs = flows.owner_runs(timed, False)
        assert runs[0]["status"] == "done" and runs[0]["started_by"] == {"kind": "service", "id": "schedule"}
        assert flows.definition(timed, view["id"])["next_run_at"] == "2026-12-18T06:00:00Z"
    finally:
        timed.close()


def test_schema_27_adds_the_flow_tables(tmp_path: Any) -> None:
    path = tmp_path / "broker.db"
    Store(path).close()
    with sqlite3.connect(path) as db:
        tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type = 'table'")}
        columns = {r[1] for r in db.execute("PRAGMA table_info(devices)")}
    db.close()
    assert {"flow_definitions", "flow_runs", "flow_steps", "flow_checks", "flow_runners"} <= tables
    assert "decides_gates" in columns
    assert next(SEQ) >= 1
