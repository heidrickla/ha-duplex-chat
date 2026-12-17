"""A flow definition: its TOML form, the checks it must pass, its canonical form and digest, and its schedule.

The canonical form is the definition as JSON with every default filled in, keys sorted and no spaces. Its
SHA-256 is the digest the owner approves, and a flow runner hashes the same text again before it runs a check,
so a definition that changed after its approval is refused wherever it is read.
"""

from __future__ import annotations

import calendar
import hashlib
import json
import re
import tomllib
from datetime import UTC, datetime, timedelta
from pathlib import PurePosixPath, PureWindowsPath
from typing import Any

from .store import Invalid

MAX_SOURCE = 64 * 1024
MAX_STEPS = 50
MAX_INPUTS = 20
MAX_INPUT_CHARS = 2000
MAX_ATTEMPTS = 10
DEFAULT_ATTEMPTS = 3
DEFAULT_TIMEOUT = 300
MAX_TIMEOUT = 3600
NAME = re.compile(r"[a-z][a-z0-9_-]{0,63}\Z")
STEP_ID = re.compile(r"[a-z][a-z0-9_-]{0,39}\Z")
INPUT_NAME = re.compile(r"[a-z][a-z0-9_]{0,39}\Z")
HOST = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}\Z")
ENV_NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]{0,63}\Z")
PLACEHOLDER = re.compile(r"\{([a-z][a-z0-9_]*)\}")
KINDS = ("task", "check", "gate", "notify")
SELECTOR_KEYS = ("name", "provider", "workspace", "role")
OWNER = "owner"


def _absolute(path: str) -> bool:
    """An absolute path on the runner's host: `/...`, or a drive's `C:\\...` or `C:/...`."""
    return PurePosixPath(path).is_absolute() or PureWindowsPath(path).is_absolute()


def _text(where: str, value: Any, limit: int, *, required: bool = True) -> str:
    if value is None and not required:
        return ""
    if not isinstance(value, str) or (required and not value.strip()):
        raise Invalid(f"{where} must be a non-empty string")
    if len(value) > limit:
        raise Invalid(f"{where} is over {limit} characters")
    return value


def _keys(where: str, table: dict[str, Any], allowed: tuple[str, ...]) -> None:
    unknown = sorted(set(table) - set(allowed))
    if unknown:
        raise Invalid(f"{where} has unknown keys: {', '.join(unknown)}")


def _selector(where: str, value: Any, *, owner_allowed: bool) -> dict[str, str] | str:
    """Who a step addresses: `owner` (notify only), a session's title or id as a string, or a table of
    name, provider, workspace and role that a session must all match."""
    if isinstance(value, str):
        if owner_allowed and value == OWNER:
            return OWNER
        return {"name": _text(where, value, 200)}
    if not isinstance(value, dict) or not value:
        raise Invalid(f"{where} must be a session's title, or a table of {', '.join(SELECTOR_KEYS)}")
    _keys(where, value, SELECTOR_KEYS)
    return {key: _text(f"{where}.{key}", value[key], 1000) for key in SELECTOR_KEYS if key in value}


def _placeholders(where: str, text: str, inputs: dict[str, Any]) -> None:
    for name in PLACEHOLDER.findall(text):
        if name not in inputs:
            raise Invalid(f"{where} names {{{name}}}, which is not an input")


def _step(raw: Any, index: int, inputs: dict[str, Any]) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise Invalid(f"steps[{index}] must be a table")
    step_id = raw.get("id")
    if not isinstance(step_id, str) or not STEP_ID.fullmatch(step_id):
        raise Invalid(f"steps[{index}].id must be lowercase letters, digits, - and _, starting with a letter")
    where = f"step {step_id}"
    kind = raw.get("kind")
    if kind not in KINDS:
        raise Invalid(f"{where}: kind must be one of {', '.join(KINDS)}")
    needs = raw.get("needs", [])
    if not isinstance(needs, list) or not all(isinstance(n, str) for n in needs):
        raise Invalid(f"{where}: needs must be a list of step ids")
    step: dict[str, Any] = {"id": step_id, "kind": kind, "needs": list(dict.fromkeys(needs))}
    if kind == "task":
        _keys(where, raw, ("id", "kind", "needs", "to", "text", "done_when", "checks", "max_attempts"))
        step["to"] = _selector(f"{where}: to", raw.get("to"), owner_allowed=False)
        step["text"] = _text(f"{where}: text", raw.get("text"), 20000)
        step["done_when"] = _text(f"{where}: done_when", raw.get("done_when"), 2000)
        _placeholders(where, step["text"] + step["done_when"], inputs)
        checks = raw.get("checks", [])
        if not isinstance(checks, list) or not all(isinstance(c, str) for c in checks):
            raise Invalid(f"{where}: checks must be a list of check step ids")
        step["checks"] = list(dict.fromkeys(checks))
        attempts = raw.get("max_attempts", DEFAULT_ATTEMPTS)
        if not isinstance(attempts, int) or isinstance(attempts, bool) or not 1 <= attempts <= MAX_ATTEMPTS:
            raise Invalid(f"{where}: max_attempts must be from 1 to {MAX_ATTEMPTS}")
        step["max_attempts"] = attempts
    elif kind == "check":
        _keys(where, raw, ("id", "kind", "needs", "host", "argv", "cwd", "env", "timeout"))
        host = raw.get("host")
        if not isinstance(host, str) or not HOST.fullmatch(host):
            raise Invalid(f"{where}: host must be a host name")
        argv = raw.get("argv")
        if (
            not isinstance(argv, list)
            or not argv
            or not all(isinstance(a, str) for a in argv)
            or not argv[0].strip()
            or len(argv) > 200
            or sum(len(a) for a in argv) > 20000
        ):
            raise Invalid(
                f"{where}: argv must be a non-empty list of strings (a command, never a shell line)"
            )
        step.update(host=host, argv=list(argv))
        cwd = raw.get("cwd")
        if cwd is not None and (not isinstance(cwd, str) or not _absolute(cwd)):
            raise Invalid(f"{where}: cwd must be an absolute path")
        step["cwd"] = cwd
        env = raw.get("env", [])
        if not isinstance(env, list) or not all(isinstance(e, str) and ENV_NAME.fullmatch(e) for e in env):
            raise Invalid(f"{where}: env must be a list of variable names the runner passes through")
        step["env"] = sorted(set(env))
        timeout = raw.get("timeout", DEFAULT_TIMEOUT)
        if not isinstance(timeout, int) or isinstance(timeout, bool) or not 1 <= timeout <= MAX_TIMEOUT:
            raise Invalid(f"{where}: timeout must be from 1 to {MAX_TIMEOUT} seconds")
        step["timeout"] = timeout
    elif kind == "gate":
        _keys(where, raw, ("id", "kind", "needs", "text"))
        step["text"] = _text(f"{where}: text", raw.get("text"), 2000)
        _placeholders(where, step["text"], inputs)
    else:
        _keys(where, raw, ("id", "kind", "needs", "to", "text"))
        step["to"] = _selector(f"{where}: to", raw.get("to", OWNER), owner_allowed=True)
        step["text"] = _text(f"{where}: text", raw.get("text"), 4000)
        _placeholders(where, step["text"], inputs)
    return step


def _inputs(raw: Any) -> dict[str, Any]:
    if raw is None:
        return {}
    if not isinstance(raw, dict) or len(raw) > MAX_INPUTS:
        raise Invalid(f"inputs must be a table of at most {MAX_INPUTS} inputs")
    inputs: dict[str, Any] = {}
    for name, spec in raw.items():
        if not INPUT_NAME.fullmatch(name):
            raise Invalid(f"input {name!r} must be lowercase letters, digits and _")
        if not isinstance(spec, dict):
            raise Invalid(f"input {name} must be a table")
        _keys(f"input {name}", spec, ("description", "required", "default"))
        default = spec.get("default")
        if default is not None:
            default = _text(f"input {name}: default", default, MAX_INPUT_CHARS, required=False)
        required = spec.get("required", default is None)
        if not isinstance(required, bool):
            raise Invalid(f"input {name}: required must be true or false")
        inputs[name] = {
            "description": _text(f"input {name}: description", spec.get("description"), 500, required=False),
            "required": required,
            "default": default,
        }
    return inputs


def _order(steps: list[dict[str, Any]]) -> None:
    """Every `needs` names a step, a task's checks are its own check steps, and nothing waits on itself."""
    by_id: dict[str, dict[str, Any]] = {}
    for step in steps:
        if step["id"] in by_id:
            raise Invalid(f"two steps are named {step['id']}")
        by_id[step["id"]] = step
    owner: dict[str, str] = {}
    for step in steps:
        for need in step["needs"]:
            if need not in by_id:
                raise Invalid(f"step {step['id']} needs {need}, which is not a step")
        for check in step.get("checks", []):
            target = by_id.get(check)
            if target is None or target["kind"] != "check":
                raise Invalid(f"step {step['id']}: checks names {check}, which is not a check step")
            if check in owner:
                raise Invalid(f"check {check} is listed by both {owner[check]} and {step['id']}")
            owner[check] = step["id"]
    for check, task in owner.items():
        # A task's check runs when the task reports done, so it waits on the task and on nothing else.
        if not by_id[check]["needs"]:
            by_id[check]["needs"] = [task]
        if by_id[check]["needs"] != [task]:
            raise Invalid(f"check {check} belongs to task {task}, so its needs must be [{task!r}] alone")
        by_id[check]["of_task"] = task
    state: dict[str, int] = {}

    def visit(step_id: str, path: tuple[str, ...]) -> None:
        if state.get(step_id) == 2:
            return
        if state.get(step_id) == 1:
            raise Invalid("steps wait on each other in a loop: " + " -> ".join((*path, step_id)))
        state[step_id] = 1
        for need in by_id[step_id]["needs"]:
            visit(need, (*path, step_id))
        state[step_id] = 2

    for step in steps:
        visit(step["id"], ())


def parse(source: str) -> dict[str, Any]:
    """The definition a TOML text holds, checked and with every default filled in."""
    if len(source.encode()) > MAX_SOURCE:
        raise Invalid(f"a flow definition is at most {MAX_SOURCE} bytes")
    try:
        raw = tomllib.loads(source)
    except tomllib.TOMLDecodeError as exc:
        raise Invalid(f"not TOML: {exc}") from exc
    _keys("the definition", raw, ("name", "description", "inputs", "steps", "schedule"))
    name = raw.get("name")
    if not isinstance(name, str) or not NAME.fullmatch(name):
        raise Invalid("name must be lowercase letters, digits, - and _, starting with a letter")
    inputs = _inputs(raw.get("inputs"))
    steps_raw = raw.get("steps")
    if not isinstance(steps_raw, list) or not steps_raw or len(steps_raw) > MAX_STEPS:
        raise Invalid(f"steps must be a list of 1 to {MAX_STEPS} tables ([[steps]])")
    steps = [_step(s, i, inputs) for i, s in enumerate(steps_raw)]
    _order(steps)
    schedule = raw.get("schedule")
    if schedule is not None:
        schedule = _text("schedule", schedule, 100)
        Cron(schedule).next_after(0)
        missing = [n for n, spec in inputs.items() if spec["required"] and spec["default"] is None]
        if missing:
            raise Invalid(f"a scheduled flow starts with defaults, and {', '.join(missing)} has none")
    return {
        "name": name,
        "description": _text("description", raw.get("description"), 2000, required=False),
        "schedule": schedule,
        "inputs": inputs,
        "steps": steps,
    }


def canonical(definition: dict[str, Any]) -> str:
    return json.dumps(definition, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def digest(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()


def substitute(text: str, values: dict[str, str]) -> str:
    """`{input}` replaced by its value. Only task, gate and notify texts take inputs; a check's argv, cwd and
    env never do, so what runs is exactly what the owner approved."""
    return PLACEHOLDER.sub(lambda m: values.get(m.group(1), m.group(0)), text)


def resolve_inputs(definition: dict[str, Any], given: dict[str, Any]) -> dict[str, str]:
    inputs: dict[str, Any] = definition["inputs"]
    unknown = sorted(set(given) - set(inputs))
    if unknown:
        raise Invalid(f"{definition['name']} takes no input named {', '.join(unknown)}")
    values: dict[str, str] = {}
    for name, spec in inputs.items():
        value = given.get(name, spec["default"])
        if value is None:
            if spec["required"]:
                raise Invalid(f"{definition['name']} needs the input {name}")
            value = ""
        values[name] = _text(f"input {name}", value, MAX_INPUT_CHARS, required=False)
    return values


# Schedules


class Cron:
    """Five cron fields (minute, hour, day of month, month, day of week) in UTC, with `*`, lists, ranges
    and steps. As in cron, when both day fields are restricted a day matching either one runs."""

    RANGES = ((0, 59), (0, 23), (1, 31), (1, 12), (0, 7))

    def __init__(self, expression: str) -> None:
        fields = expression.split()
        if len(fields) != 5:
            raise Invalid("schedule must be five cron fields: minute hour day-of-month month day-of-week")
        sets = [self._field(f, low, high) for f, (low, high) in zip(fields, self.RANGES, strict=True)]
        self.minutes, self.hours, self.days, self.months, weekdays = sets
        self.weekdays = {d % 7 for d in weekdays}
        self.any_day = fields[2] == "*"
        self.any_weekday = fields[4] == "*"

    @staticmethod
    def _field(text: str, low: int, high: int) -> set[int]:
        values: set[int] = set()
        for part in text.split(","):
            match = re.fullmatch(r"(\*|\d+(?:-\d+)?)(?:/(\d+))?", part)
            if match is None:
                raise Invalid(f"schedule field {text!r} is not cron syntax")
            span, step = match.group(1), int(match.group(2) or 1)
            if span == "*":
                first, last = low, high
            elif "-" in span:
                first, last = (int(v) for v in span.split("-"))
            else:
                first = last = int(span)
                if match.group(2):
                    last = high
            if not (low <= first <= last <= high) or step < 1:
                raise Invalid(f"schedule field {text!r} is out of range {low}-{high}")
            values.update(range(first, last + 1, step))
        return values

    def _day(self, day: datetime) -> bool:
        if day.month not in self.months:
            return False
        dom = day.day in self.days
        dow = (day.weekday() + 1) % 7 in self.weekdays  # cron counts Sunday as 0
        if self.any_day and self.any_weekday:
            return True
        if self.any_day:
            return dow
        if self.any_weekday:
            return dom
        return dom or dow

    def next_after(self, at: float) -> float:
        """The first scheduled minute after `at`, as a Unix time."""
        start = datetime.fromtimestamp(at, UTC).replace(second=0, microsecond=0) + timedelta(minutes=1)
        day = start.replace(hour=0, minute=0)
        for _ in range(366 * 5):
            if self._day(day):
                for hour in sorted(self.hours):
                    for minute in sorted(self.minutes):
                        moment = day.replace(hour=hour, minute=minute)
                        if moment >= start:
                            return float(calendar.timegm(moment.timetuple()))
            day += timedelta(days=1)
        raise Invalid("schedule never fires")
