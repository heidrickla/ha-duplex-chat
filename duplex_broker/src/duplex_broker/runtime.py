"""The runtime contract, the broker's half: breaches of the clauses a session adapter rests on.

A clause is one named thing the adapter relies on in Claude Code or Codex (`codex.queue.flags`,
`claude.record.status`, ...); the adapter checks its own and the broker owns `delivery.wake_to_read`. A
breach is one clause failing on one runtime version as one check saw it: the start check (registration
probes, and adapters that cannot bind) or the run check (wake and watch reports, and the broker's own
sweep).

One predicate, `dominates`, decides which sighting may move a breach: the adapter's own verdict or probe,
from the breach's own check, by an adapter at or past the breach's reach. A pass fixes or closes a breach
only when it dominates, a breach sighting that dominates is what confirms it, raises the newest adapter
that showed it and makes a guess certain, and nothing else moves them.

One transition function owns a breach's lifecycle: open, then fixed in an adapter version, then closed;
a fixed breach shown again by a dominating sighting reopens as a new episode, which confirms afresh. Each
transition is counted and announced once. A fix of a certain breach sets an adapter floor for that clause
and version; a guess is closed with no floor. A fixed breach closes once no live session runs an adapter
below its floor, and the floor stays until the owner drops it.

Holds are computed, never stored (`store.runtime_hold`): a session is held while its adapter is below a
floor, or while an open breach from an adapter's own verdict holds it, which is first only the sessions
that reported it and then the whole version once a second session confirms it. Faults, correlated reads
and stale busy records are guesses: logged, posted and flagged, holding nothing. Faults, run-time passes
and the unbound-report rate limit live in memory under one lock.
"""

from __future__ import annotations

import json
import re
import sqlite3
import threading
from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, replace
from typing import Any

from .redact import redact
from .store import (
    BROKER_BINDING_ID,
    FAILED_STATES,
    READ_STATES,
    REREGISTERED,
    RUNTIME_KEYS,
    Actor,
    Binding,
    Conflict,
    Invalid,
    NotFound,
    Store,
    _new_id,
    adapter_version,
    runtime_hold,
    runtime_of,
    utc_iso,
    version_key,
)
from .waker import LIVE_SECONDS

BROKER = Actor.binding(BROKER_BINDING_ID)
NAMES = {"claude": "Claude Code", "codex": "Codex", "grok": "Grok"}
# The providers whose live sessions a runtime's breach is flagged to: a Claude Code breach to Codex and the
# other way, and a breach of any other runtime (Grok) to either orchestrator provider.
OTHER = {"claude": ("codex",), "codex": ("claude",)}
FLAG_TO = ("claude", "codex")
# The clauses each runtime's adapter checks and reports; the broker owns WAKE_TO_READ.
CLAUSES = {
    "claude": frozenset(
        {
            "claude.inbox.accepts",
            "claude.record.status",
            "claude.transcript.turn_end",
            "claude.transcript.limit",
        }
    ),
    "codex": frozenset(
        {
            "codex.queue.flags",
            "codex.queue.stderr",
            "codex.queue.drains",
            "codex.rollout.turn_events",
            "codex.rollout.rate_limits",
        }
    ),
    "grok": frozenset({"grok.mcp.session_env", "grok.events.turn_events"}),
}
WAKE_TO_READ = "delivery.wake_to_read"
RECORD_STATUS = "claude.record.status"
START, RUN = "start", "run"
CERTAIN_SOURCES = ("adapter", "probe")  # the adapter's own verdict; only its sightings carry a reporter
OWN_SOURCE = {"start": "probe", "run": "adapter"}  # what an adapter's own sighting from each check is
# Clauses whose breach is an inference from absence (something that did not happen in time), so even the
# adapter's own report of it is a guess: it holds no session, and one passing report closes it.
INFERRED = frozenset({"codex.queue.drains"})
UNBOUND = "unbound"  # the reporter of an adapter that cannot bind
# The lifecycle: (from, to). "new" is a breach before its first transition.
TRANSITIONS = frozenset(
    {("new", "open"), ("open", "fixed"), ("open", "closed"), ("fixed", "closed"), ("fixed", "open")}
)
VERSION = re.compile(r"[0-9]+(\.[0-9]+)*(-[0-9A-Za-z.-]+)?")
VERSION_CHARS = 40

# Evidence is the adapter's `observed` and `text`, redacted and cut to 300 characters, its `exit` as a
# 32-bit integer, and the counts the broker's own sightings rest on. Nothing else is kept.
EVIDENCE_CHARS = 300
EXIT_CODES = range(-(2**31), 2**31)
MAX_BINDINGS = 20  # session ids kept on one breach

FAULT_WINDOW = 30 * 60.0
FAULT_BINDINGS = 2
CORRELATE_WINDOW = 60 * 60.0
READS_LOOKBACK = 7 * 86400.0
CORRELATE_ENDINGS = 3
CORRELATE_BINDINGS = 2
STALE_BUSY = 2 * 3600.0
STALE_BINDINGS = 2
PASSES_TO_CLEAR = 3
PASS_BINDINGS = 2
REFLAG_AFTER = 6 * 3600.0
MAX_FLAGS = 3
UNBOUND_EVERY = 60.0  # one unbound report per (provider, version, clause) counts per minute
OWNER = "owner"  # a flag's binding when it went to the owner


@dataclass(frozen=True)
class Breach:
    id: str
    runtime: str
    runtime_version: str
    clause: str
    check: str
    source: str
    adapter_version: str
    fixed_in: str | None
    state: str
    transitions: int
    episode: int
    evidence: dict[str, Any]
    first_seen: float
    last_seen: float
    count: int
    bindings: list[str]
    reporters: list[str]
    closed_at: float | None
    closed_by: str | None
    flags: list[dict[str, Any]]

    def view(self) -> dict[str, Any]:
        return {
            "id": self.id,
            "runtime": self.runtime,
            "runtime_version": self.runtime_version,
            "clause": self.clause,
            "check": self.check,
            "source": self.source,
            "adapter_version": self.adapter_version,
            "fixed_in": self.fixed_in,
            "state": self.state,
            "transitions": self.transitions,
            "episode": self.episode,
            "evidence": self.evidence,
            "first_seen": utc_iso(self.first_seen),
            "last_seen": utc_iso(self.last_seen),
            "count": self.count,
            "bindings": self.bindings,
            "reporters": self.reporters,
            "closed_at": None if self.closed_at is None else utc_iso(self.closed_at),
            "closed_by": self.closed_by,
            "flags": [{**f, "at": utc_iso(f["at"])} for f in self.flags],
        }


@dataclass(frozen=True)
class Observation:
    """One sighting of a clause failing: what a report, a probe or the sweep found. `reporter` is the
    session whose adapter gave its own breach verdict, for the hold's scope; None for a guess."""

    runtime: str
    version: str
    clause: str
    check: str
    source: str
    adapter_version: str
    evidence: dict[str, Any]
    at: float  # when the newest evidence in it appeared
    bindings: tuple[str, ...]
    reporter: str | None = None


def evidence(raw: Mapping[str, Any], **counts: int) -> dict[str, Any]:
    """Evidence as kept, bounded by construction: `observed` and `text` redacted and cut to 300 characters,
    `exit` only as a 32-bit integer, and the broker's own counts; anything else is dropped."""
    kept: dict[str, Any] = {}
    for key in ("observed", "text"):
        value = raw.get(key)
        if isinstance(value, str) and value:
            # Redacted before the cut, with enough around it that a secret at the edge is still whole.
            kept[key] = redact(value[: EVIDENCE_CHARS * 4])[:EVIDENCE_CHARS]
    code = raw.get("exit")
    if isinstance(code, int) and not isinstance(code, bool) and code in EXIT_CODES:
        kept["exit"] = code
    return {**kept, **counts}


def _breach(row: sqlite3.Row) -> Breach:
    return Breach(
        id=row["id"],
        runtime=row["runtime"],
        runtime_version=row["runtime_version"],
        clause=row["clause"],
        check=row["check"],
        source=row["source"],
        adapter_version=row["adapter_version"],
        fixed_in=row["fixed_in"],
        state=row["state"],
        transitions=row["transitions"],
        episode=row["episode"],
        evidence=json.loads(row["evidence"]),
        first_seen=row["first_seen"],
        last_seen=row["last_seen"],
        count=row["count"],
        bindings=json.loads(row["bindings"]),
        reporters=json.loads(row["reporters"]),
        closed_at=row["closed_at"],
        closed_by=row["closed_by"],
        flags=json.loads(row["flags"]),
    )


def _get(db: sqlite3.Connection, breach_id: str) -> Breach:
    return _breach(db.execute("SELECT * FROM runtime_breaches WHERE id = ?", (breach_id,)).fetchone())


def _live_row(db: sqlite3.Connection, runtime: str, version: str, clause: str, check: str) -> Breach | None:
    """The open or fixed breach of a clause on a version, as one check saw it."""
    row = db.execute(
        "SELECT * FROM runtime_breaches WHERE runtime = ? AND runtime_version = ? AND clause = ?"
        " AND \"check\" = ? AND state != 'closed'",
        (runtime, version, clause, check),
    ).fetchone()
    return None if row is None else _breach(row)


def _latest(db: sqlite3.Connection, runtime: str, version: str, clause: str) -> Breach | None:
    row = db.execute(
        "SELECT * FROM runtime_breaches WHERE runtime = ? AND runtime_version = ? AND clause = ?"
        " ORDER BY last_seen DESC, id LIMIT 1",
        (runtime, version, clause),
    ).fetchone()
    return None if row is None else _breach(row)


def _all_live(db: sqlite3.Connection) -> list[Breach]:
    rows = db.execute("SELECT * FROM runtime_breaches WHERE state != 'closed' ORDER BY first_seen").fetchall()
    return [_breach(row) for row in rows]


def _floor(db: sqlite3.Connection, runtime: str, version: str, clause: str) -> str | None:
    row = db.execute(
        "SELECT min_adapter FROM adapter_floors WHERE runtime = ? AND runtime_version = ? AND clause = ?",
        (runtime, version, clause),
    ).fetchone()
    return None if row is None else str(row["min_adapter"])


def _counts_as_wake_failure(reason: str | None) -> bool:
    """Whether a failed or uncertain end says anything about the runtime. Admission refusals, the adapter's
    refusal of a send mode and the close of a session that registered again do not."""
    text = reason or ""
    return not (
        text.startswith("not admitted")
        or " is not supported by " in text
        or " has no running turn " in text
        or text == REREGISTERED
    )


def _components(workspace: str) -> set[str]:
    """A workspace path's folder names, so a worktree inside a repository counts as that repository."""
    return {part.lower() for part in re.split(r"[\\/]+", workspace) if part}


def dominates(seen: Observation, breach: Breach) -> bool:
    """Whether a sighting may move a live breach: narrow, fix, close or raise it. It must be certain (the
    adapter's own verdict or probe, never a guess), from the breach's own check, by an adapter at or past
    the breach's reach: the newest adapter that showed it, or once it is fixed, the fix. Every such move
    asks here, so an older adapter's pass or a guess changes nothing."""
    reach = breach.fixed_in if breach.state == "fixed" and breach.fixed_in else breach.adapter_version
    return (
        breach.state != "closed"
        and seen.source in CERTAIN_SOURCES
        and seen.check == breach.check
        and version_key(seen.adapter_version) >= version_key(reach)
    )


def _describe(hold: Mapping[str, str]) -> str:
    if hold["kind"] == "floor":
        return f"adapter floor {hold['min_adapter']} on {hold['clause']}"
    return f"runtime breach {hold['clause']} ({hold['breach_id']})"


class Runtime:
    """The broker's runtime-contract state: breach and floor rows in the store; faults, passes and the
    unbound-report rate limit in memory, each touched only under `_lock`. `streaming` and `polled` say
    whether a binding's stream is open and when it last claimed."""

    def __init__(
        self,
        store: Store,
        streaming: Callable[[str], bool],
        polled: Callable[[str], float | None],
        orchestrators: Mapping[str, str] | None = None,
        repository: str = "heidrickla/ha-duplex-chat",
    ) -> None:
        self.store = store
        self.streaming = streaming
        self.polled = polled
        # The workspace folder of the sessions that orchestrate, by provider: a breach of one runtime goes
        # first to the other provider's orchestrator.
        self.orchestrators = {k: v.lower() for k, v in (orchestrators or {}).items() if v}
        self.repository = repository
        # Taken after the store's lock when both are held, never before it.
        self._lock = threading.Lock()
        self._faults: dict[tuple[str, str, str, str], dict[str, float]] = {}  # clause, check -> session, time
        self._passes: dict[str, list[tuple[str, float]]] = {}  # breach id -> (session, time)
        self._unbound: dict[tuple[str, str, str], float] = {}  # (provider, version, clause) -> last counted

    # Liveness

    def _last_claim(self, binding: Binding) -> float | None:
        if self.streaming(binding.id):
            return self.store._now()
        return self.polled(binding.id) or binding.heartbeat_at

    def _live(self, binding: Binding) -> bool:
        if self.streaming(binding.id):
            return True
        polled = self.polled(binding.id)
        return polled is not None and self.store._now() - polled < LIVE_SECONDS

    # Readers

    def breaches(self, include_closed: bool) -> list[dict[str, Any]]:
        """Live breaches (open or fixed), or every breach, newest first."""
        where = "" if include_closed else " WHERE state != 'closed'"
        with self.store._read() as db:
            # nosemgrep: formatted-sql-query -- the WHERE clause is a fixed literal
            rows = db.execute(f"SELECT * FROM runtime_breaches{where} ORDER BY first_seen DESC").fetchall()
        return [_breach(row).view() for row in rows]

    def floors(self) -> list[dict[str, Any]]:
        with self.store._read() as db:
            rows = db.execute("SELECT * FROM adapter_floors ORDER BY set_at DESC").fetchall()
        return [{**dict(row), "set_at": utc_iso(row["set_at"])} for row in rows]

    def open_for(self, binding: Binding) -> list[dict[str, Any]]:
        """The live breaches on the runtime version a session runs, for its adapter."""
        found = runtime_of(binding)
        if found is None:
            return []
        with self.store._read() as db:
            rows = db.execute(
                "SELECT * FROM runtime_breaches WHERE runtime = ? AND runtime_version = ?"
                " AND state != 'closed' ORDER BY first_seen",
                found,
            ).fetchall()
        return [_breach(row).view() for row in rows]

    def hold_of(self, binding: Binding) -> dict[str, str] | None:
        with self.store._read() as db:
            return runtime_hold(db, binding)

    # Sources

    def report(
        self,
        binding: Binding,
        clause: str,
        verdict: str,
        raw: Mapping[str, Any],
        delivery_id: str | None = None,
    ) -> dict[str, Any]:
        """An adapter's run-time verdict on one clause of its own runtime. When a breach leaves the session
        held, the delivery whose wake failed (`delivery_id`) returns to the queue to wait out the hold."""
        runtime, version = self._own_clause(binding, clause)
        requeued = False
        with self.store._write() as db, self._announcing(db):
            now = self.store._now()
            if verdict == "breach":
                seen = self._sighting(binding, clause, RUN, evidence(raw), now)
                if clause in INFERRED:
                    seen = replace(seen, source="faults", reporter=None)
                self._apply(db, seen)
                held = runtime_hold(db, self.store._binding(db, binding.id)) is not None
                if delivery_id is not None and held:
                    requeued = self._requeue(db, binding, delivery_id, clause)
            elif verdict == "fault":
                self._fault(db, binding, clause, RUN, raw, now)
            else:
                self._pass(db, binding, clause, RUN, now)
            breach = _live_row(db, runtime, version, clause, RUN)
        return {"breach": None if breach is None else breach.view(), "requeued": requeued}

    def registered(
        self, db: sqlite3.Connection, previous: Binding | None, binding: Binding, contract: Mapping[str, Any]
    ) -> None:
        """A registration's start check, inside the registration's transaction: each probe result a verdict
        or {"verdict", "evidence"}. Entries for another runtime, or of an unknown shape or verdict, are
        ignored. The session's hold is announced if it changed (a floor holds an old adapter here)."""
        probed = contract if runtime_of(binding) is not None else {}
        with self._announcing(db, previous, binding):
            now = self.store._now()
            for clause, entry in probed.items():
                if not self._ours(binding.provider, clause):
                    continue
                verdict = entry.get("verdict") if isinstance(entry, Mapping) else entry
                raw = entry.get("evidence") if isinstance(entry, Mapping) else None
                raw = raw if isinstance(raw, Mapping) else {}
                if verdict == "breach":
                    self._apply(db, self._sighting(binding, clause, START, evidence(raw), now))
                elif verdict == "fault":
                    self._fault(db, binding, clause, START, raw, now)
                elif verdict == "pass":
                    self._pass(db, binding, clause, START, now)

    def unbound(
        self, provider: str, runtime_version: str, adapter: str, clause: str, raw: Mapping[str, Any]
    ) -> dict[str, Any]:
        """A start-check breach from an adapter that cannot bind, at most once a minute per (provider,
        version, clause). It has no session of its own to hold; with a session that reported the same
        clause from the start check it confirms the breach for the whole version."""
        if not self._ours(provider, clause):
            raise Invalid(f"{clause} is not a {provider} clause")
        for value in (runtime_version, adapter):
            if len(value) > VERSION_CHARS or not VERSION.fullmatch(value):
                raise Invalid(f"{value!r} is not a version")
        now = self.store._now()
        key = (provider, runtime_version, clause)
        with self._lock:
            for old in [k for k, at in self._unbound.items() if now - at >= UNBOUND_EVERY]:
                del self._unbound[old]
            counted = key not in self._unbound
            if counted:
                self._unbound[key] = now
        with self.store._write() as db, self._announcing(db):
            if counted:
                kept = evidence(raw)
                seen = Observation(
                    provider, runtime_version, clause, START, "probe", adapter, kept, now, (), UNBOUND
                )
                self._apply(db, seen)
            breach = _live_row(db, provider, runtime_version, clause, START)
        return {"breach": None if breach is None else breach.view(), "counted": counted}

    def close(self, breach_id: str) -> dict[str, Any]:
        """The owner closes a breach; its floor, if any, stays."""
        with self.store._write() as db, self._announcing(db):
            row = db.execute("SELECT * FROM runtime_breaches WHERE id = ?", (breach_id,)).fetchone()
            if row is None:
                raise NotFound(f"no runtime breach {breach_id}")
            return self._transition(db, _breach(row), "closed", "the owner").view()

    def drop_floor(self, floor_id: str) -> None:
        """The owner drops an adapter floor: sessions it alone held are released."""
        with self.store._write() as db, self._announcing(db):
            row = db.execute("SELECT * FROM adapter_floors WHERE id = ?", (floor_id,)).fetchone()
            if row is None:
                raise NotFound(f"no adapter floor {floor_id}")
            db.execute("DELETE FROM adapter_floors WHERE id = ?", (floor_id,))
            name = f"{NAMES.get(row['runtime'], row['runtime'])} {row['runtime_version']}"
            text = f"Adapter floor dropped by the owner: {name} {row['clause']} below {row['min_adapter']}."
            notices = self.store._open_notices(db, self.store.owner)
            posted = self.store._post(db, BROKER, notices, f"floor:{floor_id}:dropped", text, None, None)
            payload = {k: row[k] for k in ("runtime", "runtime_version", "clause", "min_adapter")}
            self.store._append(db, notices, "runtime.floor_dropped", BROKER, posted.message.id, payload)

    def sweep(self) -> int:
        """Correlation and stale busy records; the closes due (a fixed breach no live session needs any
        more, reads that close `delivery.wake_to_read`); and the re-flags due. Reads only until there is
        something to write. Returns the changes made."""
        now = self.store._now()
        with self.store._read() as db:
            found = [*self._correlate(db, now), *self._stale_busy(db, now)]
            pending = db.execute("SELECT 1 FROM runtime_breaches WHERE state != 'closed' LIMIT 1").fetchone()
        if not found and pending is None:
            return 0
        changes = 0
        with self.store._write() as db, self._announcing(db):
            for observation in found:
                changes += self._apply(db, observation, only_newer=True)
            for breach in _all_live(db):
                if breach.state == "fixed":
                    if not self._live_below_floor(db, breach):
                        floor = _floor(db, breach.runtime, breach.runtime_version, breach.clause)
                        self._transition(
                            db, breach, "closed", f"no live session runs an adapter below {floor}"
                        )
                        changes += 1
                elif breach.clause == WAKE_TO_READ and self._read_again(db, breach):
                    self._transition(db, breach, "closed", "reads on that version from two sessions")
                    changes += 1
                elif self._flag(db, breach, now):
                    changes += 1
        return changes

    # The lifecycle

    @staticmethod
    def _ours(provider: str, clause: str) -> bool:
        return clause in CLAUSES.get(provider, ())

    def _own_clause(self, binding: Binding, clause: str) -> tuple[str, str]:
        if not self._ours(binding.provider, clause):
            raise Invalid(f"{clause} is not a clause a {binding.provider} session reports")
        found = runtime_of(binding)
        if found is None:
            raise Invalid("the session's adapter reported no runtime version when it registered")
        return found

    def _sighting(
        self, binding: Binding, clause: str, check: str, kept: dict[str, Any], at: float
    ) -> Observation:
        """What a session's adapter itself saw: a certain sighting, with the session as its reporter."""
        runtime, version = self._own_clause(binding, clause)
        mine = adapter_version(binding)
        source = OWN_SOURCE[check]
        return Observation(runtime, version, clause, check, source, mine, kept, at, (binding.id,), binding.id)

    def _transition(
        self, db: sqlite3.Connection, breach: Breach, to: str, by: str, fixed_in: str | None = None
    ) -> Breach:
        """The one place a breach changes state. Each transition is counted and announced once, as client
        id `breach:<id>:t<n>`; a fix also raises the clause's adapter floor to `fixed_in`."""
        start = "new" if breach.transitions == 0 else breach.state
        if (start, to) not in TRANSITIONS:
            raise Conflict(f"runtime breach {breach.id} is {breach.state}; it cannot become {to}")
        now = self.store._now()
        fixed = fixed_in if to == "fixed" else None if to == "open" else breach.fixed_in
        closed = to == "closed"
        db.execute(
            "UPDATE runtime_breaches SET state = ?, fixed_in = ?, transitions = transitions + 1,"
            " closed_at = ?, closed_by = ? WHERE id = ?",
            (to, fixed, now if closed else None, by if closed else None, breach.id),
        )
        if to == "fixed" and fixed is not None:
            self._raise_floor(db, breach, fixed, now)
        after = _get(db, breach.id)
        self._announce(db, after, start, by)
        return after

    def _raise_floor(self, db: sqlite3.Connection, breach: Breach, fixed_in: str, now: float) -> None:
        current = _floor(db, breach.runtime, breach.runtime_version, breach.clause)
        if current is not None and version_key(current) >= version_key(fixed_in):
            return
        db.execute(
            "INSERT INTO adapter_floors (id, runtime, runtime_version, clause, min_adapter, breach_id,"
            " set_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (runtime, runtime_version, clause)"
            " DO UPDATE SET min_adapter = excluded.min_adapter, breach_id = excluded.breach_id,"
            " set_at = excluded.set_at",
            (_new_id(), breach.runtime, breach.runtime_version, breach.clause, fixed_in, breach.id, now),
        )

    def _announce(self, db: sqlite3.Connection, breach: Breach, start: str, by: str) -> None:
        """The event and one line in the owner's `Duplex broker` conversation for one transition."""
        name = f"{NAMES.get(breach.runtime, breach.runtime)} {breach.runtime_version}"
        what = f"{breach.clause} ({breach.check} check, {breach.source}, adapter {breach.adapter_version})"
        certain = breach.source in CERTAIN_SOURCES
        if breach.state == "open" and start == "new":
            event = "runtime.breach_opened"
            context = (
                " The session that reported it is held until it is fixed or confirmed." if certain else ""
            )
            if breach.reporters == [UNBOUND]:
                context = " The startup check ran before its session registered."
            text = f"Runtime breach opened: {name} fails {what}.{context}"
        elif breach.state == "open":
            event = "runtime.breach_reopened"
            text = f"Runtime breach reopened: {name} fails {what} again: {by}."
        elif breach.state == "fixed":
            event = "runtime.breach_fixed"
            text = (
                f"Runtime breach fixed: {name} {breach.clause} passes on adapter {breach.fixed_in}. "
                "Sessions on older adapters stay held by the floor until they update."
            )
        else:
            event = "runtime.breach_closed"
            text = f"Runtime breach closed: {name} {breach.clause}, by {by}."
        notices = self.store._open_notices(db, self.store.owner)
        posted = self.store._post(
            db, BROKER, notices, f"breach:{breach.id}:t{breach.transitions}", text, None, None
        )
        payload: dict[str, Any] = {
            "breach_id": breach.id,
            "runtime": breach.runtime,
            "runtime_version": breach.runtime_version,
            "clause": breach.clause,
            "check": breach.check,
            "source": breach.source,
            "state": breach.state,
            "transition": breach.transitions,
            "episode": breach.episode,
            "adapter_version": breach.adapter_version,
            "by": by,
        }
        if breach.fixed_in is not None:
            payload["fixed_in"] = breach.fixed_in
        self.store._append(db, notices, event, BROKER, posted.message.id, payload)

    def _apply(self, db: sqlite3.Connection, seen: Observation, only_newer: bool = False) -> int:
        """Open the breach a sighting shows, or count it on the live one. An adapter below the clause's
        floor is known broken: its sighting only counts, on the latest breach of the clause, and opens or
        flags nothing. A sighting that dominates a fixed breach reopens it as a new episode. A sweep
        sighting counts only when its evidence is newer than the breach's last. Returns 1 on a change."""
        breach = _live_row(db, seen.runtime, seen.version, seen.clause, seen.check)
        floor = _floor(db, seen.runtime, seen.version, seen.clause)
        if breach is None and floor is not None and version_key(seen.adapter_version) < version_key(floor):
            known = _latest(db, seen.runtime, seen.version, seen.clause)
            if known is None:
                return 0
            self._count(db, known, seen)
            return 1
        if breach is None:
            breach_id = _new_id()
            reporters = [seen.reporter] if seen.reporter else []
            db.execute(
                'INSERT INTO runtime_breaches (id, runtime, runtime_version, clause, "check", source,'
                " adapter_version, state, transitions, evidence, first_seen, last_seen, count, bindings,"
                " reporters, flags) VALUES (?, ?, ?, ?, ?, ?, ?, 'open', 0, ?, ?, ?, 1, ?, ?, '[]')",
                (
                    breach_id,
                    seen.runtime,
                    seen.version,
                    seen.clause,
                    seen.check,
                    seen.source,
                    seen.adapter_version,
                    json.dumps(seen.evidence),
                    seen.at,
                    seen.at,
                    json.dumps(list(seen.bindings[:MAX_BINDINGS])),
                    json.dumps(reporters),
                ),
            )
            opened = self._transition(db, _get(db, breach_id), "open", "")
            self._flag(db, opened, self.store._now())
            return 1
        if only_newer and seen.at <= breach.last_seen:
            return 0
        if breach.state == "fixed" and dominates(seen, breach):
            self._reopen(db, breach, seen)
        else:
            self._count(db, breach, seen)
        return 1

    def _count(self, db: sqlite3.Connection, breach: Breach, seen: Observation) -> None:
        """Count a sighting on a breach: its sessions and its last sighting. Only a sighting that dominates
        it also confirms it (a reporter), raises the newest adapter that showed it and, from the adapter's
        own verdict, makes a guess certain. Never changes the state."""
        bindings = breach.bindings + [b for b in seen.bindings if b not in breach.bindings]
        reporters, source, adapter = list(breach.reporters), breach.source, breach.adapter_version
        if dominates(seen, breach):
            if seen.reporter and seen.reporter not in reporters:
                reporters.append(seen.reporter)
            source = seen.source
            adapter = max(adapter, seen.adapter_version, key=version_key)
        db.execute(
            "UPDATE runtime_breaches SET count = count + 1, last_seen = ?, adapter_version = ?, bindings = ?,"
            " reporters = ?, source = ? WHERE id = ?",
            (
                max(seen.at, breach.last_seen),
                adapter,
                json.dumps(bindings[:MAX_BINDINGS]),
                json.dumps(reporters[:MAX_BINDINGS]),
                source,
                breach.id,
            ),
        )

    def _reopen(self, db: sqlite3.Connection, breach: Breach, seen: Observation) -> None:
        """A fixed breach shown again past its fix is a new episode: what confirms it, the adapter that
        showed it and the evidence are the reopening sighting's, so the old episode's sessions confirm
        nothing for it."""
        db.execute(
            "UPDATE runtime_breaches SET episode = episode + 1, count = count + 1, last_seen = ?, source = ?,"
            " adapter_version = ?, evidence = ?, bindings = ?, reporters = ? WHERE id = ?",
            (
                max(seen.at, breach.last_seen),
                seen.source,
                seen.adapter_version,
                json.dumps(seen.evidence),
                json.dumps(list(seen.bindings[:MAX_BINDINGS])),
                json.dumps([seen.reporter] if seen.reporter else []),
                breach.id,
            ),
        )
        self._transition(db, breach, "open", f"adapter {seen.adapter_version} shows it past the fix")

    def _fault(
        self,
        db: sqlite3.Connection,
        binding: Binding,
        clause: str,
        check: str,
        raw: Mapping[str, Any],
        now: float,
    ) -> None:
        """A fault opens nothing alone; faults from two sessions of one version within 30 minutes, from one
        check, open the clause they name as a guess."""
        runtime, version = self._own_clause(binding, clause)
        key = (runtime, version, clause, check)
        with self._lock:
            seen = {b: at for b, at in self._faults.get(key, {}).items() if now - at <= FAULT_WINDOW}
            seen[binding.id] = now
            opens = len(seen) >= FAULT_BINDINGS
            if opens:
                self._faults.pop(key, None)
            else:
                self._faults[key] = seen
        if opens:
            kept = evidence(raw, bindings=len(seen), minutes=round(FAULT_WINDOW / 60))
            mine = adapter_version(binding)
            self._apply(
                db, Observation(runtime, version, clause, check, "faults", mine, kept, now, tuple(seen))
            )

    def _pass(self, db: sqlite3.Connection, binding: Binding, clause: str, check: str, now: float) -> None:
        """A pass counts only toward an open breach of its own check that it dominates. An adapter newer
        than the newest that showed it fixes it: a certain breach in that adapter's version, a guess by
        closing it. A start-check pass on the same adapter closes a probe breach (a probe's result is fixed
        for a binary, so it is another binary). A breach of an inferred clause closes on one pass. Otherwise
        3 passes from 2 sessions after the last sighting close it."""
        seen = self._sighting(binding, clause, check, {}, now)
        breach = _live_row(db, seen.runtime, seen.version, clause, check)
        if breach is None or breach.state != "open" or not dominates(seen, breach):
            return
        mine = seen.adapter_version
        if clause in INFERRED:
            self._transition(
                db,
                breach,
                "closed",
                f"adapter {mine} passes it, and an inference from absence closes on one pass",
            )
            return
        if version_key(mine) > version_key(breach.adapter_version):
            if breach.source in CERTAIN_SOURCES:
                self._transition(db, breach, "fixed", f"adapter {mine} passes it", fixed_in=mine)
            else:
                self._transition(db, breach, "closed", f"adapter {mine} passes it, and a guess sets no floor")
            return
        if check == START and breach.source == "probe":
            self._transition(db, breach, "closed", f"the start check of {binding.title} on adapter {mine}")
            return
        with self._lock:
            passes = [p for p in self._passes.get(breach.id, []) if p[1] > breach.last_seen]
            passes = [*passes, (binding.id, now)]
            sessions = {b for b, _ in passes}
            closes = len(passes) >= PASSES_TO_CLEAR and len(sessions) >= PASS_BINDINGS
            if closes:
                self._passes.pop(breach.id, None)
            else:
                self._passes[breach.id] = passes
        if closes:
            self._transition(db, breach, "closed", f"{len(passes)} passes from {len(sessions)} sessions")

    # Holding

    def _on_version(self, db: sqlite3.Connection, runtime: str, version: str) -> list[Binding]:
        return [b for b in self.store._active_bindings(db) if runtime_of(b) == (runtime, version)]

    def _live_below_floor(self, db: sqlite3.Connection, breach: Breach) -> bool:
        """Whether a live session on the breached version runs an adapter below the clause's floor."""
        floor = _floor(db, breach.runtime, breach.runtime_version, breach.clause)
        if floor is None:
            return False
        return any(
            self._live(b) and version_key(adapter_version(b)) < version_key(floor)
            for b in self._on_version(db, breach.runtime, breach.runtime_version)
        )

    def _holds(self, db: sqlite3.Connection) -> dict[str, dict[str, str]]:
        held = {}
        for binding in self.store._active_bindings(db):
            hold = runtime_hold(db, binding)
            if hold is not None:
                held[binding.id] = hold
        return held

    @contextmanager
    def _announcing(
        self, db: sqlite3.Connection, previous: Binding | None = None, registering: Binding | None = None
    ) -> Iterator[None]:
        """Announce the runtime holds a change places and lifts. A lifted hold is announced as resumed only
        when the ladder does not hold the session either. `registering` is a session whose hold before is
        read from its `previous` registration."""
        before = self._holds(db)
        if registering is not None:
            before.pop(registering.id, None)
            hold = None if previous is None else runtime_hold(db, previous)
            if hold is not None:
                before[registering.id] = hold
        yield
        after = self._holds(db)
        changes: list[tuple[str, dict[str, Any]]] = [
            ("session.held", {"binding_id": b, "title": self.store._binding(db, b).title, "hold": hold})
            for b, hold in after.items()
            if b not in before
        ]
        changes += [
            ("session.resumed", {"binding_id": b, "reason": f"{_describe(hold)} no longer holds it"})
            for b, hold in before.items()
            if b not in after and self.store._binding(db, b).held_at is None
        ]
        if changes:  # the notices conversation is opened only when there is something to say
            notices = self.store._open_notices(db, self.store.owner)
            for event, payload in changes:
                self.store._append(db, notices, event, BROKER, None, payload)

    def _requeue(self, db: sqlite3.Connection, binding: Binding, delivery_id: str, clause: str) -> bool:
        self.store._require_lease(db, binding.id, binding.lease_generation)
        if self.store._delivery(db, delivery_id).binding_id != binding.id:
            raise Invalid("the delivery belongs to another session")
        return self.store.requeue_unanswered(
            db, delivery_id, f"its wake hit runtime breach {clause}; it waits for the fix"
        )

    # Flagging

    def _flag(self, db: sqlite3.Connection, breach: Breach, now: float) -> bool:
        """Send the first flag or retry a failed delivery. Timed reminders need a new sighting
        or a live affected session. An eligible fourth flag goes to the owner once."""
        flags = breach.flags
        if len(flags) > MAX_FLAGS:
            return False
        if flags and not self._flag_failed(db, flags[-1]):
            last_flag_at = flags[-1]["at"]
            if now - last_flag_at < REFLAG_AFTER:
                return False
            if breach.last_seen <= last_flag_at and not any(
                binding.id in breach.bindings and self._live(binding)
                for binding in self._on_version(db, breach.runtime, breach.runtime_version)
            ):
                return False
        if len(flags) == MAX_FLAGS:
            text = (
                f"Runtime breach {breach.id} ({NAMES.get(breach.runtime, breach.runtime)} "
                f"{breach.runtime_version}, {breach.clause}) is still open after {MAX_FLAGS} flags. "
                f"Fix it in {self.repository}, or close it yourself."
            )
            notices = self.store._open_notices(db, self.store.owner)
            posted = self.store._post(db, BROKER, notices, f"breach:{breach.id}:escalated", text, None, None)
            entry = {"binding": OWNER, "message": posted.message.id, "at": now}
        else:
            entry = self._send_flag(db, breach, len(flags) + 1, now)
        db.execute(
            "UPDATE runtime_breaches SET flags = ? WHERE id = ?", (json.dumps([*flags, entry]), breach.id)
        )
        return True

    def _flag_failed(self, db: sqlite3.Connection, entry: Mapping[str, Any]) -> bool:
        if entry["binding"] == OWNER:
            return False
        row = db.execute(
            "SELECT state FROM deliveries WHERE message_id = ? AND binding_id = ?",
            (entry["message"], entry["binding"]),
        ).fetchone()
        return row is not None and row["state"] in FAILED_STATES

    def _recipient(self, db: sqlite3.Connection, breach: Breach) -> Binding | None:
        """A live session of the other provider, its orchestrator first, newest claim first. Live means a
        stream or a recent claim, held by nothing, and no live wake-to-read breach on its own version."""
        others = OTHER.get(breach.runtime, FLAG_TO)
        unwakeable = {(b.runtime, b.runtime_version) for b in _all_live(db) if b.clause == WAKE_TO_READ}
        candidates = [
            b
            for b in self.store._active_bindings(db)
            if b.provider in others
            and b.held_at is None
            and runtime_hold(db, b) is None
            and self._live(b)
            and runtime_of(b) not in unwakeable
        ]
        preferred = [
            b
            for b in candidates
            if (orchestrator := self.orchestrators.get(b.provider))
            and orchestrator in _components(b.workspace)
        ]
        ranked = sorted(preferred or candidates, key=lambda b: self._last_claim(b) or 0.0, reverse=True)
        return ranked[0] if ranked else None

    def _send_flag(self, db: sqlite3.Connection, breach: Breach, n: int, now: float) -> dict[str, Any]:
        name = f"{NAMES.get(breach.runtime, breach.runtime)} {breach.runtime_version}"
        heading = f"Runtime breach: {name} fails clause {breach.clause}"
        action = (
            f"Fix the adapter in {self.repository}. A passing {breach.check} check from the "
            f"updated adapter running on {name} resolves this report."
        )
        if breach.reporters == [UNBOUND]:
            heading = f"Runtime startup warning: {name} reported {breach.clause}"
            action = "The check ran before its session registered. Reproduce it in a normal session."
        text = (
            f"{heading} ({breach.check} check) for duplex adapter {breach.adapter_version}, "
            f"built against {self._built_against(db, breach)}. "
            f"First seen {utc_iso(breach.first_seen)}, from {breach.source}. "
            f"Evidence: {json.dumps(breach.evidence, sort_keys=True)}. {action} (report {breach.id})."
        )
        notice = {
            "kind": "runtime_breach",
            "breach_id": breach.id,
            "runtime": breach.runtime,
            "runtime_version": breach.runtime_version,
            "clause": breach.clause,
        }
        recipient = self._recipient(db, breach)
        if recipient is None:
            notices = self.store._open_notices(db, self.store.owner)
            posted = self.store._post(
                db, BROKER, notices, f"breach:{breach.id}:{OWNER}:{n}", text, None, None
            )
            return {"binding": OWNER, "message": posted.message.id, "at": now}
        direct = self.store._open_direct(db, self.store.owner, recipient.id)
        sent = self.store._post_broker(
            db, direct, f"breach:{breach.id}:{recipient.id}:{n}", text, (recipient.id,), notice
        )
        return {"binding": recipient.id, "message": sent.message.id, "at": now}

    def _built_against(self, db: sqlite3.Connection, breach: Breach) -> str:
        key = RUNTIME_KEYS.get(breach.runtime, "")
        for binding in self._on_version(db, breach.runtime, breach.runtime_version):
            built = ((binding.adapter or {}).get("built_against") or {}).get(key)
            if isinstance(built, dict) and built.get("version"):
                return str(built["version"])
        return "an unknown release"

    # The sweep's own evidence: run-check guesses

    def _correlate(self, db: sqlite3.Connection, now: float) -> list[Observation]:
        """Failed and uncertain ends in the last hour, by the (provider, runtime version) that claimed them:
        3 across 2 sessions, no read on that version in the hour, and reads on another version within 7
        days open `delivery.wake_to_read`. Deliveries claimed before schema 15 have no version: left out."""
        rows = db.execute(
            "SELECT b.provider, d.runtime_version, d.binding_id, d.updated_at, d.reason FROM deliveries d"
            " JOIN session_bindings b ON b.id = d.binding_id"
            " WHERE d.state IN (?, ?) AND d.updated_at >= ? AND d.runtime_version IS NOT NULL",
            (*sorted(FAILED_STATES), now - CORRELATE_WINDOW),
        ).fetchall()
        groups: dict[tuple[str, str], list[sqlite3.Row]] = {}
        for row in rows:
            if _counts_as_wake_failure(row["reason"]):
                groups.setdefault((row["provider"], row["runtime_version"]), []).append(row)
        reads = self._reads(db, now)
        observations = []
        for (runtime, version), ends in groups.items():
            sessions = {row["binding_id"] for row in ends}
            read = reads.get(runtime, {})
            here = read.get(version, 0.0) >= now - CORRELATE_WINDOW
            elsewhere = any(other != version for other in read)
            if len(ends) < CORRELATE_ENDINGS or len(sessions) < CORRELATE_BINDINGS or here or not elsewhere:
                continue
            newest = max(ends, key=lambda row: row["updated_at"])
            kept = evidence(
                {"observed": "deliveries ended failed or uncertain", "text": newest["reason"] or ""},
                endings=len(ends),
                bindings=len(sessions),
                minutes=round(CORRELATE_WINDOW / 60),
            )
            adapter = max((adapter_version(self.store._binding(db, b)) for b in sessions), key=version_key)
            at = newest["updated_at"]
            observations.append(
                Observation(
                    runtime,
                    version,
                    WAKE_TO_READ,
                    RUN,
                    "correlation",
                    adapter,
                    kept,
                    at,
                    tuple(sorted(sessions)),
                )
            )
        return observations

    @staticmethod
    def _reads(db: sqlite3.Connection, now: float) -> dict[str, dict[str, float]]:
        """The newest read within 7 days per provider and the runtime version that claimed it."""
        reads: dict[str, dict[str, float]] = {}
        for row in db.execute(
            "SELECT b.provider, d.runtime_version, MAX(d.updated_at) AS at FROM deliveries d"
            " JOIN session_bindings b ON b.id = d.binding_id"
            " WHERE d.state IN (?, ?) AND d.updated_at >= ? AND d.runtime_version IS NOT NULL"
            " GROUP BY b.provider, d.runtime_version",
            (*sorted(READ_STATES), now - READS_LOOKBACK),
        ):
            reads.setdefault(row["provider"], {})[row["runtime_version"]] = row["at"]
        return reads

    @staticmethod
    def _read_again(db: sqlite3.Connection, breach: Breach) -> bool:
        """Whether 3 deliveries claimed on the breached version were read from 2 sessions since its last
        sighting."""
        rows = db.execute(
            "SELECT d.binding_id FROM deliveries d JOIN session_bindings b ON b.id = d.binding_id"
            " WHERE d.state IN (?, ?) AND d.updated_at > ? AND d.runtime_version = ? AND b.provider = ?",
            (*sorted(READ_STATES), breach.last_seen, breach.runtime_version, breach.runtime),
        ).fetchall()
        return len(rows) >= PASSES_TO_CLEAR and len({row["binding_id"] for row in rows}) >= PASS_BINDINGS

    def _stale_busy(self, db: sqlite3.Connection, now: float) -> list[Observation]:
        """A queue-mode message at the head of a Claude session's queue for 2 hours behind a `busy` that has
        not changed for 2 hours, on 2 sessions of one version that nothing holds, opens
        `claude.record.status`."""
        rows = db.execute(
            "SELECT b.id, b.turn_state_at, d.updated_at AS queued_at FROM session_bindings b"
            " JOIN deliveries d ON d.binding_id = b.id JOIN messages m ON m.id = d.message_id"
            " WHERE b.active = 1 AND b.provider = 'claude' AND b.held_at IS NULL AND b.turn_state = 'busy'"
            " AND b.turn_state_at <= ? AND d.state = 'queued' AND m.mode = 'queue' AND d.updated_at <= ?"
            " AND d.seq = (SELECT MIN(seq) FROM deliveries q"
            " WHERE q.binding_id = b.id AND q.state = 'queued')",
            (now - STALE_BUSY, now - STALE_BUSY),
        ).fetchall()
        groups: dict[tuple[str, str], list[tuple[Binding, float]]] = {}
        for row in rows:
            binding = self.store._binding(db, row["id"])
            found = runtime_of(binding)
            if found is not None and runtime_hold(db, binding) is None:
                stale_at = max(row["turn_state_at"], row["queued_at"]) + STALE_BUSY
                groups.setdefault(found, []).append((binding, stale_at))
        return [
            Observation(
                runtime,
                version,
                RECORD_STATUS,
                RUN,
                "stale_busy",
                max((adapter_version(b) for b, _ in stale), key=version_key),
                evidence(
                    {"observed": "a queue-mode message held behind an unchanged busy"},
                    bindings=len(stale),
                    minutes=round(STALE_BUSY / 60),
                ),
                max(at for _, at in stale),
                tuple(b.id for b, _ in stale),
            )
            for (runtime, version), stale in groups.items()
            if len(stale) >= STALE_BINDINGS
        ]
