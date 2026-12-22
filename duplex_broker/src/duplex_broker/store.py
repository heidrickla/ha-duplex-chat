"""Durable conversation state: one SQLite writer, WAL, an append-only event log per conversation.

Every read is scoped by conversation membership. A direct conversation holds its owner and exactly one
session binding; nothing in it reaches a group, and replies to it cannot name one.
"""

from __future__ import annotations

import hashlib
import hmac
import json
import logging
import math
import re
import secrets
import sqlite3
import threading
import time
import uuid
from collections.abc import Callable, Iterator, Sequence
from contextlib import contextmanager
from dataclasses import asdict, dataclass, replace
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, Literal, cast, get_args

from .ids import SERVICE_NAME, match_sessions, reply_id, stored_id, title_problem, uses_name
from .providers import ADAPTER_PROVIDERS as ADAPTER_PROVIDERS
from .providers import PROVIDER_SQL, PULL_PROVIDERS
from .providers import Provider as Provider

Kind = Literal["group", "direct", "notices"]
Mode = Literal["user_directed", "consult", "collaborate"]
BindingState = Literal["live", "idle", "expired", "retired"]
DiscoveryState = Literal["live", "idle", "expired"]
ActorKind = Literal["user", "binding", "service"]  # user: the owner; service: a named service
DeliveryState = Literal[
    "queued", "dispatching", "accepted", "consumed", "responded", "cancelled", "failed", "uncertain"
]

DELIVERY_STATES: tuple[str, ...] = get_args(DeliveryState)

MAX_MESSAGE_BYTES = 64 * 1024
# How a message asks its recipient to take it. A binding says which it can do in capabilities.send_modes;
# one that says nothing takes auto only, and the broker never turns a mode into another.
SEND_MODES = ("auto", "queue", "steer", "restart")
TURN_STATES = ("busy", "idle", "waiting", "unknown")
# Notices a session acts on only with the task tools: a target that did not declare `tasks` is sent none.
TASK_NOTICE_KINDS = frozenset(
    f"task_{k}" for k in ("assigned", "nudge", "result", "question", "answer", "cancelled", "rework")
)
# A session in one of these is inside a turn: a queue-mode message waits for it to end.
HOLDS_QUEUE = ("busy", "waiting")
# What a session's turn waits on is a kind of wait, never text: a notice repeats it, and prompt text must not
# reach one.
WAITING_FOR = re.compile(r"[a-z][a-z0-9_]{0,39}\Z")
DEVICE_TOKEN_PREFIX = "dcd_"
COMPUTER_TOKEN_PREFIX = "dcc_"
# Handed to an adapter and not yet read by the session. A consumed delivery is no longer in flight: the
# session has the message, and a session that is still busy queues the next one itself (Claude Code reads
# its inbox between tool calls). An adapter that must hold the session until a turn ends (Codex) keeps the
# delivery `accepted` and moves it straight to `responded`.
INFLIGHT: tuple[DeliveryState, ...] = ("dispatching", "accepted")
INFLIGHT_BY_BINDING = (
    f"SELECT id FROM deliveries WHERE binding_id = ? AND state IN ({', '.join('?' * len(INFLIGHT))})"
)
# A service request: a delivered message from a service outside a notices conversation. This one test, in SQL
# on `messages m` (IS_REQUEST) or on a stored message (`is_request`, which runs it), names every request;
# schema 17 moved each request stored before it to the kind. A notice is a service's message too, and those
# delivered before schema 16 were, so the test names the conversation kind as well: no reader can take a
# notice's delivery for a request, and schema 19 ended every such delivery still open.
REQUEST_ACTOR = "service"
IS_REQUEST = (
    f"(m.actor_kind = '{REQUEST_ACTOR}' AND NOT EXISTS (SELECT 1 FROM conversations rq"
    " WHERE rq.id = m.conversation_id AND rq.kind = 'notices'))"
)
# Whether delivery `d` holds a message of a notices conversation, which delivers nothing.
IN_NOTICES = (
    "EXISTS (SELECT 1 FROM messages n JOIN conversations c ON c.id = n.conversation_id"
    " WHERE n.id = d.message_id AND c.kind = 'notices')"
)
# A request its session read and has not answered: out of flight, so no ladder ends it, and still open. In SQL
# on `deliveries d` joined to `messages m`; its deadline and a retire end it.
UNANSWERED_READ = f"(d.state = 'consumed' AND {IS_REQUEST})"
# Each in-flight state of a binding's deliveries, and whether any delivery in it is a request.
INFLIGHT_STATES_BY_BINDING = (
    f"SELECT d.state, MAX({IS_REQUEST}) AS request FROM deliveries d JOIN messages m ON m.id = d.message_id"
    f" WHERE d.binding_id = ? AND d.state IN ({', '.join('?' * len(INFLIGHT))})"
)


def untransferred_delivery() -> str:
    return (
        "NOT EXISTS (SELECT 1 FROM session_handoffs h WHERE h.item_id = d.id"
        " AND h.kind IN ('delivery', 'task_delivery'))"
        if SCHEMA_VERSION >= 25
        else "1"
    )


TRANSITIONS: dict[DeliveryState, frozenset[DeliveryState]] = {
    "queued": frozenset({"dispatching", "cancelled"}),
    "dispatching": frozenset({"accepted", "failed", "uncertain"}),
    "accepted": frozenset({"consumed", "responded", "failed", "uncertain"}),
    "consumed": frozenset({"responded", "failed", "uncertain"}),
    "responded": frozenset(),
    "cancelled": frozenset(),
    "failed": frozenset(),
    "uncertain": frozenset(),
}
# Why a delivery in flight when its session registered again ends uncertain (and what `requeue_unanswered`
# recognizes as that end).
REREGISTERED = "the session registered again before reading it"
# Why an unread delivery in flight to a session with a re-wake route went back to the queue when it registered
# again: its new adapter claims it and wakes the session for it.
REQUEUED_UNREAD = "the session registered again before reading it; it waits for the new adapter"
# Terminal states that are not a normal end: each change into one records why.
REASON_STATES: frozenset[DeliveryState] = frozenset({"uncertain", "cancelled", "failed"})
READ_STATES: frozenset[DeliveryState] = frozenset({"consumed", "responded"})
# Ends the sender is told about with a failure notice.
FAILED_STATES: frozenset[DeliveryState] = frozenset({"failed", "uncertain"})
# What a message.accepted event carries beside the text: sender, recipients, sent time, and a broker
# notice's details.
ENVELOPE = ("from", "to", "sent_at", "notice")
# The broker's own notices member: an inactive binding with a fixed id, so it is never offered as a
# recipient, and its direct conversation with the owner carries escalations the phone already shows.
log = logging.getLogger(__name__)
BROKER_BINDING_ID = "broker"
BROKER_TITLE = "Duplex broker"
ORCHESTRATOR_ROLE = "ha-management-orchestrator"
ORCHESTRATOR_PROVIDERS = frozenset({"claude", "codex"})

SCHEMA_VERSION = 31
SESSION_EXPIRY_SECONDS = 7 * 86400
SCHEMA = """
CREATE TABLE session_bindings (
  id TEXT PRIMARY KEY,
  provider TEXT NOT NULL CHECK (provider IN ('claude', 'codex', 'mock')),
  native_id TEXT NOT NULL,
  title TEXT NOT NULL,
  workspace TEXT NOT NULL,
  endpoint_ref TEXT NOT NULL,
  capabilities TEXT NOT NULL,
  lease_generation INTEGER NOT NULL,
  token_sha TEXT NOT NULL UNIQUE,
  active INTEGER NOT NULL CHECK (active IN (0, 1)),
  heartbeat_at REAL,
  created_at REAL NOT NULL
);
CREATE UNIQUE INDEX one_active_binding ON session_bindings (provider, native_id) WHERE active = 1;

CREATE TABLE conversations (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('group', 'direct')),
  title TEXT NOT NULL,
  owner TEXT NOT NULL,
  mode TEXT NOT NULL CHECK (mode IN ('user_directed', 'consult', 'collaborate')),
  dm_binding_id TEXT REFERENCES session_bindings (id),
  paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
  created_at REAL NOT NULL,
  CHECK ((kind = 'direct') = (dm_binding_id IS NOT NULL)),
  CHECK (kind = 'group' OR mode = 'user_directed')
);
CREATE UNIQUE INDEX one_dm ON conversations (owner, dm_binding_id) WHERE kind = 'direct';

CREATE TABLE conversation_members (
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  member_kind TEXT NOT NULL CHECK (member_kind IN ('user', 'binding')),
  member_id TEXT NOT NULL,
  role TEXT NOT NULL,
  PRIMARY KEY (conversation_id, member_kind, member_id)
);

CREATE TABLE messages (
  id TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  actor_kind TEXT NOT NULL CHECK (actor_kind IN ('user', 'binding')),
  actor_id TEXT NOT NULL,
  client_message_id TEXT NOT NULL,
  content_sha TEXT NOT NULL,
  text TEXT NOT NULL,
  recipients TEXT NOT NULL,
  parent_id TEXT REFERENCES messages (id),
  created_at REAL NOT NULL,
  UNIQUE (actor_kind, actor_id, client_message_id)
);

CREATE TABLE events (
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  seq INTEGER NOT NULL,
  event_id TEXT NOT NULL UNIQUE,
  type TEXT NOT NULL,
  actor_kind TEXT NOT NULL,
  actor_id TEXT NOT NULL,
  message_id TEXT REFERENCES messages (id),
  payload TEXT NOT NULL,
  created_at REAL NOT NULL,
  PRIMARY KEY (conversation_id, seq)
);

CREATE TABLE deliveries (
  id TEXT PRIMARY KEY,
  message_id TEXT NOT NULL REFERENCES messages (id),
  binding_id TEXT NOT NULL REFERENCES session_bindings (id),
  state TEXT NOT NULL CHECK (state IN
    ('queued', 'dispatching', 'accepted', 'consumed', 'responded', 'cancelled', 'failed', 'uncertain')),
  attempt INTEGER NOT NULL DEFAULT 0,
  native_turn_id TEXT,
  lease_generation INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  updated_at REAL NOT NULL,
  UNIQUE (message_id, binding_id)
);
CREATE INDEX deliveries_by_binding ON deliveries (binding_id, state, seq);
"""

# Phones and other owner devices. Tokens are stored as hashes; a rotated token keeps working until
# prev_expires_at so a phone that dies between the response and its own write is not stranded.
SCHEMA_V2 = """
CREATE TABLE devices (
  id TEXT PRIMARY KEY,
  label TEXT NOT NULL,
  token_sha TEXT NOT NULL UNIQUE,
  prev_token_sha TEXT,
  prev_expires_at REAL,
  disabled INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
  created_at REAL NOT NULL,
  last_seen_at REAL
);
"""

# Peer exchanges. root_id is the owner message a chain of agent messages answers; depth counts
# agent hops from it (the owner's own messages are depth 0). A collaboration is the owner's bounded
# grant for agents to address each other: an objective, a turn budget and a deadline.
SCHEMA_V3 = """
ALTER TABLE messages ADD COLUMN root_id TEXT;
ALTER TABLE messages ADD COLUMN depth INTEGER NOT NULL DEFAULT 0;
CREATE TABLE collaborations (
  conversation_id TEXT PRIMARY KEY REFERENCES conversations (id),
  objective TEXT NOT NULL,
  max_turns INTEGER NOT NULL,
  turns_used INTEGER NOT NULL DEFAULT 0,
  started_at REAL NOT NULL,
  expires_at REAL NOT NULL,
  active INTEGER NOT NULL CHECK (active IN (0, 1)),
  stopped_reason TEXT
);
"""

# Version 4: the owner removes a group from every list without losing its history.
SCHEMA_V4 = """
ALTER TABLE conversations ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
"""

# Names that databases created before schema 13 hold for the built-in model member and the connector.
LEGACY_MODEL = "bonsai"
LEGACY_CONNECTOR_NATIVE = "cody"

# Version 5: the built-in model member has the provider LEGACY_MODEL (renamed at version 13). The CHECK
# is widened in place with writable_schema (SQLite's documented route for a looser constraint); a table
# rebuild would have to rewrite every foreign key that points at session_bindings, by _widen_providers.
SCHEMA_V5 = ""
OLD_PROVIDERS = "('claude', 'codex', 'mock')"
NEW_PROVIDERS = f"('claude', 'codex', 'mock', '{LEGACY_MODEL}')"

# Version 6: the wake ladder. A delivery in flight to a session that re-wakes carries its next deadline,
# its close time, the re-wakes asked for, the ones the adapter reported sending and whether one waits for
# the adapter; every non-normal end keeps its
# reason. A binding counts expiries since it last read and is held after too many. Provider 'broker'
# is the notices member, widened like version 5.
SCHEMA_V6 = """
ALTER TABLE deliveries ADD COLUMN wake_due_at REAL;
ALTER TABLE deliveries ADD COLUMN rewakes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE deliveries ADD COLUMN rewake_wanted INTEGER NOT NULL DEFAULT 0;
ALTER TABLE deliveries ADD COLUMN wakes_sent INTEGER NOT NULL DEFAULT 0;
ALTER TABLE deliveries ADD COLUMN close_at REAL;
ALTER TABLE deliveries ADD COLUMN reason TEXT;
ALTER TABLE session_bindings ADD COLUMN expiries INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_bindings ADD COLUMN held_at REAL;
"""
V6_PROVIDERS = f"('claude', 'codex', 'mock', '{LEGACY_MODEL}', 'broker')"

# Version 7: the ChatGPT connector. Provider 'chatgpt' is its binding, widened like version 5. The tables
# hold the connector's OAuth clients and token hashes and ChatGPT's event subscriptions (connector.py).
SCHEMA_V7 = """
CREATE TABLE connector_clients (
  client_id TEXT PRIMARY KEY,
  redirect_uris TEXT NOT NULL,
  created_at REAL NOT NULL
);
CREATE TABLE connector_tokens (
  token_sha TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('access', 'refresh')),
  client_id TEXT NOT NULL,
  expires_at REAL NOT NULL,
  created_at REAL NOT NULL
);
CREATE TABLE connector_subscriptions (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  arguments TEXT NOT NULL,
  url TEXT NOT NULL,
  secret TEXT NOT NULL,
  refresh_before REAL NOT NULL,
  created_at REAL NOT NULL,
  UNIQUE (name, url)
);
"""
V7_PROVIDERS = f"('claude', 'codex', 'mock', '{LEGACY_MODEL}', 'broker', 'chatgpt')"

# Version 8: what the broker refused and why, for diagnosis. Rows older than REFUSAL_TTL and any beyond
# the newest REFUSAL_CAP are deleted on every write and read, so the table never outgrows a day.
SCHEMA_V8 = """
CREATE TABLE refusals (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at REAL NOT NULL,
  source TEXT NOT NULL,
  what TEXT NOT NULL,
  reason TEXT NOT NULL
);
CREATE INDEX refusals_at ON refusals (at)
"""
# Version 9: each subscription's renewals and the last event ChatGPT answered, so a missed wake can be told
# apart from an event ChatGPT accepted and then did not act on (2026-11-03).
SCHEMA_V9 = """
ALTER TABLE connector_subscriptions ADD COLUMN renewed_at REAL;
ALTER TABLE connector_subscriptions ADD COLUMN renewals INTEGER NOT NULL DEFAULT 0;
ALTER TABLE connector_subscriptions ADD COLUMN last_event_at REAL;
ALTER TABLE connector_subscriptions ADD COLUMN last_event_id TEXT;
ALTER TABLE connector_subscriptions ADD COLUMN last_status INTEGER
"""
# Version 10: what each sender is told about its message's deliveries (2026-11-03). A `read` row is a receipt,
# reported once to a session sender on its next read; a `failed` row is a failure notice and names the
# notice message the broker posted for it. One row of each kind per delivery at most. Every earlier
# message.accepted event gets the envelope later ones are written with (Store._add_envelopes).
SCHEMA_V10 = """
CREATE TABLE sender_notices (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  kind TEXT NOT NULL CHECK (kind IN ('read', 'failed')),
  delivery_id TEXT NOT NULL REFERENCES deliveries (id),
  message_id TEXT NOT NULL REFERENCES messages (id),
  sender_kind TEXT NOT NULL,
  sender_id TEXT NOT NULL,
  state TEXT NOT NULL,
  reason TEXT,
  at REAL NOT NULL,
  notice_message_id TEXT REFERENCES messages (id),
  reported_at REAL,
  UNIQUE (delivery_id, kind)
);
CREATE INDEX sender_notices_by_sender ON sender_notices (sender_kind, sender_id, kind, reported_at);
CREATE INDEX sender_notices_by_notice ON sender_notices (notice_message_id)
"""
# Version 11: what each session's adapter says it is at registration (2026-11-04): its version, checkout
# commit, the Claude Code and Codex releases it was built against and the runtime it found. NULL is an
# adapter from before versioning, which reads as version "0".
SCHEMA_V11 = """
ALTER TABLE session_bindings ADD COLUMN adapter TEXT
"""
# Version 12: send modes, turn state, delegated tasks, scheduled sends and the waker's starts (2026-11-11).
# A message carries how its recipient should take it; a binding keeps the turn state its adapter last
# reported. A task is one delegated piece of work between two sessions, with its events and questions. A
# scheduled send is a message the broker owes a session at due_at; its kind says why (limit_resume now) and
# the kind's own fields live in details. A waker start is one attempt to open a closed session for a queued
# scheduled send.
SCHEMA_V12 = """
ALTER TABLE messages ADD COLUMN mode TEXT NOT NULL DEFAULT 'auto'
  CHECK (mode IN ('auto', 'queue', 'steer', 'restart'));
ALTER TABLE session_bindings ADD COLUMN turn_state TEXT NOT NULL DEFAULT 'unknown'
  CHECK (turn_state IN ('busy', 'idle', 'waiting', 'unknown'));
ALTER TABLE session_bindings ADD COLUMN turn_waiting_for TEXT;
ALTER TABLE session_bindings ADD COLUMN turn_state_at REAL;
ALTER TABLE session_bindings ADD COLUMN turn_seq INTEGER NOT NULL DEFAULT 0;
CREATE TABLE tasks (
  id TEXT PRIMARY KEY,
  requester_id TEXT NOT NULL REFERENCES session_bindings (id),
  assignee_id TEXT NOT NULL REFERENCES session_bindings (id),
  parent_id TEXT REFERENCES tasks (id),
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  task TEXT NOT NULL,
  done_when TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN
    ('working', 'waiting_for_children', 'result_available', 'failed', 'cancelled')),
  outcome TEXT CHECK (outcome IN ('done', 'failed')),
  result TEXT,
  held_result TEXT,
  held_outcome TEXT CHECK (held_outcome IN ('done', 'failed')),
  delivered_at REAL,
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL,
  ended_at REAL
);
CREATE INDEX tasks_by_assignee ON tasks (assignee_id, status);
CREATE INDEX tasks_by_requester ON tasks (requester_id, status);
CREATE INDEX tasks_by_parent ON tasks (parent_id);
CREATE TABLE task_events (
  task_id TEXT NOT NULL REFERENCES tasks (id),
  seq INTEGER NOT NULL,
  type TEXT NOT NULL,
  actor_kind TEXT NOT NULL,
  actor_id TEXT NOT NULL,
  payload TEXT NOT NULL,
  created_at REAL NOT NULL,
  PRIMARY KEY (task_id, seq)
);
CREATE TABLE task_questions (
  id TEXT PRIMARY KEY,
  task_id TEXT NOT NULL REFERENCES tasks (id),
  kind TEXT NOT NULL CHECK (kind IN ('asked', 'observed')),
  text TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'withdrawn')),
  answer TEXT,
  notice_message_id TEXT REFERENCES messages (id),
  created_at REAL NOT NULL,
  closed_at REAL
);
CREATE INDEX task_questions_by_task ON task_questions (task_id, state);
CREATE TABLE scheduled_sends (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  binding_id TEXT NOT NULL REFERENCES session_bindings (id),
  text TEXT NOT NULL,
  mode TEXT NOT NULL DEFAULT 'auto' CHECK (mode IN ('auto', 'queue', 'steer', 'restart')),
  due_at REAL NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('armed', 'sent', 'skipped', 'dropped', 'not_armed', 'refused')),
  reason TEXT,
  message_id TEXT REFERENCES messages (id),
  details TEXT NOT NULL,
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL
);
CREATE INDEX scheduled_sends_by_state ON scheduled_sends (state, due_at);
CREATE INDEX scheduled_sends_by_message ON scheduled_sends (message_id);
CREATE TABLE waker_starts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  report_id TEXT NOT NULL UNIQUE,
  request_id TEXT NOT NULL REFERENCES deliveries (id),
  binding_id TEXT NOT NULL REFERENCES session_bindings (id),
  at REAL NOT NULL,
  ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
  route TEXT NOT NULL,
  detail TEXT NOT NULL
);
CREATE INDEX waker_starts_by_request ON waker_starts (request_id, at)
"""
# Version 13 stores the owner identity independently of configuration. Existing installs adopt the owner
# on their broker-notices conversation before any new owner-scoped operation is served.
SCHEMA_V13 = """
CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
"""
V13_PROVIDERS = "('claude', 'codex', 'mock', 'model', 'broker', 'chatgpt')"
# Version 14: provider 'opencode', an OpenCode session the `duplex opencode` adapter holds, widened like
# version 5. No table or row changes.
SCHEMA_V14 = ""
V14_PROVIDERS = "('claude', 'codex', 'mock', 'model', 'broker', 'chatgpt', 'opencode')"
# Version 15: the runtime contract (runtime.py). A breach is one clause failing on one runtime version, as
# one check saw it (`check`: start for registration probes and unbound adapters, run for wake and watch
# reports); at most one is live (open or fixed) per (runtime, version, clause, check). `source` is what
# showed it, and only an adapter's own verdict ('adapter', 'probe') holds sessions: first the sessions that
# reported it (`reporters`), then the whole version once two did. `transitions` counts its lifecycle
# changes, each announced once. A breach that comes back after a fix starts a new `episode`, which
# confirms afresh. A fix sets an adapter floor: a session on that version whose adapter is
# below it is held whatever the breach's state, until the owner drops the floor. A delivery keeps the
# runtime version of the session that last claimed it (null before 15, or for other runtimes);
# `deliveries_by_end` serves the sweep's scans of recent ends and reads, and covers the reads. A Codex
# adapter sends one wake line, its notice, at a time: `notice_at` is when the broker first heard of the
# one outstanding for a session (null when none is), and the wake ladder asks for no re-wake meanwhile.
SCHEMA_V15 = """
CREATE TABLE runtime_breaches (
  id TEXT PRIMARY KEY,
  runtime TEXT NOT NULL,
  runtime_version TEXT NOT NULL,
  clause TEXT NOT NULL,
  "check" TEXT NOT NULL CHECK ("check" IN ('start', 'run')),
  source TEXT NOT NULL CHECK (source IN ('adapter', 'probe', 'faults', 'correlation', 'stale_busy')),
  adapter_version TEXT NOT NULL,
  fixed_in TEXT,
  state TEXT NOT NULL CHECK (state IN ('open', 'fixed', 'closed')),
  transitions INTEGER NOT NULL,
  episode INTEGER NOT NULL DEFAULT 1,
  evidence TEXT NOT NULL,
  first_seen REAL NOT NULL,
  last_seen REAL NOT NULL,
  count INTEGER NOT NULL,
  bindings TEXT NOT NULL,
  reporters TEXT NOT NULL,
  closed_at REAL,
  closed_by TEXT,
  flags TEXT NOT NULL,
  CHECK (state != 'fixed' OR fixed_in IS NOT NULL),
  CHECK ((state = 'closed') = (closed_at IS NOT NULL))
);
CREATE UNIQUE INDEX one_live_breach ON runtime_breaches (runtime, runtime_version, clause, "check")
  WHERE state != 'closed';
CREATE TABLE adapter_floors (
  id TEXT PRIMARY KEY,
  runtime TEXT NOT NULL,
  runtime_version TEXT NOT NULL,
  clause TEXT NOT NULL,
  min_adapter TEXT NOT NULL,
  breach_id TEXT NOT NULL REFERENCES runtime_breaches (id),
  set_at REAL NOT NULL,
  UNIQUE (runtime, runtime_version, clause)
);
ALTER TABLE deliveries ADD COLUMN runtime_version TEXT;
ALTER TABLE session_bindings ADD COLUMN notice_at REAL;
CREATE INDEX deliveries_by_end ON deliveries (state, updated_at, runtime_version, binding_id)
"""
# Schema 16: a notices conversation (kind `notices`) holds one sender's status notices to one session: owner
# the sender (a named service), `dm_binding_id` the session, no delivery, so nothing in it wakes the session,
# which reads it on demand up to `read_seq` (the conversation event sequence it has read through). Every
# direct conversation a service owned becomes its notices conversation (`_notices_from_services`).
SCHEMA_V16 = """
ALTER TABLE conversations ADD COLUMN read_seq INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX one_notices ON conversations (owner, dm_binding_id) WHERE kind = 'notices'
"""
# Schema 17: a named service is an actor of its own kind, `service`, never `user` (the owner). The kind CHECKs
# widen in place, and every row and envelope that named a user other than the owner names a service
# (`_services_as_actors`).
SCHEMA_V17 = ""
# A service request's answer deadline: set once when the request is admitted (`deliveries.answer_by`), never
# moved by a state change, so no requeue, re-registration or held queue keeps a request open past it. 24
# hours, the broker's delivery window (DEFAULT_DELIVERY_GONE_HOURS) but fixed, not that option: the longest a
# turn legitimately holds a delivery anywhere in the broker is the ladder's 12-hour grace for a Codex task
# whose line is still in a turn (NOTICE_GRACE), the Codex app-server adapter ends a turn at 30 minutes
# (duplex_codex.TURN_TIMEOUT) and the ladder closes an unread delivery at 20 minutes; a request also waits in
# the queue behind the session's own turns, so the deadline allows one longest turn ahead of it and one for
# it. A hung request blocks its session's requests behind it for a day at most, never the weeks a delivery
# window set to 720 hours would. A turn that needs longer says so for that one request (`extend_request`).
REQUEST_ANSWER_HOURS = 24
REQUEST_ANSWER_WINDOW = REQUEST_ANSWER_HOURS * 3600
# The longest a request stays open, extensions included: three answer windows from its admission. No turn the
# broker knows holds a delivery past 12 hours (above), so one still extending after three days is a loop, not
# work, and this bounds how long it holds its session's requests behind it.
REQUEST_MAX_OPEN_HOURS = 3 * REQUEST_ANSWER_HOURS
REQUEST_MAX_OPEN = REQUEST_MAX_OPEN_HOURS * 3600
# Schema 18: a service request's answer deadline (REQUEST_ANSWER_WINDOW). Each request stored before it gets
# its admission time, the message's, plus the window.
SCHEMA_V18 = f"""
ALTER TABLE deliveries ADD COLUMN answer_by REAL;
UPDATE deliveries SET answer_by = (SELECT m.created_at FROM messages m WHERE m.id = deliveries.message_id)
  + {REQUEST_ANSWER_WINDOW}
  WHERE message_id IN (SELECT id FROM messages WHERE actor_kind = 'service');
CREATE INDEX deliveries_by_answer ON deliveries (answer_by) WHERE answer_by IS NOT NULL
"""
# Schema 19: schema 16 left in flight the deliveries a service's notices had before notices stopped being
# delivered, schema 18 gave each a deadline, and its sweep failed them as unanswered requests. Each one still
# open ends (NOTICE_ENDS_AS), each the sweep failed takes the notice reason instead, and none keeps a deadline
# (`_end_delivered_notices`).
SCHEMA_V19 = ""
# Schema 20: a request's turn. A request goes out only to a session that reads neither busy nor waiting, so
# its hand-over starts its turn: `session_bindings.turn_request` is the request last handed over, set by the
# claim that hands it out and cleared only by an idle reading after busy or waiting, the turn's end (an idle
# read before the turn began leaves it). A busy reading never sets it, a registration of the same session
# keeps it, and a turn the session starts after that idle is its own. A
# request's turn holds the session's queue until it reads idle or that request's deadline passes
# (`_turn_released`, by `request_deadline`). At the upgrade, a session busy or waiting since after the last
# request handed to it is in that request's turn, ended or not (`_turns_of_requests`); every other binding
# starts null.
SCHEMA_V20 = """
ALTER TABLE session_bindings ADD COLUMN turn_request TEXT
"""
# Schema 21: when the request's turn was first seen running (`session_bindings.turn_request_began_at`), set
# by the first busy or waiting reading after the hand-over. Once it is set, an idle reading ends the turn
# whatever came between, so a registration or an `unknown` reading between busy and idle no longer leaves
# the request owning the session's next turn. Every binding starts null.
SCHEMA_V21 = """
ALTER TABLE session_bindings ADD COLUMN turn_request_began_at REAL
"""
# Schema 22 enrolls native Antigravity sessions through the shared provider registry. The
# existing constraint-widening migration preserves every binding, conversation and delivery.
SCHEMA_V22 = ""
V22_PROVIDERS = "('claude', 'codex', 'opencode', 'antigravity', 'mock', 'model', 'broker', 'chatgpt')"
# Schema 23: who each session's adapter says it is (`Estate-*` headers), from its
# Estate-Client and Estate-Orch headers. Recorded for attribution and never checked; NULL is an adapter that
# declares nothing, which every binding from before reads as.
SCHEMA_V23 = """
ALTER TABLE session_bindings ADD COLUMN declared_client TEXT;
ALTER TABLE session_bindings ADD COLUMN declared_orch TEXT
"""
SCHEMA_V24 = f"""
CREATE TABLE session_roles (
  role TEXT PRIMARY KEY CHECK (role = '{ORCHESTRATOR_ROLE}'),
  binding_id TEXT NOT NULL REFERENCES session_bindings (id)
)
"""
SCHEMA_V25 = """
ALTER TABLE session_bindings ADD COLUMN last_activity_at REAL;
CREATE INDEX aged_bindings_by_activity ON session_bindings (COALESCE(last_activity_at, created_at))
  WHERE active = 1;
CREATE INDEX armed_sends_by_binding ON scheduled_sends (binding_id) WHERE state = 'armed';
CREATE INDEX messages_by_time ON messages (created_at);
CREATE INDEX accepted_by_message ON events (message_id) WHERE type = 'message.accepted';
CREATE INDEX unread_task_results ON tasks (requester_id)
  WHERE status IN ('result_available', 'failed') AND delivered_at IS NULL;
CREATE TABLE session_handoffs (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN
    ('requester', 'assignee', 'delivery', 'task_delivery', 'resume')),
  item_id TEXT NOT NULL,
  source_id TEXT NOT NULL REFERENCES session_bindings (id),
  target_id TEXT REFERENCES session_bindings (id),
  offer_id TEXT UNIQUE REFERENCES messages (id),
  offers INTEGER NOT NULL DEFAULT 0,
  created_at REAL NOT NULL,
  acknowledged_at REAL,
  CHECK (offer_id IS NULL OR target_id IS NOT NULL),
  CHECK (acknowledged_at IS NULL OR offer_id IS NOT NULL),
  UNIQUE (kind, item_id)
);
CREATE INDEX handoffs_by_target ON session_handoffs (target_id, created_at);
CREATE INDEX waiting_handoffs ON session_handoffs (created_at, id)
  WHERE offer_id IS NULL AND kind != 'task_delivery';
WITH activity (binding_id, at) AS (
  SELECT actor_id, MAX(created_at) FROM messages WHERE actor_kind = 'binding' GROUP BY actor_id
  UNION ALL
  SELECT actor_id, MAX(created_at) FROM events
    WHERE actor_kind = 'binding' AND (type IN ('delivery.taken', 'delivery.read_late')
      OR (type = 'delivery.changed' AND json_extract(payload, '$.state') IN ('consumed', 'responded')
        AND json_extract(payload, '$.binding_id') = actor_id)) GROUP BY actor_id
  UNION ALL
  SELECT actor_id, MAX(created_at) FROM task_events WHERE actor_kind = 'binding' GROUP BY actor_id
  UNION ALL
  -- v24 recorded the change time, not the time of each poll. Recover an ended turn
  -- without treating the first idle sample (or its later heartbeat) as a new turn.
  SELECT id, turn_state_at FROM session_bindings
    WHERE turn_state IN ('busy', 'waiting') OR (turn_state = 'idle' AND turn_seq > 1)
  UNION ALL
  SELECT sender_id, MAX(reported_at) FROM sender_notices
    WHERE sender_kind = 'binding' AND kind = 'read' GROUP BY sender_id
), latest AS (
  SELECT binding_id, MAX(at) AS at FROM activity GROUP BY binding_id
)
UPDATE session_bindings AS b SET last_activity_at = MAX(b.created_at, latest.at)
  FROM latest WHERE b.id = latest.binding_id AND latest.at IS NOT NULL
"""
# Allow a busy orchestrator to receive existing task offers. Leave claimed offers and ordinary mail alone.
SCHEMA_V26 = f"""
UPDATE messages SET mode = 'auto'
  WHERE actor_kind = 'binding' AND actor_id = '{BROKER_BINDING_ID}' AND mode = 'queue'
    AND id IN (
      SELECT h.offer_id FROM session_handoffs h
        JOIN deliveries d ON d.message_id = h.offer_id AND d.binding_id = h.target_id
        WHERE h.kind IN ('requester', 'assignee') AND h.acknowledged_at IS NULL AND d.state = 'queued'
    )
"""
# Schema 27: flows (flows.py). A definition is kept per name and digest, and the digest the owner approved is
# kept apart from the canonical text it covers, so a changed text no longer matches its approval. A run's
# steps and its check runs are rows; its transitions are events in its own conversation. Runner tokens are
# kept as hashes, one host each. A device decides gates and approvals only once the owner allows it.
SCHEMA_V27 = """
CREATE TABLE flow_definitions (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  digest TEXT NOT NULL,
  source TEXT NOT NULL,
  canonical TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('proposed', 'approved', 'rejected', 'retired', 'revoked')),
  approved_digest TEXT,
  proposed_by_kind TEXT NOT NULL,
  proposed_by_id TEXT NOT NULL,
  decided_by TEXT,
  decided_at REAL,
  note TEXT,
  next_run_at REAL,
  created_at REAL NOT NULL,
  UNIQUE (name, digest)
);
CREATE INDEX flow_definitions_by_name ON flow_definitions (name, state);
CREATE TABLE flow_runs (
  id TEXT PRIMARY KEY,
  definition_id TEXT NOT NULL REFERENCES flow_definitions (id),
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  inputs TEXT NOT NULL,
  started_by_kind TEXT NOT NULL,
  started_by_id TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('running', 'done', 'failed', 'cancelled')),
  reason TEXT,
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL,
  ended_at REAL
);
CREATE INDEX flow_runs_by_status ON flow_runs (status, created_at);
CREATE TABLE flow_steps (
  run_id TEXT NOT NULL REFERENCES flow_runs (id),
  step_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('task', 'check', 'gate', 'notify')),
  position INTEGER NOT NULL,
  state TEXT NOT NULL CHECK (state IN
    ('pending', 'running', 'checking', 'waiting', 'passed', 'failed', 'cancelled')),
  attempt INTEGER NOT NULL DEFAULT 0,
  task_id TEXT REFERENCES tasks (id),
  decision TEXT CHECK (decision IN ('approve', 'reject')),
  decided_by TEXT,
  note TEXT,
  detail TEXT,
  updated_at REAL NOT NULL,
  PRIMARY KEY (run_id, step_id)
);
CREATE UNIQUE INDEX flow_steps_by_task ON flow_steps (task_id) WHERE task_id IS NOT NULL;
CREATE TABLE flow_runners (
  id TEXT PRIMARY KEY,
  host TEXT NOT NULL,
  token_sha TEXT NOT NULL UNIQUE,
  revoked INTEGER NOT NULL DEFAULT 0 CHECK (revoked IN (0, 1)),
  created_at REAL NOT NULL,
  last_seen_at REAL
);
CREATE TABLE flow_checks (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES flow_runs (id),
  step_id TEXT NOT NULL,
  attempt INTEGER NOT NULL,
  host TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'passed', 'failed', 'refused', 'cancelled')),
  runner_id TEXT REFERENCES flow_runners (id),
  exit_code INTEGER,
  output TEXT,
  timeout REAL NOT NULL,
  created_at REAL NOT NULL,
  claimed_at REAL,
  finished_at REAL,
  UNIQUE (run_id, step_id, attempt)
);
CREATE INDEX flow_checks_queued ON flow_checks (host, created_at) WHERE state = 'queued';
ALTER TABLE devices ADD COLUMN decides_gates INTEGER NOT NULL DEFAULT 0 CHECK (decides_gates IN (0, 1))
"""
# Schema 29 enrolls native Grok, Gemini CLI, Cursor, Pi and Devin sessions through the shared provider
# registry. The constraint-widening migration (WIDEN) preserves every binding, conversation and delivery.
SCHEMA_V29 = ""
SCHEMA_V30 = """
CREATE TABLE task_delegations (
  requester_id TEXT NOT NULL REFERENCES session_bindings (id),
  idempotency_key TEXT NOT NULL,
  request_digest TEXT NOT NULL,
  task_id TEXT NOT NULL UNIQUE REFERENCES tasks (id),
  PRIMARY KEY (requester_id, idempotency_key)
)
"""
# Schema 31: computers connected with the panel's command (connect.py), each with an enrollment token of its
# own, and the computer each session was registered from; none for one enrolled with the option's token.
SCHEMA_V31 = """
CREATE TABLE computers (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  token_sha TEXT NOT NULL UNIQUE,
  created_at REAL NOT NULL,
  last_seen_at REAL
);
ALTER TABLE session_bindings ADD COLUMN computer_id TEXT
"""
# A delivery `d` some path ended because it took the delivery for a request: the deadline sweep (failed or
# uncertain), the delivery window's end of a read, unanswered one, or a retire's end of one (both failed).
# Other ends, such as REREGISTERED, are any delivery's. Its arguments: REQUEST_EXPIRED, READ_UNANSWERED,
# OWNER_RETIRED.
ENDED_AS_REQUEST = (
    "((d.state IN ('failed', 'uncertain') AND instr(d.reason, ?) = 1)"
    " OR (d.state = 'failed' AND (instr(d.reason, ?) = 1 OR d.reason = ?)))"
)
REFUSAL_TTL = 24 * 3600.0
REFUSAL_CAP = 1000
WIDEN = {
    5: (OLD_PROVIDERS, NEW_PROVIDERS),
    6: (NEW_PROVIDERS, V6_PROVIDERS),
    7: (V6_PROVIDERS, V7_PROVIDERS),
    13: (V7_PROVIDERS, V13_PROVIDERS),
    14: (V13_PROVIDERS, V14_PROVIDERS),
    22: (V14_PROVIDERS, V22_PROVIDERS),
    29: (V22_PROVIDERS, PROVIDER_SQL),
}
# CHECK constraints a step widens in place, as (table, before, after): SQLite cannot alter a CHECK, and a
# rebuild would rewrite every foreign key that names the table.
RECHECK = {
    16: (
        (
            "conversations",
            "CHECK (kind IN ('group', 'direct'))",
            "CHECK (kind IN ('group', 'direct', 'notices'))",
        ),
        (
            "conversations",
            "CHECK ((kind = 'direct') = (dm_binding_id IS NOT NULL))",
            "CHECK ((kind IN ('direct', 'notices')) = (dm_binding_id IS NOT NULL))",
        ),
    ),
    17: (
        (
            "conversation_members",
            "CHECK (member_kind IN ('user', 'binding'))",
            "CHECK (member_kind IN ('user', 'binding', 'service'))",
        ),
        (
            "messages",
            "CHECK (actor_kind IN ('user', 'binding'))",
            "CHECK (actor_kind IN ('user', 'binding', 'service'))",
        ),
    ),
}

MIGRATIONS = {
    1: SCHEMA,
    2: SCHEMA_V2,
    3: SCHEMA_V3,
    4: SCHEMA_V4,
    5: SCHEMA_V5,
    6: SCHEMA_V6,
    7: SCHEMA_V7,
    8: SCHEMA_V8,
    9: SCHEMA_V9,
    10: SCHEMA_V10,
    11: SCHEMA_V11,
    12: SCHEMA_V12,
    13: SCHEMA_V13,
    14: SCHEMA_V14,
    15: SCHEMA_V15,
    16: SCHEMA_V16,
    17: SCHEMA_V17,
    18: SCHEMA_V18,
    19: SCHEMA_V19,
    20: SCHEMA_V20,
    21: SCHEMA_V21,
    22: SCHEMA_V22,
    23: SCHEMA_V23,
    24: SCHEMA_V24,
    25: SCHEMA_V25,
    26: SCHEMA_V26,
    27: SCHEMA_V27,
    29: SCHEMA_V29,
    30: SCHEMA_V30,
    31: SCHEMA_V31,
}
# Schema 28: spawned workers (spawns.py), a session or the owner asking a host's waker to start a new headless
# session, and the hosts whose wakers take such requests. Schema 27 is the flows feature's, on its own branch:
# until it merges, step 27 is empty here, and once it does its own entry stands and this default does nothing.
SCHEMA_V28 = """
CREATE TABLE spawns (
  id TEXT PRIMARY KEY,
  requester_kind TEXT NOT NULL CHECK (requester_kind IN ('user', 'binding')),
  requester_id TEXT NOT NULL,
  host TEXT NOT NULL,
  runtime TEXT NOT NULL CHECK (runtime IN ('claude', 'codex')),
  workspace TEXT NOT NULL,
  model TEXT,
  title TEXT NOT NULL,
  task TEXT NOT NULL,
  done_when TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('awaiting_approval', 'requested', 'claimed', 'starting', 'registered',
    'released', 'failed', 'expired')),
  reason TEXT,
  token_sha TEXT UNIQUE,
  native_id TEXT,
  binding_id TEXT REFERENCES session_bindings (id),
  task_id TEXT REFERENCES tasks (id),
  conversation_id TEXT REFERENCES conversations (id),
  pid INTEGER,
  release_requested_at REAL,
  release_reason TEXT,
  created_at REAL NOT NULL,
  updated_at REAL NOT NULL,
  expires_at REAL,
  claimed_at REAL,
  started_at REAL,
  registered_at REAL,
  ended_at REAL
);
CREATE INDEX spawns_by_host ON spawns (host, state, created_at);
CREATE INDEX spawns_by_requester ON spawns (requester_kind, requester_id, created_at);
CREATE TABLE spawn_hosts (
  host TEXT PRIMARY KEY,
  seen_at REAL NOT NULL,
  policy TEXT NOT NULL
)
"""
MIGRATIONS.setdefault(27, "")
MIGRATIONS[28] = SCHEMA_V28
# Steps that rewrite existing rows after their schema change: the Store method to run.
REWRITES = {
    10: "_add_envelopes",
    13: "_adopt_owner_and_model",
    16: "_notices_from_services",
    17: "_services_as_actors",
    19: "_end_delivered_notices",
    20: "_turns_of_requests",
}
REMOVED = "the owner removed this group"
# Why a status notice queued before schema 16 was never handed over.
NOTICE_NOT_DELIVERED = "a status notice is read on demand (bridge_notices), never delivered"
# Why a delivery of a notice from before schema 16 ended: it was never a request and takes no answer.
NOTICE_DELIVERED_BEFORE = (
    "a status notice delivered before notices stopped being delivered; it takes no answer"
)
# How such a delivery ends from each open state: never handed over, handed over and not known read, read.
NOTICE_ENDS_AS: dict[DeliveryState, DeliveryState] = {
    "queued": "cancelled",
    "dispatching": "uncertain",
    "accepted": "uncertain",
    "consumed": "responded",
}
# Notices a session reads in one call at most.
NOTICES_LIMIT = 200
# A service request's delivery is answerable while handed to the session and not yet answered; only the
# broker moves it to responded, when the answer is stored.
ANSWERABLE: tuple[DeliveryState, ...] = ("accepted", "consumed")
# A request's state as its service reads it, from its delivery's: `delivered` is exactly ANSWERABLE, so a
# refusal that names the state never contradicts what the record shows. A delivery being handed over
# (dispatching) is not with the session yet and takes no answer, so it still reads queued.
REQUEST_STATE: dict[str, str] = {
    "queued": "queued",
    "dispatching": "queued",
    "accepted": "delivered",
    "consumed": "delivered",
    "responded": "answered",
    "cancelled": "cancelled",
    "failed": "failed",
    "uncertain": "failed",
}
# What a request's delivery reads as it ends at its deadline; its record then reads `expired`.
REQUEST_EXPIRED = "no answer by its deadline"
# How the delivery window ended a request its session read and never answered, from 0.15.6 to 0.15.8; a
# request now ends by its deadline alone. Schema 19 reads it (ENDED_AS_REQUEST).
READ_UNANSWERED = "the session read it and gave no answer"
# Why every open delivery to a retired session ends; a read, unanswered request ends `failed` with it.
OWNER_RETIRED = "the owner retired the session"
# A request not yet ended, and what each such state says of where it was stuck when its deadline came.
REQUEST_STUCK: dict[str, str] = {
    "queued": "still queued, never handed to the session",
    "dispatching": "being handed to the session",
    "accepted": "with the session, unread or in a turn that did not end",
    "consumed": "read by the session and not answered",
}
# How each request state ends at its deadline: in flight it may have run (uncertain), else it failed.
REQUEST_EXPIRES_AS: dict[str, DeliveryState] = {
    "queued": "failed",
    "dispatching": "uncertain",
    "accepted": "uncertain",
    "consumed": "failed",
}
# The requests past their deadline and not yet ended.
_DUE_REQUESTS = (
    "FROM deliveries d JOIN messages m ON m.id = d.message_id"
    f" WHERE d.state IN ({', '.join('?' * len(REQUEST_STUCK))}) AND d.answer_by <= ? AND {IS_REQUEST}"
)


def request_state(state: str, reason: str | None, answer_by: float | None, now: float) -> str:
    """A request's state as its service reads it: REQUEST_STATE, except `expired` once its deadline has
    passed unanswered, whether or not a sweep has ended its delivery yet. It is what `_open_requests`
    answers, so the record never shows answerable a request that takes no answer."""
    if reason is not None and reason.startswith(REQUEST_EXPIRED):
        return "expired"
    if state in REQUEST_STUCK and answer_by is not None and now >= answer_by:
        return "expired"
    return REQUEST_STATE[state]


# The wake ladder (ladder.py) runs on the in-flight deliveries to a session that declares `rewake: verified`
# and closes each at a time it fixes when the delivery joins it: hand-over plus its window, 20 minutes with
# the default options. While the adapter says its wake line is still outstanding (a Codex line in the
# thread's queue or in a running turn) it waits NOTICE_GRACE past that, since a turn can run for hours.
REWAKE_CAPABILITY = "rewake"
NOTICE_GRACE = 12 * 3600.0
# The ladder's window with its default options (ladder.Policy().window); the app gives the Store the window
# of the options it runs with.
DEFAULT_LADDER_WINDOW = 300.0 + 3 * 300.0


def ladder_closes_at(close_at: float, notice_at: float | None) -> float:
    """When the wake ladder closes a delivery it fixed `close_at` for, given the adapter's outstanding
    notice (`session_bindings.notice_at`). The ladder's sweep and a request's deadline both read it."""
    return close_at if notice_at is None else close_at + NOTICE_GRACE


@dataclass(frozen=True)
class RequestDeadline:
    """When a request ends unanswered by the clocks that run on it, and which clock that is: `answer`, its
    answer deadline (`answer_by`, the deadline sweep's), or `ladder`, the wake ladder's close of a request
    handed to a session that declares `rewake` and not yet read. Every other end is something that happens
    (an answer, a stop, a retire, a re-registration, its session gone the delivery window), not a clock."""

    at: float
    clock: Literal["answer", "ladder"]


def request_deadline(answer_by: float, ladder_close: float | None) -> RequestDeadline:
    """The clock that ends a request first: the ladder's close when it has one and that comes first, else
    its answer deadline."""
    if ladder_close is not None and ladder_close < answer_by:
        return RequestDeadline(ladder_close, "ladder")
    return RequestDeadline(answer_by, "answer")


# Requests one service may send one session in any window of REQUEST_WINDOW seconds: each one wakes it once.
REQUEST_WAKES = 20
REQUEST_WINDOW = 3600
GROUP_REMOVED = "group removed"
MAX_COLLABORATION_TURNS = 12
MAX_COLLABORATION_MINUTES = 60
SESSION_OBJECTIVE_CHARS = (
    120  # of a peer message's first line, as the objective of the collaboration it starts
)


class BrokerError(Exception):
    code = "error"


class NotFound(BrokerError):
    code = "not_found"


class Forbidden(BrokerError):
    code = "forbidden"


class Conflict(BrokerError):
    code = "conflict"


class Invalid(BrokerError):
    code = "invalid"


class ModeUnsupported(Invalid):
    """The post asked for a send mode a recipient cannot take; the detail names each one and what it can."""

    code = "mode_unsupported"


class TasksUnsupported(Invalid):
    """A task names a session whose adapter does not declare `tasks`: it has no tool to act on the notices."""

    code = "tasks_unsupported"


class NoRecipient(Invalid):
    """A post would reach nobody; the detail names who the caller can address."""

    code = "no_recipient"


class Stopped(BrokerError):
    """The owner stopped this service's requests to the session."""

    code = "stopped"


class TooManyRequests(BrokerError):
    """A service has woken a session as often as it may for now; `retry_after` is when it may again."""

    code = "too_many_requests"

    def __init__(self, detail: str, retry_after: int) -> None:
        super().__init__(detail)
        self.retry_after = retry_after


class Gone(BrokerError):
    """The token belongs to a session the owner retired: its adapter should stop, not re-register."""

    code = "gone"


@dataclass(frozen=True)
class Actor:
    kind: ActorKind
    id: str

    @staticmethod
    def user(name: str) -> Actor:
        return Actor("user", name)

    @staticmethod
    def binding(binding_id: str) -> Actor:
        return Actor("binding", binding_id)

    @staticmethod
    def service(name: str) -> Actor:
        return Actor("service", name)


@dataclass(frozen=True)
class Declared:
    """Who a caller says it is: the client (claude, codex, opencode, antigravity, grok, gemini, cursor, pi,
    devin, host:<unit>) and the orchestrator session it runs under. Recorded for attribution, never
    checked, so nothing is gated on it."""

    client: str
    orch: str | None = None


@dataclass(frozen=True)
class OrchestratorRole:
    state: Literal["unassigned", "inactive", "active"]
    binding_id: str | None = None
    role: str = ORCHESTRATOR_ROLE


@dataclass(frozen=True)
class Binding:
    id: str
    provider: Provider
    native_id: str
    title: str
    workspace: str
    endpoint_ref: str
    capabilities: dict[str, Any]
    lease_generation: int
    active: bool
    heartbeat_at: float | None
    created_at: float
    last_activity_at: float
    expiries: int = 0  # deliveries closed unread in a row since the session last read
    held_at: float | None = None  # nothing is handed out while set
    adapter: dict[str, Any] | None = None  # what its adapter reported at registration
    turn_state: str = "unknown"  # what the adapter last reported; registration resets it
    turn_waiting_for: str | None = None
    turn_state_at: float | None = None
    turn_seq: int = 0  # the newest reading applied under this lease; registration resets it
    declared: Declared | None = None  # what its adapter last declared; registration replaces it

    @property
    def last_contact(self) -> float:
        heartbeat = self.created_at if self.heartbeat_at is None else self.heartbeat_at
        return max(self.last_activity_at, heartbeat)

    @property
    def takes_tasks(self) -> bool:
        """Whether its adapter declared tools that act on task notices."""
        return self.capabilities.get("tasks") is True

    @property
    def proxy_only(self) -> bool:
        return self.capabilities.get("proxy_only") is True

    @property
    def on_demand(self) -> bool:
        return self.capabilities.get("delivery") == "on_demand"

    @property
    def send_modes(self) -> tuple[str, ...]:
        """The send modes this binding takes: what its adapter declared, else auto alone."""
        declared = self.capabilities.get("send_modes")
        if isinstance(declared, list):
            modes = tuple(m for m in SEND_MODES if m in declared)
            if modes:
                return modes
        return ("auto",)


@dataclass(frozen=True)
class Device:
    id: str
    label: str
    disabled: bool
    created_at: float
    last_seen_at: float | None


@dataclass(frozen=True)
class Conversation:
    id: str
    kind: Kind
    title: str
    owner: str
    mode: Mode
    dm_binding_id: str | None
    paused: bool
    archived: bool = False


@dataclass(frozen=True)
class Message:
    id: str
    conversation_id: str
    actor: Actor
    client_message_id: str
    text: str
    recipients: tuple[str, ...]
    parent_id: str | None
    created_at: float
    root_id: str | None = None
    depth: int = 0
    mode: str = "auto"


@dataclass(frozen=True)
class Member:
    kind: ActorKind
    id: str
    title: str
    provider: Provider | None
    active: bool
    adapter: dict[str, Any] | None = None
    adapter_behind: bool | None = None
    idle: bool = False
    send_modes: tuple[str, ...] = ()
    declared: Declared | None = None
    expired: bool = False
    last_activity_at: float | None = None


@dataclass(frozen=True)
class Collaboration:
    conversation_id: str
    objective: str
    max_turns: int
    turns_used: int
    started_at: float
    expires_at: float
    active: bool
    stopped_reason: str | None


@dataclass(frozen=True)
class Delivery:
    id: str
    message_id: str
    binding_id: str
    state: DeliveryState
    attempt: int
    native_turn_id: str | None
    lease_generation: int
    rewakes: int = 0  # re-wakes the broker asked for
    reason: str | None = None
    wakes_sent: int = 0  # re-wakes the adapter reported sending


@dataclass(frozen=True)
class Event:
    conversation_id: str
    seq: int
    event_id: str
    type: str
    actor: Actor
    message_id: str | None
    payload: dict[str, Any]
    created_at: float


@dataclass(frozen=True)
class PostResult:
    message: Message
    deliveries: tuple[Delivery, ...]
    created: bool
    # A session's group post that went to no session: the owner alone reads it, in the panel.
    owner_only: bool = False


# What a session is told when its post reached the owner alone; `{owner}` is the owner's name.
OWNER_ONLY = (
    "Only {owner}, in the panel: no session received this."
    " To reach a session, send again with to=[its title]."
)


def _owner_only(conversation: Conversation, actor: Actor, deliveries: tuple[Delivery, ...]) -> bool:
    return conversation.kind == "group" and actor.kind == "binding" and not deliveries


@dataclass(frozen=True)
class DeliveryView:
    """One recipient's delivery as a conversation member sees it."""

    delivery: Delivery
    recipient_title: str
    updated_at: float
    read_at: float | None = None  # when it first reached consumed or responded


@dataclass(frozen=True)
class MessageRecord:
    """One message by id: where it sits, each recipient's delivery, and its own events in order."""

    message: Message
    seq: int
    deliveries: tuple[DeliveryView, ...]
    events: tuple[Event, ...]


@dataclass(frozen=True)
class RedirectResult:
    """The owner's copy of a message for the right session. `moved`: the source was still queued
    and is cancelled; `copied`: the source had already gone out and keeps its state."""

    source: Delivery
    message: Message
    delivery: Delivery
    disposition: Literal["moved", "copied"]
    created: bool


@dataclass(frozen=True)
class Receipt:
    """One recipient's first read of a session's message, told to that session once."""

    message_id: str
    conversation_id: str
    recipient: str
    state: DeliveryState
    read_at: float
    sent_at: float


def _new_id() -> str:
    return uuid.uuid4().hex


def utc_iso(at: float) -> str:
    """A broker time as UTC ISO 8601 with a Z."""
    return datetime.fromtimestamp(at, UTC).isoformat().replace("+00:00", "Z")


def _content_sha(conversation_id: str, text: str, recipients: Sequence[str], parent_id: str | None) -> str:
    body = json.dumps([conversation_id, text, sorted(recipients), parent_id], separators=(",", ":"))
    return hashlib.sha256(body.encode()).hexdigest()


def _token_sha(token: str) -> str:
    return hashlib.sha256(token.encode()).hexdigest()


def _declared_columns(declared: Declared | None) -> tuple[str | None, str | None]:
    return (None, None) if declared is None else (declared.client, declared.orch)


def _declared_of(row: sqlite3.Row) -> Declared | None:
    # A migration before schema 23 names parties in rows that do not have these columns yet. A Row's own
    # `in` tests values, so the names are read from keys().
    if "declared_client" not in row.keys() or not row["declared_client"]:  # noqa: SIM118
        return None
    return Declared(row["declared_client"], row["declared_orch"])


def version_key(version: str) -> tuple[int, ...]:
    """A release number as integers, trailing zeros dropped (1.0 equals 1.0.0); anything else is 0."""
    found = re.match(r"v?(\d+(?:\.\d+)*)", version.strip())
    parts = [int(p) for p in found.group(1).split(".")] if found else [0]
    while len(parts) > 1 and parts[-1] == 0:
        parts.pop()
    return tuple(parts)


# Each runtime's key in what an adapter reports at registration (`adapter.runtime`).
RUNTIME_KEYS = {"claude": "claude_code", "codex": "codex", "grok": "grok"}


def runtime_of(binding: Binding) -> tuple[str, str] | None:
    """The (runtime, version) a Claude Code or Codex session runs, from what its adapter reported at
    registration; None for any other session, or one whose runtime version is not known."""
    key = RUNTIME_KEYS.get(binding.provider)
    found = (binding.adapter or {}).get("runtime")
    version = found.get(key) if key is not None and isinstance(found, dict) else None
    if not isinstance(version, str) or not version or version == "unknown":
        return None
    return binding.provider, version


CONFIRMATIONS = 2  # reporting sessions that make a breach hold its whole runtime version


def runtime_hold(db: sqlite3.Connection, binding: Binding) -> dict[str, str] | None:
    """What holds a session on its runtime version (runtime.py), or None. An adapter floor its adapter is
    below; or an open breach that the session reported, or that two sessions reported, while its adapter is
    no newer than the newest that showed it. Only an adapter's own verdict makes a reporter, so a guess holds
    nothing. The ladder's hold is `held_at`."""
    found = runtime_of(binding)
    if found is None:
        return None
    mine = version_key(adapter_version(binding))
    for row in db.execute(
        "SELECT id, clause, min_adapter FROM adapter_floors WHERE runtime = ? AND runtime_version = ?"
        " ORDER BY clause",
        found,
    ):
        if mine < version_key(row["min_adapter"]):
            return {
                "kind": "floor",
                "floor_id": row["id"],
                "clause": row["clause"],
                "min_adapter": row["min_adapter"],
            }
    for row in db.execute(
        "SELECT id, clause, adapter_version, reporters FROM runtime_breaches WHERE runtime = ?"
        " AND runtime_version = ? AND state = 'open' ORDER BY first_seen",
        found,
    ):
        reporters = json.loads(row["reporters"])
        scope = binding.id in reporters or len(reporters) >= CONFIRMATIONS
        if scope and mine <= version_key(row["adapter_version"]):
            return {"kind": "breach", "breach_id": row["id"], "clause": row["clause"]}
    return None


def adapter_version(binding: Binding) -> str:
    """The version a binding's adapter reported; an adapter that reported nothing is "0"."""
    return str((binding.adapter or {}).get("version") or "0")


def adapter_behind(binding: Binding, highest: str) -> bool | None:
    """Whether the binding's adapter is older than `highest`; None for a binding without an adapter."""
    if binding.provider not in ADAPTER_PROVIDERS:
        return None
    return version_key(adapter_version(binding)) < version_key(highest)


# A binding's token_sha after the owner releases it: no token hashes to it, and the next
# registration of that session takes the binding.
RELEASED = "released:"
HEARTBEAT_EVERY = 300.0  # seconds between persisted contacts
DEFAULT_BINDING_IDLE_HOURS = 6
DEFAULT_DELIVERY_GONE_HOURS = 24  # an open delivery to a session gone this long ends with the reason


Listener = Callable[[Sequence["Event"]], None]


def may_claim(
    mode: str,
    in_flight: set[str] | frozenset[str],
    binding: Binding,
    *,
    request: bool = False,
    request_in_flight: bool = False,
    turn_released: bool = False,
) -> bool:
    """Whether the head of a session's queue, in this mode, may be handed to its adapter now. Every rule
    about when a delivery goes out is here, so no path can apply one and miss another.

    A delivery handed over and not yet confirmed (`dispatching`) blocks everything behind it. A service
    request is a turn of its own: as head it goes out as a queue-mode one does, whatever its stored mode,
    only with nothing in flight and no busy or waiting turn, and while one is in flight nothing goes out,
    so nothing is steered into its turn and it is never steered into another. One taken into a running turn
    (`accepted`) blocks the queue unless the head is auto, steer or restart and the adapter declares
    `steer`, which is how it joins or interrupts that turn. A queue-mode head waits for the end of a busy or
    waiting turn, unless that turn is a request's and the request's deadline has passed (`turn_released`)."""
    if "dispatching" in in_flight or request_in_flight:
        return False
    if request:
        mode = "queue"
    if in_flight and (mode == "queue" or "steer" not in binding.send_modes):
        return False
    return not (mode == "queue" and binding.turn_state in HOLDS_QUEUE and not turn_released)


def is_request(db: sqlite3.Connection, message_id: str) -> bool:
    """Whether a stored message is a service's request: IS_REQUEST, run on it."""
    row = db.execute(f"SELECT {IS_REQUEST} FROM messages m WHERE m.id = ?", (message_id,)).fetchone()
    return row is not None and bool(row[0])


class Store:
    def __init__(
        self,
        path: Path | str,
        now: Callable[[], float] = time.time,
        owner: str = "owner",
        *,
        binding_idle_hours: int = DEFAULT_BINDING_IDLE_HOURS,
        delivery_gone_hours: int = DEFAULT_DELIVERY_GONE_HOURS,
    ) -> None:
        self._now = now
        self._binding_idle_seconds = binding_idle_hours * 3600
        self._delivery_gone_seconds = delivery_gone_hours * 3600
        # The wake ladder's window from hand-over to close; the app sets it from its options.
        self.ladder_window = DEFAULT_LADDER_WINDOW
        self.owner = owner  # gets the broker's notices, in its direct conversation `Duplex broker`
        self.owner_name = "the owner"  # how a refusal names the owner to a session; the app sets it
        self.connector_title = "ChatGPT"
        self._lock = threading.Lock()
        self._listeners: list[Listener] = []
        self._pending: list[Event] = []
        self._enqueueing = False  # set only while `_enqueue` writes a delivery into the queue
        self._db = sqlite3.connect(str(path), check_same_thread=False, isolation_level=None)
        self._db.row_factory = sqlite3.Row
        self._db.execute("PRAGMA foreign_keys = ON")
        if str(path) != ":memory:":
            self._db.execute("PRAGMA journal_mode = WAL")
        self._migrate()
        with self._read() as db:
            if db.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'meta'").fetchone():
                row = db.execute("SELECT value FROM meta WHERE key = 'owner_id'").fetchone()
                if row is not None:
                    self.owner = row["value"]

    def close(self) -> None:
        with self._lock:
            self._db.close()

    @property
    def schema(self) -> int:
        """The schema version the database is at, which is the running version once migrations finished."""
        with self._read() as db:
            return int(db.execute("SELECT version FROM schema_version").fetchone()[0])

    def backup(self, dest: Path | str) -> None:
        with self._lock:
            target = sqlite3.connect(str(dest))
            try:
                self._db.backup(target)
            finally:
                target.close()

    def subscribe(self, listener: Listener) -> Callable[[], None]:
        """Call `listener` with each committed transaction's events, outside the lock."""
        self._listeners.append(listener)
        return lambda: self._listeners.remove(listener)

    @contextmanager
    def _write(self) -> Iterator[sqlite3.Connection]:
        with self._lock:
            self._db.execute("BEGIN IMMEDIATE")
            try:
                yield self._db
            except BaseException:
                self._db.execute("ROLLBACK")
                self._pending.clear()
                raise
            self._db.execute("COMMIT")
            events, self._pending = self._pending, []
        if events:
            for listener in list(self._listeners):
                listener(events)

    @contextmanager
    def _read(self) -> Iterator[sqlite3.Connection]:
        with self._lock:
            yield self._db

    def _migrate(self) -> None:
        with self._write() as db:
            db.execute("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")
            row = db.execute("SELECT version FROM schema_version").fetchone()
            version = row["version"] if row else 0
            if version > SCHEMA_VERSION:
                raise BrokerError(f"database schema {version} is newer than this broker ({SCHEMA_VERSION})")
            for step in range(version + 1, SCHEMA_VERSION + 1):
                if step in WIDEN:
                    self._widen_providers(db, *WIDEN[step])
                for table, before, after in RECHECK.get(step, ()):
                    self._rewrite_table_sql(db, table, before, after)
                for statement in MIGRATIONS[step].split(";"):
                    if statement.strip():
                        db.execute(statement)
                if step in REWRITES:
                    getattr(self, REWRITES[step])(db)
            if version < SCHEMA_VERSION:
                db.execute("DELETE FROM schema_version")
                db.execute("INSERT INTO schema_version (version) VALUES (?)", (SCHEMA_VERSION,))

    def _notices_from_services(self, db: sqlite3.Connection) -> None:
        """Schema 16: a direct conversation a service owns held its status notices and woke the session for
        each. It becomes that service's notices conversation, read on demand; what it still had queued is
        cancelled, since a notice is never a wake-up, and what was in flight ends as it would have."""
        row = db.execute("SELECT value FROM meta WHERE key = 'owner_id'").fetchone()
        owner = cast(str, row["value"]) if row is not None else self.owner
        converted = [
            cast(str, r["id"])
            for r in db.execute(
                "SELECT id FROM conversations WHERE kind = 'direct' AND owner != ?", (owner,)
            ).fetchall()
        ]
        for conversation_id in converted:
            db.execute(
                "UPDATE conversations SET kind = 'notices', title = 'Notices from ' || owner,"
                " read_seq = COALESCE((SELECT MAX(seq) FROM events WHERE conversation_id = ?), 0)"
                " WHERE id = ?",
                (conversation_id, conversation_id),
            )
            queued = db.execute(
                "SELECT d.id, d.binding_id FROM deliveries d JOIN messages m ON m.id = d.message_id"
                " WHERE m.conversation_id = ? AND d.state = 'queued'",
                (conversation_id,),
            ).fetchall()
            for delivery in queued:
                self._set_state(
                    db,
                    delivery["id"],
                    "cancelled",
                    None,
                    Actor.binding(BROKER_BINDING_ID),
                    reason=NOTICE_NOT_DELIVERED,
                )

    def _services_as_actors(self, db: sqlite3.Connection) -> None:
        """Schema 17: before it, a service was stored as a user other than the owner. Each such member,
        message, event and envelope party becomes a `service`."""
        row = db.execute("SELECT value FROM meta WHERE key = 'owner_id'").fetchone()
        owner = cast(str, row["value"]) if row is not None else self.owner
        db.execute(
            "UPDATE conversation_members SET member_kind = 'service'"
            " WHERE member_kind = 'user' AND member_id != ?",
            (owner,),
        )
        db.execute(
            "UPDATE messages SET actor_kind = 'service' WHERE actor_kind = 'user' AND actor_id != ?", (owner,)
        )
        db.execute(
            "UPDATE events SET actor_kind = 'service' WHERE actor_kind = 'user' AND actor_id != ?", (owner,)
        )
        for event in db.execute(
            'SELECT conversation_id, seq, payload FROM events WHERE payload LIKE \'%"kind": "user"%\''
        ).fetchall():
            payload = json.loads(event["payload"])
            parties = [payload.get("from"), *(payload.get("to") or [])]
            changed = False
            for party in parties:
                if isinstance(party, dict) and party.get("kind") == "user" and party.get("id") != owner:
                    party["kind"] = "service"
                    changed = True
            if changed:
                db.execute(
                    "UPDATE events SET payload = ? WHERE conversation_id = ? AND seq = ?",
                    (json.dumps(payload), event["conversation_id"], event["seq"]),
                )

    def _end_delivered_notices(self, db: sqlite3.Connection) -> None:
        """Schema 19: a notices conversation's delivery is never a request. Each that ended as one (past its
        deadline, read and unanswered for the delivery window, or read when its session was retired) keeps its
        end state and its time and takes the notice reason; each still open ends as NOTICE_ENDS_AS says; and
        none keeps a deadline. Each change has its delivery.changed event; the service is told of none."""
        db.execute(
            "UPDATE deliveries SET answer_by = NULL"
            f" WHERE id IN (SELECT d.id FROM deliveries d WHERE {IN_NOTICES})"
        )
        broker = Actor.binding(BROKER_BINDING_ID)
        for row in db.execute(
            "SELECT d.id, d.message_id, d.binding_id, d.state, d.native_turn_id, m.conversation_id"
            " FROM deliveries d JOIN messages m ON m.id = d.message_id"
            f" WHERE {IN_NOTICES} AND {ENDED_AS_REQUEST} ORDER BY d.seq",
            (REQUEST_EXPIRED, READ_UNANSWERED, OWNER_RETIRED),
        ).fetchall():
            # Only the reason changes: the end stays when it happened.
            db.execute("UPDATE deliveries SET reason = ? WHERE id = ?", (NOTICE_DELIVERED_BEFORE, row["id"]))
            payload = {
                "delivery_id": row["id"],
                "binding_id": row["binding_id"],
                "state": row["state"],
                "native_turn_id": row["native_turn_id"],
                "reason": NOTICE_DELIVERED_BEFORE,
            }
            self._append(db, row["conversation_id"], "delivery.changed", broker, row["message_id"], payload)
        marks = ", ".join("?" * len(NOTICE_ENDS_AS))
        for row in db.execute(
            f"SELECT d.id, d.state FROM deliveries d WHERE {IN_NOTICES} AND d.state IN ({marks})"
            " ORDER BY d.seq",
            tuple(NOTICE_ENDS_AS),
        ).fetchall():
            self._end_notice_delivery(db, row["id"], row["state"])

    def _turns_of_requests(self, db: sqlite3.Connection) -> None:
        marks = ", ".join("?" * len(HOLDS_QUEUE))
        for row in db.execute(
            f"SELECT id, turn_state_at FROM session_bindings WHERE turn_state IN ({marks})", HOLDS_QUEUE
        ).fetchall():
            # The last request handed to the session, by its hand-over (the claim's `dispatching` event).
            handed = db.execute(
                "SELECT d.id, MAX(e.created_at) AS at FROM deliveries d"
                " JOIN messages m ON m.id = d.message_id"
                " JOIN events e ON e.message_id = d.message_id AND e.type = 'delivery.changed'"
                " AND json_extract(e.payload, '$.delivery_id') = d.id"
                " AND json_extract(e.payload, '$.state') = 'dispatching'"
                f" WHERE d.binding_id = ? AND {IS_REQUEST} GROUP BY d.id ORDER BY at DESC LIMIT 1",
                (row["id"],),
            ).fetchone()
            if (
                handed is not None
                and row["turn_state_at"] is not None
                and row["turn_state_at"] >= handed["at"]
            ):
                db.execute(
                    "UPDATE session_bindings SET turn_request = ? WHERE id = ?", (handed["id"], row["id"])
                )

    def _end_notice_delivery(self, db: sqlite3.Connection, delivery_id: str, state: DeliveryState) -> None:
        """End one open delivery of a notice (NOTICE_ENDS_AS); one already ended is left as it is."""
        if state in NOTICE_ENDS_AS:
            self._set_state(
                db,
                delivery_id,
                NOTICE_ENDS_AS[state],
                None,
                Actor.binding(BROKER_BINDING_ID),
                reason=NOTICE_DELIVERED_BEFORE,
            )

    def _adopt_owner_and_model(self, db: sqlite3.Connection) -> None:
        db.execute(
            "UPDATE session_bindings SET provider = 'model', native_id = 'model' WHERE provider = ?",
            (LEGACY_MODEL,),
        )
        db.execute(
            "UPDATE session_bindings SET native_id = 'chatgpt' WHERE provider = 'chatgpt' AND native_id = ?",
            (LEGACY_CONNECTOR_NATIVE,),
        )
        db.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('owner_id', ?)", (self._legacy_owner(db),)
        )

    def _legacy_owner(self, db: sqlite3.Connection) -> str:
        """The owner of a database from before schema 13, read from what it holds: the notices conversation
        if one was ever opened, else the first group (only the owner makes groups; a service owns direct
        conversations too), else whoever owns the most conversations, else the configured id."""
        for query, args in (
            (
                "SELECT owner FROM conversations WHERE kind = 'direct' AND dm_binding_id = ?"
                " ORDER BY created_at, id LIMIT 1",
                (BROKER_BINDING_ID,),
            ),
            ("SELECT owner FROM conversations WHERE kind = 'group' ORDER BY created_at, id LIMIT 1", ()),
            (
                "SELECT owner FROM conversations GROUP BY owner"
                " ORDER BY COUNT(*) DESC, MIN(created_at), owner LIMIT 1",
                (),
            ),
        ):
            row = db.execute(query, args).fetchone()
            if row is not None:
                return cast(str, row["owner"])
        return self.owner

    def record_refusal(self, source: str, what: str, reason: str, now: float | None = None) -> None:
        """Keep one refusal for a day; the reason is the broker's own text, never a request's content."""
        at = time.time() if now is None else now
        with self._write() as db:
            db.execute(
                "INSERT INTO refusals (at, source, what, reason) VALUES (?, ?, ?, ?)",
                (at, source[:40], what[:80], reason[:300]),
            )
            self._prune_refusals(db, at)

    def refusals(self, now: float | None = None) -> list[dict[str, Any]]:
        """The last day's refusals, newest first."""
        at = time.time() if now is None else now
        with self._write() as db:
            self._prune_refusals(db, at)
            rows = db.execute("SELECT at, source, what, reason FROM refusals ORDER BY id DESC").fetchall()
        return [dict(r) for r in rows]

    @staticmethod
    def _prune_refusals(db: sqlite3.Connection, now: float) -> None:
        db.execute("DELETE FROM refusals WHERE at < ?", (now - REFUSAL_TTL,))
        db.execute(
            "DELETE FROM refusals WHERE id NOT IN (SELECT id FROM refusals ORDER BY id DESC LIMIT ?)",
            (REFUSAL_CAP,),
        )

    @classmethod
    def _widen_providers(cls, db: sqlite3.Connection, before: str, after: str) -> None:
        cls._rewrite_table_sql(db, "session_bindings", before, after)

    @staticmethod
    def _rewrite_table_sql(db: sqlite3.Connection, table: str, before: str, after: str) -> None:
        """Replace one constraint's text in a table's stored definition, in place."""
        row = db.execute(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", (table,)
        ).fetchone()
        old = cast(str, row["sql"])
        if old.count(before) != 1:
            raise BrokerError(f"{table} has an unexpected constraint: {before} not found once")
        new = old.replace(before, after)
        schema_version = db.execute("PRAGMA schema_version").fetchone()[0]
        db.execute("PRAGMA writable_schema = ON")
        try:
            db.execute("UPDATE sqlite_master SET sql = ? WHERE type = 'table' AND name = ?", (new, table))
            # nosemgrep: formatted-sql-query -- an int; PRAGMA takes no bound parameters
            db.execute(f"PRAGMA schema_version = {int(schema_version) + 1}")
        finally:
            db.execute("PRAGMA writable_schema = OFF")

    # Bindings

    def register_binding(
        self,
        provider: Provider,
        native_id: str,
        title: str,
        workspace: str,
        endpoint_ref: str,
        capabilities: dict[str, Any],
        *,
        current_token: str | None = None,
        adapter: dict[str, Any] | None = None,
        identity: Declared | None = None,
        computer_id: str | None = None,
        then: Callable[[sqlite3.Connection, Binding | None, Binding], None] | None = None,
    ) -> tuple[Binding, str]:
        """Attach a native session and return its binding with a fresh adapter token.

        Re-registering the same session keeps its binding id and conversations, issues a new lease
        generation and a new token, and invalidates everything carrying the old ones. An adapter
        re-registers an active session only with that binding's current token, or after the owner
        released it; the API always passes `current_token`, and None is the broker's own member.
        `then(db, previous, binding)` runs inside the registration's transaction (the runtime contract's
        step): it commits with the registration, and a failure in it is logged and rolled back alone.
        """
        declared = capabilities.get("send_modes")
        if "send_modes" in capabilities and not (isinstance(declared, list) and "auto" in declared):
            # Admission treats auto as always takeable; this is what makes that true.
            raise Invalid("send_modes must be a list that includes auto")
        delivery = capabilities.get("delivery", "wake")
        if delivery not in ("wake", "on_demand") or (
            delivery == "on_demand" and provider not in PULL_PROVIDERS
        ):
            pull = ", ".join(sorted(PULL_PROVIDERS))
            raise Invalid(f"delivery must be wake, or on_demand for a pull runtime ({pull})")
        if delivery == "on_demand" and capabilities.get(REWAKE_CAPABILITY) == "verified":
            raise Invalid("an on_demand binding cannot declare a re-wake route")
        token = secrets.token_urlsafe(32)
        with self._write() as db:
            self._check_title(db, provider, title)
            row = db.execute(
                "SELECT * FROM session_bindings WHERE provider = ? AND native_id = ? AND active = 1",
                (provider, native_id),
            ).fetchone()
            caps = json.dumps(capabilities, sort_keys=True)
            # Replaced on every registration: a session restarted under an older adapter reads as that one.
            reported = None if adapter is None else json.dumps(adapter, sort_keys=True)
            if row and current_token is not None:
                held = cast(str, row["token_sha"])
                proven = bool(current_token) and hmac.compare_digest(_token_sha(current_token), held)
                if not (proven or held.startswith(RELEASED)):
                    raise Conflict(
                        "this session is already registered: present its current adapter token,"
                        " or the owner releases it first"
                    )
            previous = self._binding(db, row["id"]) if row else None
            if row:
                db.execute(
                    "UPDATE session_bindings SET title = ?, workspace = ?, endpoint_ref = ?,"
                    " capabilities = ?, lease_generation = lease_generation + 1, token_sha = ?,"
                    " heartbeat_at = ?, adapter = ?, turn_state = 'unknown', turn_waiting_for = NULL,"
                    " turn_state_at = NULL, turn_seq = 0, notice_at = NULL WHERE id = ?",
                    (
                        title,
                        workspace,
                        endpoint_ref,
                        caps,
                        _token_sha(token),
                        self._now(),
                        reported,
                        row["id"],
                    ),
                )
                binding_id = cast(str, row["id"])
                self._note_activity(db, binding_id)
                self._name_direct_conversations(db, binding_id, title)
                # What the old lease had in flight: to a session that declared a re-wake route it was handed
                # over as a fixed wake line and not read (a read is its own step), so it waits for the new
                # lease; anything else, and every request, may have run and is never resent silently.
                stale = db.execute(
                    INFLIGHT_BY_BINDING,
                    (binding_id, *INFLIGHT),
                ).fetchall()
                unread = previous is not None and previous.capabilities.get(REWAKE_CAPABILITY) == "verified"
                from . import handoffs

                for delivery in stale:
                    if handoffs.delivery_in_custody(db, delivery["id"]):
                        continue
                    handed = self._delivery(db, delivery["id"])
                    if unread and not is_request(db, handed.message_id):
                        self.requeue_unanswered(db, handed.id, REQUEUED_UNREAD)
                        continue
                    self._set_state(
                        db,
                        delivery["id"],
                        "uncertain",
                        None,
                        Actor.binding(binding_id),
                        reason=REREGISTERED,
                    )
                self._resume(db, binding_id, "the session registered again")
                self._readmit_queued(db, binding_id)
            else:
                binding_id = _new_id()
                db.execute(
                    "INSERT INTO session_bindings (id, provider, native_id, title, workspace, endpoint_ref,"
                    " capabilities, lease_generation, token_sha, active, heartbeat_at, created_at, adapter)"
                    " VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, 1, ?, ?, ?)",
                    (
                        binding_id,
                        provider,
                        native_id,
                        title,
                        workspace,
                        endpoint_ref,
                        caps,
                        _token_sha(token),
                        self._now(),
                        self._now(),
                        reported,
                    ),
                )
            # The registration's word replaces what was declared before, an adapter that declares nothing
            # included; written only on a change, so a store at an older schema registers as it did.
            if identity != (previous.declared if previous else None):
                db.execute(
                    "UPDATE session_bindings SET declared_client = ?, declared_orch = ? WHERE id = ?",
                    (*_declared_columns(identity), binding_id),
                )
            if (
                computer_id is not None
                and not db.execute("SELECT 1 FROM computers WHERE id = ?", (computer_id,)).fetchone()
            ):
                raise Forbidden("this computer's access has ended")  # while its session was registering
            enrolled = row["computer_id"] if row and "computer_id" in row.keys() else None  # noqa: SIM118
            if computer_id != enrolled:
                db.execute(
                    "UPDATE session_bindings SET computer_id = ? WHERE id = ?", (computer_id, binding_id)
                )
            if then is not None:
                binding = self._binding(db, binding_id)
                self._isolated(
                    db, lambda: then(db, previous, binding), "a registration's runtime-contract step"
                )
            return self._binding(db, binding_id), token

    def _check_title(self, db: sqlite3.Connection, provider: str, title: str) -> None:
        """The one rule a session title meets wherever it is set, registration and rename alike: its
        normal form (`ids.title_problem`), free of the ChatGPT connector's name unless the session is the
        connector, and not an active session's id in either form, which would make that session
        unreachable by id. A title is refused, never normalized."""
        problem = title_problem(title)
        if problem is not None:
            raise Invalid(problem)
        if provider != "chatgpt" and uses_name(title, self.connector_title):
            raise Invalid("only the configured ChatGPT connector title may use that name")
        if db.execute(
            "SELECT 1 FROM session_bindings WHERE active = 1 AND id = ?", (stored_id(title),)
        ).fetchone():
            raise Invalid("a session title cannot be an active session's id")

    @staticmethod
    def _name_direct_conversations(db: sqlite3.Connection, binding_id: str, title: str) -> None:
        """A direct conversation is called by its session's title, copied when it was opened."""
        db.execute(
            "UPDATE conversations SET title = ? WHERE kind = 'direct' AND dm_binding_id = ?",
            (title, binding_id),
        )

    def retitle_binding(self, binding: Binding, title: str) -> tuple[Binding, list[str]]:
        """Rename a session under its current lease and rename its direct conversations. Returns the
        binding and any other addressable sessions with the same title without case."""
        if binding.provider not in (*ADAPTER_PROVIDERS, "mock"):
            raise Invalid(f"the {binding.provider} member's title is set by the add-on's options")
        with self._write() as db:
            self._check_title(db, binding.provider, title)
            changed = db.execute(
                "SELECT 1 FROM session_bindings WHERE id = ? AND title IS NOT ?", (binding.id, title)
            ).fetchone()
            renamed = db.execute(
                "UPDATE session_bindings SET title = ?"
                " WHERE id = ? AND active = 1 AND lease_generation = ? AND token_sha NOT LIKE ?",
                (title, binding.id, binding.lease_generation, f"{RELEASED}%"),
            ).rowcount
            if not renamed:
                raise Forbidden("unknown or superseded adapter token")
            if changed is not None:
                self._note_activity(db, binding.id)
            self._name_direct_conversations(db, binding.id, title)
            # The title is no active session's id, so this is the same title without case.
            others = [b for b in self._active_bindings(db, state="available") if b.id != binding.id]
            shared = [b.id for b in match_sessions(others, title, fold=True)]
            return self._binding(db, binding.id), shared

    def _isolated(self, db: sqlite3.Connection, step: Callable[[], None], what: str) -> bool:
        """Run a step inside the current transaction behind a savepoint: it commits with the transaction, and
        if it fails only its own writes and events are undone, the failure is logged and the rest stands."""
        pending = len(self._pending)
        db.execute("SAVEPOINT isolated")
        try:
            step()
        except Exception:
            db.execute("ROLLBACK TO isolated")
            del self._pending[pending:]
            log.exception("%s failed; the rest of its transaction stands", what)
            db.execute("RELEASE isolated")
            return False
        db.execute("RELEASE isolated")
        return True

    def _enqueue(
        self,
        db: sqlite3.Connection,
        message_id: str,
        binding_id: str,
        *,
        delivery_id: str | None = None,
        queued_because: str = "",
        refused_because: str = "",
    ) -> bool:
        """The one way a delivery enters `queued`: made for a new message (no `delivery_id`), returned to the
        queue, or checked again where it already waits. Each is admitted against what the target declares
        now. A new delivery that fails raises; an existing one ends `failed` with the reason and whatever
        produced it (a task, a scheduled send) records that. Returns whether it is queued."""
        if delivery_id is not None:
            from . import handoffs

            if handoffs.delivery_in_custody(db, delivery_id):
                return False
        message = self._message(db, message_id)
        conversation = self._conversation(db, message.conversation_id)
        if conversation.kind == "notices":
            # A notices conversation is read on demand: nothing in it is delivered, so nothing in it is a
            # request. A delivery of one from before schema 16 that comes back here ends instead.
            if delivery_id is None:
                raise AssertionError("a notices conversation delivers nothing")
            self._end_notice_delivery(db, delivery_id, self._delivery(db, delivery_id).state)
            return False
        notice = self.notice_of(db, message_id)
        binding = self._binding(db, binding_id)
        direct_problem = (
            self._owner_direct_problem(conversation.owner, binding) if conversation.kind == "direct" else None
        )
        problem = self.admission_problem(binding, message.mode, notice.get("kind"))
        if direct_problem is not None:
            if delivery_id is None:
                raise Forbidden(direct_problem)
            problem = ("proxy", direct_problem)
        if problem is not None:
            if delivery_id is None:
                raise (TasksUnsupported if problem[0] == "tasks" else ModeUnsupported)(problem[1])
            reason = f"{refused_because}: {problem[1]}"
            self._set_state(db, delivery_id, "failed", None, Actor.binding(BROKER_BINDING_ID), reason=reason)
            self.record_notice_refusal(db, message_id, notice, binding, reason)
            return False
        if delivery_id is None:
            delivery_id = _new_id()
            seq = db.execute("SELECT COALESCE(MAX(seq), 0) + 1 FROM deliveries").fetchone()[0]
            db.execute(
                "INSERT INTO deliveries (id, message_id, binding_id, state, attempt, native_turn_id,"
                " lease_generation, seq, updated_at) VALUES (?, ?, ?, 'queued', 0, NULL, ?, ?, ?)",
                (delivery_id, message_id, binding_id, binding.lease_generation, seq, self._now()),
            )
            if is_request(db, message_id):
                # A request's deadline is set here, once: no later change of state moves it.
                db.execute(
                    "UPDATE deliveries SET answer_by = ? WHERE id = ?",
                    (self._now() + REQUEST_ANSWER_WINDOW, delivery_id),
                )
            self._append(
                db,
                message.conversation_id,
                "delivery.changed",
                message.actor,
                message_id,
                {"delivery_id": delivery_id, "binding_id": binding_id, "state": "queued"},
            )
        elif self._delivery(db, delivery_id).state != "queued":
            self._enqueueing = True
            try:
                self._set_state(
                    db, delivery_id, "queued", None, Actor.binding(BROKER_BINDING_ID), reason=queued_because
                )
            finally:
                self._enqueueing = False
        return True

    def requeue_unanswered(self, db: sqlite3.Connection, delivery_id: str, reason: str) -> bool:
        """Return a delivery to the queue when a run that held it ended without answering it: handed over,
        taken into a turn, read, or closed uncertain only because its session registered again. The next
        claim, under whatever lease the session holds then, gets it again (at least once), if the session
        still declares what the message needs. One already answered, cancelled, failed or queued is left as
        it is, and so is every ended request: its service reads each end as final (REQUEST_STATE) and may
        have sent it again under a new key."""
        delivery = self._delivery(db, delivery_id)
        reregistered = delivery.state == "uncertain" and delivery.reason == REREGISTERED
        provisional = reregistered and not is_request(db, delivery.message_id)
        if delivery.state not in ("dispatching", "accepted", "consumed") and not provisional:
            return False
        return self._enqueue(
            db,
            delivery.message_id,
            delivery.binding_id,
            delivery_id=delivery_id,
            queued_because=reason,
            refused_because="not admitted when returned to the queue",
        )

    def _readmit_queued(self, db: sqlite3.Connection, binding_id: str) -> None:
        """A session that registers again may declare less than before: every delivery still queued to it
        is admitted again against what it declares now."""
        for row in db.execute(
            "SELECT id, message_id FROM deliveries WHERE binding_id = ? AND state = 'queued' ORDER BY seq",
            (binding_id,),
        ).fetchall():
            self._enqueue(
                db,
                row["message_id"],
                binding_id,
                delivery_id=row["id"],
                refused_because="not admitted after the session registered again",
            )

    @staticmethod
    def notice_of(db: sqlite3.Connection, message_id: str) -> dict[str, Any]:
        """The notice a broker message carries in its message.accepted event; empty for any other message."""
        row = db.execute(
            "SELECT payload FROM events WHERE message_id = ? AND type = 'message.accepted'", (message_id,)
        ).fetchone()
        notice = json.loads(row["payload"]).get("notice") if row else None
        return notice if isinstance(notice, dict) else {}

    def record_notice_refusal(
        self,
        db: sqlite3.Connection,
        message_id: str | None,
        notice: dict[str, Any],
        binding: Binding,
        reason: str,
    ) -> None:
        """Say in the state machine that produced a broker message that its target refused it: a task gets
        a `notice_refused` event, a scheduled send ends `refused`."""
        from . import tasks

        if notice.get("kind") in TASK_NOTICE_KINDS and "task_id" in notice:
            tasks.record_refused(self, db, notice, binding.id, reason)
        if message_id is not None:
            db.execute(
                "UPDATE scheduled_sends SET state = 'refused', reason = ?, updated_at = ?"
                " WHERE message_id = ?",
                (reason, self._now(), message_id),
            )

    def authenticate(self, token: str) -> Binding:
        """The active binding a token was issued to, under its current lease."""
        with self._read() as db:
            row = db.execute(
                "SELECT id, active FROM session_bindings WHERE token_sha = ?", (_token_sha(token),)
            ).fetchone()
            if row is None:
                raise Forbidden("unknown or superseded adapter token")
            if not row["active"]:
                raise Gone("this session was retired by its owner")
            return self._binding(db, row["id"])

    def find_binding(self, provider: Provider, native_id: str) -> Binding | None:
        """The active binding of one native session, if any."""
        with self._read() as db:
            row = db.execute(
                "SELECT id FROM session_bindings WHERE provider = ? AND native_id = ? AND active = 1",
                (provider, native_id),
            ).fetchone()
            return self._binding(db, row["id"]) if row else None

    def open_deliveries(self, binding_id: str) -> tuple[list[tuple[Delivery, Message]], int]:
        """A session's deliveries handed over and not yet read, with their messages, and how many wait
        queued behind them."""
        with self._read() as db:
            rows = db.execute(
                "SELECT id FROM deliveries WHERE binding_id = ? AND state IN ('dispatching', 'accepted')"
                " ORDER BY seq",
                (binding_id,),
            ).fetchall()
            open_ = [(d := self._delivery(db, row["id"]), self._message(db, d.message_id)) for row in rows]
            queued = db.execute(
                "SELECT COUNT(*) FROM deliveries WHERE binding_id = ? AND state = 'queued'", (binding_id,)
            ).fetchone()[0]
            return open_, int(queued)

    @staticmethod
    def _live_connector_subscriptions(db: sqlite3.Connection, now: float) -> list[sqlite3.Row]:
        return db.execute(
            "SELECT id, url, secret FROM connector_subscriptions WHERE refresh_before > ?", (now,)
        ).fetchall()

    def binding_state(self, db: sqlite3.Connection, binding: Binding, now: float) -> BindingState:
        if not binding.active:
            return "retired"
        if self._expired(binding, now):
            return "expired"
        if now - binding.last_contact < self._binding_idle_seconds:
            return "live"
        # A subscription can receive messages between authenticated connector calls.
        if binding.provider == "chatgpt" and self._live_connector_subscriptions(db, now):
            return "live"
        return "idle"

    @staticmethod
    def _expired(binding: Binding, now: float) -> bool:
        # The model and connector are broker-wide endpoints with their own availability rules.
        return (
            binding.active
            and binding.provider in (*ADAPTER_PROVIDERS, "mock")
            and now - binding.last_activity_at > SESSION_EXPIRY_SECONDS
        )

    def binding_expired(self, binding: Binding) -> bool:
        return self._expired(binding, self._now())

    def list_bindings(
        self, *, state: DiscoveryState | None = None, older_than_days: int | None = None
    ) -> list[Binding]:
        """Registered bindings, with an optional discovery or cleanup view."""
        with self._read() as db:
            return self._active_bindings(db, state=state, older_than_days=older_than_days)

    def orchestrator_role(self) -> OrchestratorRole:
        with self._read() as db:
            return self._orchestrator_role(db, self._now())

    def _orchestrator_role(self, db: sqlite3.Connection, now: float) -> OrchestratorRole:
        holder = db.execute(
            "SELECT b.* FROM session_roles r JOIN session_bindings b ON b.id = r.binding_id WHERE r.role = ?",
            (ORCHESTRATOR_ROLE,),
        ).fetchone()
        if holder is None:
            return OrchestratorRole("unassigned")
        if not self._live_role_binding(db, holder, now):
            return OrchestratorRole("inactive")
        return OrchestratorRole("active", holder["id"])

    def _live_role_binding(self, db: sqlite3.Connection, row: sqlite3.Row, now: float) -> bool:
        return (
            not cast(str, row["token_sha"]).startswith(RELEASED)
            and self.binding_state(db, self._binding_row(row), now) == "live"
        )

    def assign_orchestrator_role(self, actor: Actor, binding_id: str | None) -> OrchestratorRole:
        if actor != Actor.user(self.owner):
            raise Forbidden("only the owner assigns or clears the orchestrator role")
        with self._write() as db:
            if binding_id is None:
                db.execute("DELETE FROM session_roles WHERE role = ?", (ORCHESTRATOR_ROLE,))
                return OrchestratorRole("unassigned")
            return self._assign_orchestrator_role(db, binding_id, self._now())

    def transfer_orchestrator_role(self, holder: Binding, binding_id: str) -> OrchestratorRole:
        with self._write() as db:
            now = self._now()
            self._require_lease(db, holder.id, holder.lease_generation)
            if self._orchestrator_role(db, now).binding_id != holder.id:
                raise Forbidden("only the live orchestrator role holder can transfer it")
            return self._assign_orchestrator_role(db, binding_id, now)

    def _assign_orchestrator_role(
        self, db: sqlite3.Connection, binding_id: str, now: float
    ) -> OrchestratorRole:
        row = db.execute("SELECT * FROM session_bindings WHERE id = ?", (binding_id,)).fetchone()
        if row is None:
            raise NotFound("no such session")
        if row["provider"] not in ORCHESTRATOR_PROVIDERS or not self._live_role_binding(db, row, now):
            raise Invalid("the orchestrator role requires a live Claude or Codex session")
        db.execute(
            "INSERT INTO session_roles (role, binding_id) VALUES (?, ?)"
            " ON CONFLICT (role) DO UPDATE SET binding_id = excluded.binding_id",
            (ORCHESTRATOR_ROLE, binding_id),
        )
        return OrchestratorRole("active", binding_id)

    def _active_bindings(
        self,
        db: sqlite3.Connection,
        *,
        state: DiscoveryState | Literal["available"] | None = None,
        older_than_days: int | None = None,
    ) -> list[Binding]:
        rows = db.execute("SELECT * FROM session_bindings WHERE active = 1 ORDER BY created_at, id")
        bindings = [self._binding_row(row) for row in rows]
        now = self._now()
        wanted = ("live", "idle") if state == "available" else (state,)
        return [
            binding
            for binding in bindings
            if (state is None or self.binding_state(db, binding, now) in wanted)
            and (
                older_than_days is None
                or now - (binding.last_activity_at if state == "expired" else binding.last_contact)
                > older_than_days * 86400
            )
        ]

    def highest_adapter_version(self) -> str:
        """The newest adapter version among live sessions."""
        with self._read() as db:
            return self._highest_adapter_version(db)

    def _highest_adapter_version(self, db: sqlite3.Connection) -> str:
        versions = [
            adapter_version(b)
            for b in self._active_bindings(db, state="live")
            if b.provider in ADAPTER_PROVIDERS
        ]
        return max(versions, key=version_key, default="0")

    def heartbeat(self, binding_id: str) -> None:
        with self._write() as db:
            db.execute("UPDATE session_bindings SET heartbeat_at = ? WHERE id = ?", (self._now(), binding_id))

    def _note_activity(self, db: sqlite3.Connection, binding_id: str, *, at: float | None = None) -> None:
        if SCHEMA_VERSION < 25:
            return
        now = self._now() if at is None else at
        stale = db.execute(
            "SELECT * FROM session_bindings WHERE id = ? AND active = 1"
            " AND COALESCE(last_activity_at, created_at) < ?",
            (binding_id, now - SESSION_EXPIRY_SECONDS),
        ).fetchone()
        if stale is not None:
            from . import handoffs

            handoffs.capture_expired(self, db, self._binding_row(stale), now)
        db.execute(
            "UPDATE session_bindings SET last_activity_at = MAX(COALESCE(last_activity_at, created_at), ?)"
            " WHERE id = ? AND active = 1",
            (now, binding_id),
        )

    def note_binding_activity(self, binding: Binding) -> None:
        with self._write() as db:
            self._require_lease(db, binding.id, binding.lease_generation)
            self._note_activity(db, binding.id)

    def note_declared(self, binding: Binding, declared: Declared | None) -> Binding:
        """Record what a call declares when it differs from what the binding holds. A call that declares
        nothing changes nothing: it is served as before, and the binding keeps its registration's word."""
        if declared is None or declared == binding.declared:
            return binding
        with self._write() as db:
            db.execute(
                "UPDATE session_bindings SET declared_client = ?, declared_orch = ?"
                " WHERE id = ? AND lease_generation = ?",
                (*_declared_columns(declared), binding.id, binding.lease_generation),
            )
        return replace(binding, declared=declared)

    def is_released(self, binding_id: str) -> bool:
        """Whether the session's token was ended, by its owner or with its computer."""
        with self._read() as db:
            row = db.execute("SELECT token_sha FROM session_bindings WHERE id = ?", (binding_id,)).fetchone()
        return row is not None and cast(str, row["token_sha"]).startswith(RELEASED)

    def note_binding_contact(self, binding: Binding) -> Binding:
        """Persist contact across restarts, with at most one write per interval."""
        now = self._now()
        due = now - HEARTBEAT_EVERY
        if binding.heartbeat_at is None or binding.heartbeat_at <= due:
            with self._write() as db:
                db.execute(
                    "UPDATE session_bindings SET heartbeat_at = ?"
                    " WHERE id = ? AND active = 1 AND lease_generation = ?"
                    " AND token_sha NOT LIKE ?"
                    " AND (heartbeat_at IS NULL OR heartbeat_at <= ?)",
                    (now, binding.id, binding.lease_generation, f"{RELEASED}%", due),
                )
                row = db.execute(
                    "SELECT heartbeat_at FROM session_bindings WHERE id = ?", (binding.id,)
                ).fetchone()
                return replace(binding, heartbeat_at=row["heartbeat_at"])
        return binding

    def release_binding(self, actor: Actor, binding_id: str) -> Binding:
        """The owner lets the next registration of this session take its binding. The adapter
        token stops working at once; conversations and deliveries stay with the binding."""
        if actor.kind != "user":
            raise Forbidden("only the owner releases a session")
        with self._write() as db:
            row = db.execute("SELECT active FROM session_bindings WHERE id = ?", (binding_id,)).fetchone()
            if row is None:
                raise NotFound(f"no session {binding_id}")
            if not row["active"]:
                raise Gone("this session was retired by its owner")
            db.execute(
                "UPDATE session_bindings SET token_sha = ? WHERE id = ?",
                (RELEASED + secrets.token_hex(16), binding_id),
            )
            return self._binding(db, binding_id)

    def request_recovery(
        self, provider: Provider, native_id: str, live: Callable[[str], bool]
    ) -> dict[str, Any]:
        """An adapter that lost its session's token (its registration answered 409) asks for the binding back.
        Nothing about the binding changes here: no token, lease, membership or delivery moves, so no caller
        can take a binding by asking. The owner is told once per lease generation in the `Duplex broker`
        conversation, with whether a holder of the current token is still live; the owner's release is what
        lets the session's next registration take the binding. `live(binding_id)` is the API's view of an
        adapter in contact under the current token."""
        with self._write() as db:
            row = db.execute(
                "SELECT id, token_sha, lease_generation FROM session_bindings"
                " WHERE provider = ? AND native_id = ? AND active = 1",
                (provider, native_id),
            ).fetchone()
            if row is None:
                raise NotFound("this session has no active binding: register")
            binding = self._binding(db, row["id"])
            shown = reply_id(binding.id)
            if cast(str, row["token_sha"]).startswith(RELEASED):
                return {"binding_id": binding.id, "state": "released", "notified": False}
            held = live(binding.id)
            text = (
                f"{binding.title} ({shown}) lost its adapter token and cannot register again. Its adapter is"
                f" waiting: release the session (Release on the panel's Sessions view, or"
                f" `duplex owner release {shown}`) and it registers by itself, keeping its conversations and"
                f" queued messages. The next registration of this session takes the binding, so release it"
                f" only if you expect this session to come back."
            )
            if held:
                text += (
                    " An adapter holding its current token is still in contact: another copy may serve it."
                )
            notices = self._conversation(db, self._open_notices(db, self.owner))
            posted = self._post_broker(
                db,
                notices,
                f"recover:{binding.id}:{row['lease_generation']}",
                text,
                (),
                {"kind": "recovery", "binding_id": binding.id},
            )
            return {
                "binding_id": binding.id,
                "state": "requested",
                "notified": posted.created,
                "holder_live": held,
            }

    def retire_binding(self, actor: Actor, binding_id: str) -> Binding:
        """The owner removes a session from the chat. Its queued messages are cancelled, anything in
        flight becomes uncertain, and its adapter's token answers Gone from now on."""
        if actor.kind != "user":
            raise Forbidden("only the owner retires a session")
        with self._write() as db:
            self._binding(db, binding_id)
            self._retire_binding(db, actor, binding_id)
            return self._binding(db, binding_id)

    def retire_idle_bindings(self, actor: Actor, binding_ids: Sequence[str], days: int) -> list[str]:
        if actor != Actor.user(self.owner):
            raise Forbidden("only the owner retires idle sessions")
        with self._write() as db:
            selected = set(binding_ids)
            retired = []
            for binding in self._active_bindings(db, state="idle", older_than_days=days):
                if binding.id in selected:
                    self._retire_binding(db, actor, binding.id)
                    retired.append(binding.id)
            return retired

    def expire_requests(self) -> int:
        """End every service request past its answer deadline (`answer_by`), whatever its state and whether
        or not its session is live, with a reason that names where it was stuck, then tell each session whose
        request's turn has outlived that request's deadline that its queue moves (`_release_turns`). Returns
        how many requests it ended."""
        now = self._now()
        with self._read() as db:
            due = db.execute(f"SELECT 1 {_DUE_REQUESTS} LIMIT 1", (*REQUEST_STUCK, now)).fetchone()
            if due is None and not self._held_turns(db):
                return 0
        with self._write() as db:
            now = self._now()
            ended = self._expire_requests(db, now)
            self._release_turns(db, now)
            return ended

    def _expire_requests(self, db: sqlite3.Connection, now: float, binding_id: str | None = None) -> int:
        """The deadline guard: every request past `answer_by` and not yet ended, for one session or all."""
        query = f"SELECT d.id, d.state, d.answer_by {_DUE_REQUESTS}"
        args: tuple[Any, ...] = (*REQUEST_STUCK, now)
        if binding_id is not None:
            query += " AND d.binding_id = ?"
            args += (binding_id,)
        rows = db.execute(query + " ORDER BY d.seq", args).fetchall()
        broker = Actor.binding(BROKER_BINDING_ID)
        for row in rows:
            state = row["state"]
            reason = f"{REQUEST_EXPIRED} ({utc_iso(row['answer_by'])}): it was {REQUEST_STUCK[state]}"
            self._set_state(db, row["id"], REQUEST_EXPIRES_AS[state], None, broker, reason=reason)
        return len(rows)

    @staticmethod
    def _held_turns(db: sqlite3.Connection) -> list[sqlite3.Row]:
        """The active sessions in a request's turn: busy or waiting with `turn_request` set."""
        marks = ", ".join("?" * len(HOLDS_QUEUE))
        return cast(
            list[sqlite3.Row],
            db.execute(
                "SELECT * FROM session_bindings"
                f" WHERE active = 1 AND turn_request IS NOT NULL AND turn_state IN ({marks})",
                HOLDS_QUEUE,
            ).fetchall(),
        )

    def _release_turns(self, db: sqlite3.Connection, now: float) -> None:
        """Every request's turn past that request's deadline holds its queue no longer: its session's adapter
        is told once per turn (`delivery.released` naming the request), when a head is waiting for it."""
        for row in self._held_turns(db):
            binding = self._binding_row(row)
            request = cast(str, row["turn_request"])
            head = self._next_queued(db, binding.id)
            if head is None or not self._turn_released(db, binding, now):
                continue
            told = db.execute(
                "SELECT 1 FROM events WHERE message_id = ? AND type = 'delivery.released'"
                " AND json_extract(payload, '$.turn_request') = ?",
                (head["message_id"], request),
            ).fetchone()
            if told is None:
                self._announce_release(
                    db,
                    binding.id,
                    {"turn_request": request, "reason": "the deadline of the request in its turn"},
                )

    def extend_request(self, delivery_id: str, binding_id: str, lease_generation: int) -> float:
        """A session's turn that is still working on a request it was handed moves that one request's
        deadline to REQUEST_ANSWER_WINDOW from now, never past REQUEST_MAX_OPEN from its admission; no other
        request's changes, and no state change does this. A request queued, ended, already past its deadline
        or at its last one is refused, and so is one the wake ladder still closes first, since its session
        has not read it. Returns the deadline that holds now (`_request_deadline`)."""
        with self._write() as db:
            binding = self._require_lease(db, binding_id, lease_generation)
            delivery = self._delivery(db, delivery_id)
            if delivery.binding_id != binding_id:
                raise Forbidden("delivery belongs to another session")
            self._require_delivery_access(db, binding, delivery.id)
            if not is_request(db, delivery.message_id):
                raise Invalid("only a service's request has an answer deadline")
            answer_by = cast(
                float,
                db.execute("SELECT answer_by FROM deliveries WHERE id = ?", (delivery_id,)).fetchone()[0],
            )
            now = self._now()
            shown = request_state(delivery.state, delivery.reason, answer_by, now)
            request = reply_id(delivery.message_id)
            if delivery.state not in ANSWERABLE or shown == "expired":
                raise Conflict(f"request {request} is {shown}, so its deadline stays")
            ladder = self._request_deadline(db, delivery_id)
            if ladder.clock == "ladder":
                raise Conflict(
                    f"request {request} is not read yet: the wake ladder closes it at {utc_iso(ladder.at)}"
                    " unless its session reads it, so its deadline stays"
                )
            message = self._message(db, delivery.message_id)
            last = message.created_at + REQUEST_MAX_OPEN
            if answer_by >= last:
                raise Conflict(
                    f"request {request} is at its last deadline ({utc_iso(last)}): a request stays open"
                    f" at the longest {REQUEST_MAX_OPEN_HOURS} hours from when it was sent"
                )
            db.execute(
                "UPDATE deliveries SET answer_by = ? WHERE id = ?",
                (min(max(answer_by, now + REQUEST_ANSWER_WINDOW), last), delivery_id),
            )
            extended = self._request_deadline(db, delivery_id).at
            self._append(
                db,
                message.conversation_id,
                "delivery.extended",
                Actor.binding(binding_id),
                message.id,
                {"delivery_id": delivery_id, "binding_id": binding_id, "answer_by": utc_iso(extended)},
            )
            return extended

    def _request_deadline(self, db: sqlite3.Connection, delivery_id: str) -> RequestDeadline:
        """A request's deadline from every clock that runs on it (`request_deadline`): its answer deadline,
        and while it is in flight to a session that declares `rewake`, the ladder's close, as the ladder
        fixed it or, before its first pass, as it will (hand-over plus `ladder_window`); once the ladder has
        closed it, the time it did. What extend answers
        and a request's record shows; the deadline sweep and the ladder end it by the same clocks."""
        row = db.execute(
            "SELECT d.state, d.answer_by, d.updated_at, d.close_at, b.active, b.capabilities, b.notice_at"
            " FROM deliveries d JOIN session_bindings b ON b.id = d.binding_id WHERE d.id = ?",
            (delivery_id,),
        ).fetchone()
        ladder = None
        laddered = json.loads(row["capabilities"]).get(REWAKE_CAPABILITY) == "verified"
        if row["state"] in INFLIGHT and row["active"] and laddered:
            close = row["close_at"] if row["close_at"] is not None else row["updated_at"] + self.ladder_window
            ladder = ladder_closes_at(close, row["notice_at"])
        elif row["state"] not in INFLIGHT and row["close_at"] is not None:
            ladder = row["close_at"]  # the ladder closed it then (ladder._expire keeps the time)
        return request_deadline(row["answer_by"], ladder)

    def close_gone_deliveries(self) -> int:
        """Close stale deliveries to endpoints outside the session expiry policy.

        Both the last contact and the last delivery change must be past the window.
        Queued deliveries fail and in-flight ones become uncertain. The sender receives
        the reason. A service request already read keeps its own deadline.
        """
        window = self._delivery_gone_seconds
        marks = ", ".join("?" * (1 + len(INFLIGHT)))
        joined = "FROM deliveries d JOIN session_bindings b ON b.id = d.binding_id"
        past = f"WHERE d.state IN ({marks}) AND d.updated_at <= ? AND {untransferred_delivery()}"
        # A short disconnect must not settle an assignment before the session can
        # return or its work can be transferred. Service and wake deadlines still apply.
        if SCHEMA_VERSION >= 25:
            native = ", ".join(f"'{p}'" for p in (*ADAPTER_PROVIDERS, "mock"))
            past += f" AND NOT (b.active = 1 AND b.provider IN ({native}))"
        with self._read() as db:
            cutoff = self._now() - window
            if (
                db.execute(f"SELECT 1 {joined} {past} LIMIT 1", ("queued", *INFLIGHT, cutoff)).fetchone()
                is None
            ):
                return 0
        closed = 0
        hours = round(window / 3600)
        broker = Actor.binding(BROKER_BINDING_ID)
        with self._write() as db:
            now = self._now()
            rows = db.execute(
                "SELECT d.id AS gone_delivery, d.state AS gone_state, d.message_id AS gone_message,"
                f" b.* {joined} {past} ORDER BY d.seq",
                ("queued", *INFLIGHT, now - window),
            ).fetchall()
            for row in rows:
                binding = self._binding_row(row)
                if now - binding.last_contact < window:
                    continue
                if binding.active and self.binding_state(db, binding, now) == "live":
                    continue
                seen = utc_iso(binding.last_contact)
                reason = f"the session has not been seen for {hours} hours (last seen {seen})"
                to_state: DeliveryState = "failed" if row["gone_state"] == "queued" else "uncertain"
                self._set_state(db, row["gone_delivery"], to_state, None, broker, reason=reason)
                if to_state == "failed":
                    message_id = row["gone_message"]
                    notice = self.notice_of(db, message_id)
                    self.record_notice_refusal(db, message_id, notice, binding, reason)
                closed += 1
        return closed

    def _retire_binding(
        self, db: sqlite3.Connection, actor: Actor, binding_id: str, reason: str = OWNER_RETIRED
    ) -> None:
        """Every open delivery to a retired session ends: queued is cancelled, in flight uncertain, and a
        request it read and never answered failed, since no answer can come now. `reason` says why each
        ended; a spawned worker that stopped gives its own."""
        rows = db.execute(
            "SELECT d.id, d.state FROM deliveries d JOIN messages m ON m.id = d.message_id"
            " WHERE d.binding_id = ?"
            f" AND (d.state IN ('queued', 'dispatching', 'accepted') OR {UNANSWERED_READ})"
            f" AND {untransferred_delivery()}",
            (binding_id,),
        ).fetchall()
        ends: dict[str, DeliveryState] = {"queued": "cancelled", "consumed": "failed"}
        for row in rows:
            to_state = ends.get(row["state"], "uncertain")
            self._set_state(db, row["id"], to_state, None, actor, reason=reason)
        db.execute("UPDATE session_bindings SET active = 0 WHERE id = ?", (binding_id,))

    def get_binding(self, binding_id: str) -> Binding:
        with self._read() as db:
            return self._binding(db, binding_id)

    def _binding(self, db: sqlite3.Connection, binding_id: str) -> Binding:
        row = db.execute("SELECT * FROM session_bindings WHERE id = ?", (binding_id,)).fetchone()
        if row is None:
            raise NotFound(f"binding {binding_id}")
        return self._binding_row(row)

    @staticmethod
    def _binding_row(row: sqlite3.Row) -> Binding:
        # Earlier migrations read bindings before the activity column exists.
        activity = row["last_activity_at"] if "last_activity_at" in row.keys() else None  # noqa: SIM118
        return Binding(
            id=row["id"],
            provider=row["provider"],
            native_id=row["native_id"],
            title=row["title"],
            workspace=row["workspace"],
            endpoint_ref=row["endpoint_ref"],
            capabilities=json.loads(row["capabilities"]),
            lease_generation=row["lease_generation"],
            active=bool(row["active"]),
            heartbeat_at=row["heartbeat_at"],
            created_at=row["created_at"],
            last_activity_at=row["created_at"] if activity is None else activity,
            expiries=row["expiries"],
            held_at=row["held_at"],
            adapter=json.loads(row["adapter"]) if row["adapter"] else None,
            turn_state=row["turn_state"],
            turn_waiting_for=row["turn_waiting_for"],
            turn_state_at=row["turn_state_at"],
            turn_seq=row["turn_seq"],
            declared=_declared_of(row),
        )

    def set_notice(self, binding_id: str, lease_generation: int, pending: bool) -> None:
        """What an adapter says of its one wake line: unread and queued in its session (`pending`), or not.
        The time kept is when the broker first heard of it; a repeat changes nothing."""
        with self._write() as db:
            self._require_lease(db, binding_id, lease_generation)
            db.execute(
                "UPDATE session_bindings SET notice_at = CASE WHEN ? THEN COALESCE(notice_at, ?) END"
                " WHERE id = ?",
                (pending, self._now(), binding_id),
            )

    def set_turn_state(self, binding_id: str, state: str, waiting_for: str | None) -> Binding:
        """The broker's own write of a turn state, with no reading order to keep."""
        with self._write() as db:
            return self._write_turn_state(db, binding_id, state, waiting_for)[0]

    @staticmethod
    def check_turn(state: str, waiting_for: str | None) -> None:
        """A reading is valid or it is refused, whatever the broker holds."""
        if state not in TURN_STATES:
            raise Invalid(f"state must be one of {', '.join(TURN_STATES)}")
        if waiting_for is not None and not WAITING_FOR.match(waiting_for):
            raise Invalid("waiting_for is a lowercase kind of wait such as approval, never text")

    def _write_turn_state(
        self,
        db: sqlite3.Connection,
        binding_id: str,
        state: str,
        waiting_for: str | None,
        *,
        lease: int | None = None,
        seq: int | None = None,
    ) -> tuple[Binding, bool]:
        """The one place a turn state is written; returns the binding and whether the reading applied.

        A reading with `seq` applies only under the lease it was sent from and only when newer than the one
        applied before, so a late reading cannot replace a newer one or outlive a registration. `waiting_for`
        is a kind of wait, kept only for `waiting`; a reading that changes nothing writes nothing. A busy or
        waiting reading marks a request's turn (`turn_request`) as seen running, and an idle reading ends one
        seen running; an idle before then (the session not yet woken), `unknown` and a registration keep it. A
        binding leaving busy or waiting wakes its adapter's claim when the head of its queue is a queue-mode
        message held for that turn."""
        self.check_turn(state, waiting_for)
        before = self._binding(db, binding_id)
        if seq is not None:
            if lease != before.lease_generation or seq <= before.turn_seq:
                return before, False
            db.execute("UPDATE session_bindings SET turn_seq = ? WHERE id = ?", (seq, binding_id))
        kept = waiting_for if state == "waiting" else None
        holding, held = state in HOLDS_QUEUE, before.turn_state in HOLDS_QUEUE
        if (state, kept) != (before.turn_state, before.turn_waiting_for):
            at = self._now()
            db.execute(
                "UPDATE session_bindings SET turn_state = ?, turn_waiting_for = ?, turn_state_at = ?"
                " WHERE id = ?",
                (state, kept, at, binding_id),
            )
            if seq is not None and (holding or (held and state == "idle")):
                self._note_activity(db, binding_id, at=at)
        if holding:
            db.execute(
                "UPDATE session_bindings SET turn_request_began_at = COALESCE(turn_request_began_at, ?)"
                " WHERE id = ? AND turn_request IS NOT NULL",
                (self._now(), binding_id),
            )
        elif state == "idle":
            db.execute(
                "UPDATE session_bindings SET turn_request = NULL, turn_request_began_at = NULL"
                " WHERE id = ? AND turn_request_began_at IS NOT NULL",
                (binding_id,),
            )
        if held and not holding:
            self._announce_release(db, binding_id, {"turn_state": state})
        return self._binding(db, binding_id), True

    def _turn_released(self, db: sqlite3.Connection, binding: Binding, now: float) -> bool:
        """Whether the session's busy or waiting turn no longer holds its queue: it is a request's turn
        (`turn_request`) and that request's deadline has passed, the one its record shows
        (`_request_deadline`). The deadline allows one longest turn for the request, so a turn still running
        then has outlived anything it could answer; however the request ended, its turn holds the queue no
        later than that. An answer does not release it sooner, so the next request never goes into the turn
        still finishing it."""
        if binding.turn_state not in HOLDS_QUEUE:
            return False
        row = db.execute("SELECT turn_request FROM session_bindings WHERE id = ?", (binding.id,)).fetchone()
        if row is None or row["turn_request"] is None:
            return False
        return now >= self._request_deadline(db, row["turn_request"]).at

    def _announce_release(self, db: sqlite3.Connection, binding_id: str, why: dict[str, str]) -> None:
        """The session's turn no longer holds its queue: wake its adapter's claim when the head of the queue
        is a queue-mode message, or a request, held for that turn."""
        head = self._next_queued(db, binding_id)
        if head is not None and (head["mode"] == "queue" or head["request"]):
            self._append(
                db,
                head["conversation_id"],
                "delivery.released",
                Actor.binding(BROKER_BINDING_ID),
                head["message_id"],
                {"delivery_id": head["id"], "binding_id": binding_id, **why},
            )

    def _resume(self, db: sqlite3.Connection, binding_id: str, why: str) -> None:
        """The session showed it reads: its expiry count restarts and the ladder's hold ends. It is announced
        as resumed only when no runtime hold remains either."""
        row = db.execute(
            "SELECT expiries, held_at FROM session_bindings WHERE id = ?", (binding_id,)
        ).fetchone()
        if row is None or (row["expiries"] == 0 and row["held_at"] is None):
            return
        db.execute("UPDATE session_bindings SET expiries = 0, held_at = NULL WHERE id = ?", (binding_id,))
        notices = self._notices_conversation(db)
        free = runtime_hold(db, self._binding(db, binding_id)) is None
        if row["held_at"] is not None and free and notices is not None:
            self._append(
                db,
                notices,
                "session.resumed",
                Actor.binding(BROKER_BINDING_ID),
                None,
                {"binding_id": binding_id, "reason": why},
            )

    @staticmethod
    def _notices_conversation(db: sqlite3.Connection) -> str | None:
        row = db.execute(
            "SELECT id FROM conversations WHERE kind = 'direct' AND dm_binding_id = ?", (BROKER_BINDING_ID,)
        ).fetchone()
        return cast(str, row["id"]) if row else None

    def _broker_member(self, db: sqlite3.Connection) -> Actor:
        """The broker's notices member, written on first use: inactive, so it is never a recipient."""
        db.execute(
            "INSERT OR IGNORE INTO session_bindings (id, provider, native_id, title, workspace, endpoint_ref,"
            " capabilities, lease_generation, token_sha, active, heartbeat_at, created_at)"
            " VALUES (?, 'broker', 'broker', ?, 'built-in', 'broker', ?, 1, ?, 0, NULL, ?)",
            (
                BROKER_BINDING_ID,
                BROKER_TITLE,
                json.dumps({"builtin": True, "notices": True}),
                _token_sha(secrets.token_urlsafe(32)),
                self._now(),
            ),
        )
        return Actor.binding(BROKER_BINDING_ID)

    def _open_notices(self, db: sqlite3.Connection, owner: str) -> str:
        """The owner's direct conversation with the broker, created with its member on first use."""
        existing = self._notices_conversation(db)
        if existing is not None:
            return existing
        self._broker_member(db)
        now = self._now()
        conversation_id = _new_id()
        db.execute(
            "INSERT INTO conversations (id, kind, title, owner, mode, dm_binding_id, created_at)"
            " VALUES (?, 'direct', ?, ?, 'user_directed', ?, ?)",
            (conversation_id, BROKER_TITLE, owner, BROKER_BINDING_ID, now),
        )
        db.executemany(
            "INSERT INTO conversation_members VALUES (?, ?, ?, ?)",
            [
                (conversation_id, "user", owner, "owner"),
                (conversation_id, "binding", BROKER_BINDING_ID, "session"),
            ],
        )
        return conversation_id

    # Devices

    def enroll_device(self, label: str) -> tuple[Device, str]:
        token = DEVICE_TOKEN_PREFIX + secrets.token_urlsafe(32)
        device_id = _new_id()
        with self._write() as db:
            db.execute(
                "INSERT INTO devices (id, label, token_sha, created_at) VALUES (?, ?, ?, ?)",
                (device_id, (label.strip() or "phone")[:64], _token_sha(token), self._now()),
            )
            return self._device(db, device_id), token

    def authenticate_device(self, token: str) -> Device:
        """The current token, or the previous one inside its grace window."""
        sha = _token_sha(token)
        with self._write() as db:
            row = db.execute(
                "SELECT id FROM devices WHERE disabled = 0"
                " AND (token_sha = ? OR (prev_token_sha = ? AND prev_expires_at > ?))",
                (sha, sha, self._now()),
            ).fetchone()
            if row is None:
                raise Forbidden("unknown, rotated or disabled device token")
            db.execute("UPDATE devices SET last_seen_at = ? WHERE id = ?", (self._now(), row["id"]))
            return self._device(db, row["id"])

    def rotate_device_token(self, device_id: str, grace_seconds: float) -> str:
        token = DEVICE_TOKEN_PREFIX + secrets.token_urlsafe(32)
        with self._write() as db:
            current = db.execute("SELECT token_sha FROM devices WHERE id = ?", (device_id,)).fetchone()
            if current is None:
                raise NotFound(f"device {device_id}")
            db.execute(
                "UPDATE devices SET token_sha = ?, prev_token_sha = ?, prev_expires_at = ? WHERE id = ?",
                (_token_sha(token), current["token_sha"], self._now() + grace_seconds, device_id),
            )
        return token

    def set_device_disabled(self, device_id: str, disabled: bool) -> Device:
        with self._write() as db:
            self._device(db, device_id)
            db.execute("UPDATE devices SET disabled = ? WHERE id = ?", (int(disabled), device_id))
            return self._device(db, device_id)

    def list_devices(self) -> list[Device]:
        with self._read() as db:
            rows = db.execute("SELECT id FROM devices ORDER BY created_at, id").fetchall()
            return [self._device(db, row["id"]) for row in rows]

    # Connected computers

    def add_computer(self, asked: str) -> tuple[str, str]:
        """(the name it is listed under, its token). Only the token's hash is kept."""
        base = re.sub(r"[^A-Za-z0-9._-]+", "-", asked.split(".")[0]).strip("-.")[:60] or "computer"
        token = COMPUTER_TOKEN_PREFIX + secrets.token_urlsafe(32)
        with self._write() as db:
            taken = {r["name"] for r in db.execute("SELECT name FROM computers")}
            name, n = base, 1
            while name in taken:
                n += 1
                name = f"{base}-{n}"
            db.execute(
                "INSERT INTO computers (id, name, token_sha, created_at, last_seen_at)"
                " VALUES (?, ?, ?, ?, ?)",
                (_new_id(), name, _token_sha(token), self._now(), self._now()),
            )
        return name, token

    def computer_of(self, token: str) -> str | None:
        """The id of the computer a token belongs to; its use is noted."""
        if not token.startswith(COMPUTER_TOKEN_PREFIX):
            return None
        with self._write() as db:
            row = db.execute("SELECT id FROM computers WHERE token_sha = ?", (_token_sha(token),)).fetchone()
            if row is None:
                return None
            db.execute("UPDATE computers SET last_seen_at = ? WHERE id = ?", (self._now(), row["id"]))
            return cast(str, row["id"])

    def computer_name(self, computer_id: str) -> str:
        with self._read() as db:
            row = db.execute("SELECT name FROM computers WHERE id = ?", (computer_id,)).fetchone()
        if row is None:
            raise NotFound(f"no computer {computer_id}")
        return cast(str, row["name"])

    def list_computers(self, polled_at: Callable[[str], float | None]) -> list[dict[str, Any]]:
        """Each connected computer, its live sessions, and when it or one of its sessions was last heard
        from; `polled_at` is the API's exact time of a session's last call."""
        with self._read() as db:
            rows = db.execute(
                "SELECT id, name, created_at, last_seen_at FROM computers ORDER BY name"
            ).fetchall()
            sessions = db.execute(
                "SELECT id, computer_id, heartbeat_at FROM session_bindings"
                " WHERE active = 1 AND computer_id IS NOT NULL"
            ).fetchall()
        listed = []
        for row in rows:
            own = [s for s in sessions if s["computer_id"] == row["id"]]
            times = [
                row["last_seen_at"],
                *(s["heartbeat_at"] for s in own),
                *(polled_at(s["id"]) for s in own),
            ]
            listed.append(
                {
                    "id": row["id"],
                    "name": row["name"],
                    "connected_at": row["created_at"],
                    "last_seen_at": max(t for t in times if t is not None),
                    "sessions": len(own),
                }
            )
        return listed

    def remove_computer(self, computer_id: str) -> tuple[str, list[str]]:
        """Ends a computer's access: its token, and the adapter tokens of the sessions it enrolled, which
        keep their conversations and wait to be registered again. Answers its name and those sessions."""
        with self._write() as db:
            row = db.execute("SELECT name FROM computers WHERE id = ?", (computer_id,)).fetchone()
            if row is None:
                raise NotFound(f"no computer {computer_id}")
            sessions = db.execute(
                "SELECT id FROM session_bindings WHERE computer_id = ?", (computer_id,)
            ).fetchall()
            for binding in sessions:
                db.execute(
                    "UPDATE session_bindings SET token_sha = ?, computer_id = NULL WHERE id = ?",
                    (RELEASED + secrets.token_hex(16), binding["id"]),
                )
            db.execute("DELETE FROM computers WHERE id = ?", (computer_id,))
        return cast(str, row["name"]), [cast(str, s["id"]) for s in sessions]

    def status(self, since: float) -> dict[str, Any]:
        """Counts and timings for the owner's status page, with no message text: every binding ever
        registered, every conversation, and the messages and deliveries posted since `since`."""
        from . import handoffs

        open_states = ("queued", *INFLIGHT)
        marks = ", ".join("?" * len(open_states))
        with self._read() as db:
            providers = {
                row["id"]: row["provider"] for row in db.execute("SELECT id, provider FROM session_bindings")
            }
            sent = {
                row["actor_id"]: (row["n"], row["last"])
                for row in db.execute(
                    "SELECT actor_id, COUNT(*) AS n, MAX(created_at) AS last FROM messages"
                    " WHERE actor_kind = 'binding' GROUP BY actor_id"
                )
            }
            by_state: dict[str, dict[str, int]] = {}
            for row in db.execute(
                "SELECT binding_id, state, COUNT(*) AS n FROM deliveries GROUP BY binding_id, state"
            ):
                by_state.setdefault(row["binding_id"], {})[row["state"]] = row["n"]
            now = self._now()
            session_handoffs = handoffs.counts(db)
            sessions = []
            for row in db.execute(
                "SELECT *, CASE WHEN provider = 'claude' THEN json_extract(adapter, '$.claude_frontend') "
                "END AS claude_frontend FROM session_bindings ORDER BY created_at, id"
            ):
                binding = self._binding_row(row)
                state = self.binding_state(db, binding, now)
                sessions.append(
                    {
                        "id": row["id"],
                        "provider": row["provider"],
                        "claude_frontend": (
                            row["claude_frontend"] if row["claude_frontend"] in ("desktop", "cli") else None
                        ),
                        "title": row["title"],
                        "workspace": row["workspace"],
                        "active": bool(row["active"]),
                        "idle": state == "idle",
                        "expired": state == "expired",
                        "last_activity_at": binding.last_activity_at,
                        "heartbeat_at": row["heartbeat_at"],
                        "created_at": row["created_at"],
                        "expiries": row["expiries"],
                        "held_at": row["held_at"],
                        "messages": sent.get(row["id"], (0, None))[0],
                        "last_message_at": sent.get(row["id"], (0, None))[1],
                        "deliveries": by_state.get(row["id"], {}),
                    }
                )
            members: dict[str, list[str]] = {}
            for row in db.execute("SELECT conversation_id, member_kind, member_id FROM conversation_members"):
                kind = (
                    row["member_kind"]
                    if row["member_kind"] != "binding"
                    else providers.get(row["member_id"], "unknown")
                )
                members.setdefault(row["conversation_id"], []).append(kind)
            conversations = [
                {
                    "id": row["id"],
                    "kind": row["kind"],
                    "title": row["title"],
                    "dm_binding_id": row["dm_binding_id"],
                    "mode": row["mode"],
                    "paused": bool(row["paused"]),
                    "archived": bool(row["archived"]),
                    "created_at": row["created_at"],
                    "members": members.get(row["id"], []),
                    "messages": row["messages"],
                    "last_message_at": row["last_message_at"],
                    "open": row["open"],
                }
                for row in db.execute(
                    "SELECT c.*,"
                    " (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id) AS messages,"
                    " (SELECT MAX(created_at) FROM messages m WHERE m.conversation_id = c.id)"
                    "  AS last_message_at,"
                    " (SELECT COUNT(*) FROM deliveries d JOIN messages m ON m.id = d.message_id"
                    f"  WHERE m.conversation_id = c.id AND d.state IN ({marks})"
                    f" AND {untransferred_delivery()}) AS open"
                    " FROM conversations c ORDER BY c.created_at, c.id",
                    open_states,
                )
            ]
            messages = [
                {
                    "at": row["created_at"],
                    "conversation_id": row["conversation_id"],
                    "sender": row["actor_kind"]
                    if row["actor_kind"] != "binding"
                    else providers.get(row["actor_id"], "unknown"),
                    "depth": row["depth"],
                }
                for row in db.execute(
                    "SELECT created_at, conversation_id, actor_kind, actor_id, depth FROM messages"
                    " WHERE created_at >= ? ORDER BY created_at",
                    (since,),
                )
            ]
            # The first time each delivery reached the session: consumed, or responded without it.
            read_at: dict[str, float] = {}
            for row in db.execute(
                "SELECT payload, created_at FROM events WHERE type = 'delivery.changed' AND created_at >= ?"
                " ORDER BY conversation_id, seq",
                (since,),
            ):
                payload = json.loads(row["payload"])
                if payload.get("state") in ("consumed", "responded"):
                    read_at.setdefault(payload["delivery_id"], row["created_at"])
            deliveries = [
                {
                    "at": row["created_at"],
                    "state": row["state"],
                    "binding_id": row["binding_id"],
                    "provider": providers.get(row["binding_id"], "unknown"),
                    "read_after": read_at[row["id"]] - row["created_at"] if row["id"] in read_at else None,
                }
                for row in db.execute(
                    "SELECT d.id, d.state, d.binding_id, m.created_at FROM deliveries d"
                    " JOIN messages m ON m.id = d.message_id WHERE m.created_at >= ? ORDER BY m.created_at",
                    (since,),
                )
            ]
            open_now = [
                {
                    "delivery_id": row["id"],
                    "state": row["state"],
                    "since": row["updated_at"],
                    "posted_at": row["posted_at"],
                    "binding_id": row["binding_id"],
                    "conversation_id": row["conversation_id"],
                    "rewakes": row["rewakes"],
                    "wakes_sent": row["wakes_sent"],
                    "wake_due_at": row["wake_due_at"],
                }
                for row in db.execute(
                    "SELECT d.id, d.state, d.updated_at, d.binding_id, d.rewakes, d.wakes_sent,"
                    " d.wake_due_at, m.created_at AS posted_at,"
                    " m.conversation_id FROM deliveries d JOIN messages m ON m.id = d.message_id"
                    f" WHERE d.state IN ({marks}) AND {untransferred_delivery()} ORDER BY d.updated_at",
                    open_states,
                )
            ]
            devices = [
                {
                    "label": row["label"],
                    "disabled": bool(row["disabled"]),
                    "last_seen_at": row["last_seen_at"],
                }
                for row in db.execute(
                    "SELECT label, disabled, last_seen_at FROM devices ORDER BY created_at, id"
                )
            ]
        return {
            "sessions": sessions,
            "session_handoffs": session_handoffs,
            "conversations": conversations,
            "messages": messages,
            "deliveries": deliveries,
            "open": open_now,
            "devices": devices,
        }

    def _device(self, db: sqlite3.Connection, device_id: str) -> Device:
        row = db.execute("SELECT * FROM devices WHERE id = ?", (device_id,)).fetchone()
        if row is None:
            raise NotFound(f"device {device_id}")
        return Device(
            id=row["id"],
            label=row["label"],
            disabled=bool(row["disabled"]),
            created_at=row["created_at"],
            last_seen_at=row["last_seen_at"],
        )

    # Conversations

    def create_group(self, owner: str, title: str, mode: Mode = "user_directed") -> Conversation:
        with self._write() as db:
            return self._conversation(db, self._insert_group(db, owner, title, mode))

    def _insert_group(self, db: sqlite3.Connection, owner: str, title: str, mode: Mode) -> str:
        conversation_id = _new_id()
        db.execute(
            "INSERT INTO conversations (id, kind, title, owner, mode, dm_binding_id, created_at)"
            " VALUES (?, 'group', ?, ?, ?, NULL, ?)",
            (conversation_id, title, owner, mode, self._now()),
        )
        db.execute(
            "INSERT INTO conversation_members VALUES (?, 'user', ?, 'owner')", (conversation_id, owner)
        )
        return conversation_id

    def open_direct(self, owner: str, binding_id: str) -> Conversation:
        """Return the owner's direct conversation with one session, creating it once."""
        with self._write() as db:
            return self._open_direct(db, owner, binding_id)

    def _owner_direct_problem(self, owner: str, binding: Binding) -> str | None:
        if owner == self.owner and binding.proxy_only:
            return f"{binding.title!r} is a proxy endpoint. Send it a group post or a service request."
        return None

    def _open_direct(self, db: sqlite3.Connection, owner: str, binding_id: str) -> Conversation:
        binding = self._binding(db, binding_id)
        if problem := self._owner_direct_problem(owner, binding):
            raise Forbidden(problem)
        if not binding.active:
            raise Invalid(f"binding {binding_id} is not active")
        row = db.execute(
            "SELECT id FROM conversations WHERE kind = 'direct' AND owner = ? AND dm_binding_id = ?",
            (owner, binding_id),
        ).fetchone()
        if row:
            return self._conversation(db, row["id"])
        conversation_id = _new_id()
        db.execute(
            "INSERT INTO conversations (id, kind, title, owner, mode, dm_binding_id, created_at)"
            " VALUES (?, 'direct', ?, ?, 'user_directed', ?, ?)",
            (conversation_id, binding.title, owner, binding_id, self._now()),
        )
        db.executemany(
            "INSERT INTO conversation_members VALUES (?, ?, ?, ?)",
            [
                (conversation_id, self._owner_actor(owner).kind, owner, "owner"),
                (conversation_id, "binding", binding_id, "session"),
            ],
        )
        return self._conversation(db, conversation_id)

    # Service requests

    def owner_of(self, conversation: Conversation) -> Actor:
        """The actor that owns a conversation: the broker's owner, or the service whose conversation it is."""
        return self._owner_actor(conversation.owner)

    def _owner_actor(self, owner: str) -> Actor:
        return Actor.user(owner) if owner == self.owner else Actor.service(owner)

    def service_owned(self, conversation: Conversation) -> bool:
        """A service's direct conversation with one session: its owner is a service, not the broker's owner.
        It holds the service's requests and the session's answers."""
        return conversation.kind == "direct" and conversation.owner != self.owner

    def post_request(
        self, sender: str, to: str, client_message_id: str, text: str, *, exact_binding: bool = False
    ) -> tuple[dict[str, Any], bool]:
        """Post one request and wake one session. A replay with the same service, key and text returns
        the original before resolving availability. An exact binding replay must also match the original ID.
        Returns (the request's record, created)."""
        with self._write() as db:
            existing = db.execute(
                "SELECT * FROM messages"
                " WHERE actor_kind = 'service' AND actor_id = ? AND client_message_id = ?",
                (sender, client_message_id),
            ).fetchone()
            if existing is not None:
                conversation = self._conversation(db, existing["conversation_id"])
                if not self.service_owned(conversation):
                    raise Conflict(f"client_message_id {client_message_id} was used for a notice")
                if existing["text"] != text:
                    raise Conflict(f"client_message_id {client_message_id} was used for different content")
                if exact_binding and conversation.dm_binding_id != stored_id(to):
                    raise Conflict(f"client_message_id {client_message_id} was used for a different binding")
                return self._request_record(db, self._message_row(existing)), False
            binding = self._addressed(db, sender, to, exact_binding=exact_binding)
            conversation = self._open_direct(db, sender, binding.id)
            if conversation.paused:
                raise Stopped(
                    f"{self.owner_name} stopped {sender}'s requests to {binding.title!r}; none is taken until"
                    f" {self.owner_name} resumes them"
                )
            self._check_request_rate(db, sender, conversation, binding)
            # A turn of its own (may_claim): stored in queue mode, so an adapter that reads the mode never
            # steers it into a running turn either. Every adapter that takes requests declares queue.
            result = self._post(
                db,
                Actor.service(sender),
                conversation.id,
                client_message_id,
                text,
                None,
                None,
                mode="queue" if "queue" in binding.send_modes else "auto",
            )
            return self._request_record(db, result.message), True

    def request(self, sender: str, client_message_id: str) -> dict[str, Any]:
        """A service's request by its key: its state, where it went and the session's answer."""
        with self._read() as db:
            row = db.execute(
                "SELECT m.* FROM messages m JOIN conversations c ON c.id = m.conversation_id"
                f" WHERE {IS_REQUEST} AND m.actor_id = ? AND m.client_message_id = ?"
                " AND c.kind = 'direct'",
                (sender, client_message_id),
            ).fetchone()
            if row is None:
                raise NotFound(f"{sender} has no request {client_message_id}")
            return self._request_record(db, self._message_row(row))

    def _request_record(self, db: sqlite3.Connection, message: Message) -> dict[str, Any]:
        [delivery] = self._deliveries_for(db, message.id)
        answer = db.execute(
            "SELECT id, text, created_at FROM messages WHERE parent_id = ? AND actor_kind = 'binding'",
            (message.id,),
        ).fetchone()
        answer_by = db.execute("SELECT answer_by FROM deliveries WHERE id = ?", (delivery.id,)).fetchone()[
            "answer_by"
        ]
        # The deadline that holds, which the ladder can bring forward; `expired` is the answer deadline's.
        shown_by = None if answer_by is None else self._request_deadline(db, delivery.id).at
        return {
            "client_message_id": message.client_message_id,
            "conversation_id": message.conversation_id,
            "message_id": message.id,
            "kind": "direct",
            "binding_id": delivery.binding_id,
            "state": request_state(delivery.state, delivery.reason, answer_by, self._now()),
            "answer_by": utc_iso(shown_by) if shown_by is not None else None,
            "delivery": {"id": delivery.id, "state": delivery.state, "reason": delivery.reason},
            "answer": None
            if answer is None
            else {
                "message_id": answer["id"],
                "text": answer["text"],
                "sent_at": utc_iso(answer["created_at"]),
            },
        }

    def _addressed(self, db: sqlite3.Connection, sender: str, to: str, *, exact_binding: bool) -> Binding:
        """Resolve within the request transaction, using only the ID for an exact address."""
        if not SERVICE_NAME.fullmatch(sender):
            raise NoRecipient("invalid service name")
        listed = f"GET /api/service/{sender}/sessions lists the sessions"
        if exact_binding:
            row = db.execute(
                "SELECT * FROM session_bindings WHERE id = ? AND active = 1", (stored_id(to),)
            ).fetchone()
            if row is not None:
                binding = self._binding_row(row)
                if binding.provider in ADAPTER_PROVIDERS and not self.binding_expired(binding):
                    return binding
            raise NoRecipient(f"no active adapter session has binding_id {to!r}; {listed}")

        sessions = [
            b for b in self._active_bindings(db, state="available") if b.provider in ADAPTER_PROVIDERS
        ]
        found = match_sessions(sessions, to)
        if not found:
            raise NoRecipient(
                f"no active session is named {to!r}, so this request would reach nobody; {listed}"
            )
        if len(found) > 1:
            raise NoRecipient(f"{to!r} names {len(found)} active sessions; address one by its id ({listed})")
        return found[0]

    def _check_request_rate(
        self, db: sqlite3.Connection, sender: str, conversation: Conversation, binding: Binding
    ) -> None:
        """A request is one wake (the ladder asks no re-wake for it), so a service may wake one session at
        most REQUEST_WAKES times in any REQUEST_WINDOW seconds, counted from the requests stored, whatever
        became of them."""
        since = self._now() - REQUEST_WINDOW
        count, oldest = db.execute(
            "SELECT COUNT(*), MIN(m.created_at) FROM messages m"
            f" WHERE m.conversation_id = ? AND {IS_REQUEST} AND m.actor_id = ? AND m.created_at > ?",
            (conversation.id, sender, since),
        ).fetchone()
        if count >= REQUEST_WAKES:
            retry_after = max(1, math.ceil(oldest - since))
            raise TooManyRequests(
                f"{sender} has sent {count} requests to {binding.title!r} in the last"
                f" {REQUEST_WINDOW // 60} minutes; the limit is {REQUEST_WAKES}",
                retry_after,
            )

    def _open_requests(self, db: sqlite3.Connection, conversation_id: str, binding_id: str) -> list[str]:
        """The requests in a service's conversation that were handed to this session and not answered,
        cancelled, failed or past their deadline: the ones it can answer now. Oldest first."""
        marks = ", ".join("?" * len(ANSWERABLE))
        return [
            str(row["id"])
            for row in db.execute(
                "SELECT m.id FROM messages m JOIN deliveries d ON d.message_id = m.id"
                f" WHERE m.conversation_id = ? AND {IS_REQUEST} AND d.binding_id = ?"
                f" AND d.state IN ({marks}) AND (d.answer_by IS NULL OR d.answer_by > ?)"
                f" AND {untransferred_delivery()} ORDER BY d.seq",
                (conversation_id, binding_id, *ANSWERABLE, self._now()),
            ).fetchall()
        ]

    def _take_answer(
        self, db: sqlite3.Connection, conversation: Conversation, actor: Actor, parent_id: str | None
    ) -> str:
        """The request a session's post in a service's conversation answers: the one its reply_to names, which
        must be handed to it and still open, or without reply_to the only open one. Two open is refused with
        their ids, none with the reason. Returns the request's id."""
        if conversation.paused:
            raise Stopped(
                f"{self.owner_name} stopped {conversation.owner}'s requests here; nothing is answered"
            )
        if self.binding_expired(self._binding(db, actor.id)):
            raise Conflict("the session's open requests are being handed off")
        open_ids = self._open_requests(db, conversation.id, actor.id)
        if parent_id is not None:
            if parent_id in open_ids:
                return parent_id
            row = db.execute(
                "SELECT d.state, d.reason, d.answer_by FROM messages m"
                " JOIN deliveries d ON d.message_id = m.id"
                f" WHERE m.id = ? AND m.conversation_id = ? AND {IS_REQUEST} AND d.binding_id = ?",
                (parent_id, conversation.id, actor.id),
            ).fetchone()
            if row is None:
                raise Invalid(
                    f"{reply_id(parent_id)} is not a request from {conversation.owner} to this session"
                )
            raise Invalid(self._no_answer(parent_id, row))
        if len(open_ids) == 1:
            return open_ids[0]
        if open_ids:
            raise Invalid(
                f"{len(open_ids)} requests from {conversation.owner} are open here: answer each with reply_to"
                f" its id ({', '.join(reply_id(i) for i in open_ids)})"
            )
        marks = ", ".join("?" * len(ANSWERABLE))
        overdue = db.execute(
            "SELECT m.id, d.state, d.reason, d.answer_by FROM messages m JOIN deliveries d"
            f" ON d.message_id = m.id WHERE m.conversation_id = ? AND {IS_REQUEST} AND d.binding_id = ?"
            f" AND d.state IN ({marks}) ORDER BY d.seq LIMIT 1",
            (conversation.id, actor.id, *ANSWERABLE),
        ).fetchone()
        if overdue is not None:
            # Handed to it and not open: past its deadline, though no sweep has ended it yet.
            raise Invalid(self._no_answer(overdue["id"], overdue))
        raise NoRecipient(
            f"{conversation.owner} has no open request handed to this session here, so this message would"
            " reach nobody: a post in this conversation answers one of its requests."
            f" {self._where_owner(db, actor)}"
        )

    def _no_answer(self, request_id: str, row: sqlite3.Row) -> str:
        """Why a request takes no answer, by the state its record reads."""
        shown = request_state(row["state"], row["reason"], row["answer_by"], self._now())
        why = f"request {reply_id(request_id)} is {shown}, so it takes no answer"
        if shown == "expired":
            return f"{why} (its deadline was {utc_iso(row['answer_by'])})"
        return why + (" (the first answer stands)" if row["state"] == "responded" else "")

    @staticmethod
    def _take_proxy_group_answer(
        db: sqlite3.Connection, conversation: Conversation, actor: Actor, parent_id: str
    ) -> str:
        row = db.execute(
            "SELECT d.state FROM messages m JOIN deliveries d ON d.message_id = m.id"
            " WHERE m.id = ? AND m.conversation_id = ? AND d.binding_id = ?",
            (parent_id, conversation.id, actor.id),
        ).fetchone()
        if row is None or row["state"] != "accepted":
            raise Invalid("the parent has no open delivery accepted by this proxy endpoint")
        return parent_id

    def _answered(self, db: sqlite3.Connection, request_id: str, binding_id: str) -> None:
        """Store the delivery outcome in the same transaction as its answer."""
        row = db.execute(
            "SELECT id, state FROM deliveries WHERE message_id = ? AND binding_id = ?",
            (request_id, binding_id),
        ).fetchone()
        assert row is not None and row["state"] in ANSWERABLE, "an answer is taken only for an open request"
        self._set_state(db, row["id"], "responded", None, Actor.binding(binding_id))
        if row["state"] not in READ_STATES:
            self._resume(db, binding_id, "the session read a message")

    def stop_requests(self, actor: Actor, conversation_id: str, stopped: bool) -> Conversation:
        """The owner stops a service's requests to a session, or resumes them. While stopped, a new request
        is refused and nothing is answered; stopping ends what is queued (cancelled) and in flight (failed),
        with the reason."""
        if actor != Actor.user(self.owner):
            raise Forbidden("only the owner stops a service's requests")
        with self._write() as db:
            conversation = self._conversation(db, conversation_id)
            if not self.service_owned(conversation):
                raise Invalid("only a service's conversation is stopped this way")
            db.execute("UPDATE conversations SET paused = ? WHERE id = ?", (int(stopped), conversation_id))
            self._append(
                db,
                conversation_id,
                "requests.stopped" if stopped else "requests.resumed",
                actor,
                None,
                {},
            )
            if stopped:
                reason = f"{self.owner_name} stopped {conversation.owner}'s requests"
                for row in db.execute(
                    "SELECT d.id, d.state FROM deliveries d JOIN messages m ON m.id = d.message_id"
                    " WHERE m.conversation_id = ?"
                    " AND d.state IN ('queued', 'dispatching', 'accepted', 'consumed')"
                    " ORDER BY d.seq",
                    (conversation_id,),
                ).fetchall():
                    end: DeliveryState = "cancelled" if row["state"] == "queued" else "failed"
                    self._set_state(db, row["id"], end, None, actor, reason=reason)
            return self._conversation(db, conversation_id)

    # Notices

    def post_notice(
        self, sender: str, binding_id: str, client_message_id: str, text: str
    ) -> tuple[Conversation, PostResult]:
        """One status notice from a named sender into its notices conversation with a session, created once.
        It makes no delivery: the session is never woken by it, and reads it with `read_notices`."""
        with self._write() as db:
            conversation = self._notices_with(db, sender, binding_id)
            result = self._post(
                db, Actor.service(sender), conversation.id, client_message_id, text, None, None
            )
            return conversation, result

    def _notices_with(self, db: sqlite3.Connection, sender: str, binding_id: str) -> Conversation:
        binding = self._binding(db, binding_id)
        if not binding.active:
            raise Invalid(f"binding {binding_id} is not active")
        row = db.execute(
            "SELECT id FROM conversations WHERE kind = 'notices' AND owner = ? AND dm_binding_id = ?",
            (sender, binding_id),
        ).fetchone()
        if row:
            return self._conversation(db, row["id"])
        conversation_id = _new_id()
        db.execute(
            "INSERT INTO conversations (id, kind, title, owner, mode, dm_binding_id, created_at)"
            " VALUES (?, 'notices', ?, ?, 'user_directed', ?, ?)",
            (conversation_id, f"Notices from {sender}", sender, binding_id, self._now()),
        )
        db.executemany(
            "INSERT INTO conversation_members VALUES (?, ?, ?, ?)",
            [
                (conversation_id, "service", sender, "owner"),
                (conversation_id, "binding", binding_id, "session"),
            ],
        )
        return self._conversation(db, conversation_id)

    # One notices conversation's accepted messages from its sender; parameters (conversation, sender, ...).
    _NOTICE_STATS = (
        "SELECT COUNT(*), MAX(e.created_at)"
        " FROM events e JOIN messages m ON m.id = e.message_id"
        " WHERE e.conversation_id = ? AND e.type = 'message.accepted'"
        " AND m.actor_kind = 'service' AND m.actor_id = ?"
    )
    _NOTICE_UNREAD = (
        "SELECT COUNT(*)"
        " FROM events e JOIN messages m ON m.id = e.message_id"
        " WHERE e.conversation_id = ? AND e.type = 'message.accepted'"
        " AND m.actor_kind = 'service' AND m.actor_id = ? AND e.seq > ?"
    )
    _NOTICE_PAGE = (
        "SELECT e.seq, e.message_id, e.created_at, m.text"
        " FROM events e JOIN messages m ON m.id = e.message_id"
        " WHERE e.conversation_id = ? AND e.type = 'message.accepted'"
        " AND m.actor_kind = 'service' AND m.actor_id = ? AND e.seq > ?"
        " ORDER BY e.seq LIMIT ?"
    )

    def notice_senders(self, binding_id: str) -> list[dict[str, Any]]:
        """Each sender with a notices conversation for this session: how many notices it holds, how many
        are unread, and when the newest came. Newest first."""
        with self._read() as db:
            rows = db.execute(
                "SELECT id, owner, read_seq FROM conversations WHERE kind = 'notices' AND dm_binding_id = ?",
                (binding_id,),
            ).fetchall()
            out = []
            for row in rows:
                total, latest = db.execute(self._NOTICE_STATS, (row["id"], row["owner"])).fetchone()
                unread = db.execute(
                    self._NOTICE_UNREAD,
                    (row["id"], row["owner"], row["read_seq"]),
                ).fetchone()[0]
                out.append(
                    {
                        "sender": row["owner"],
                        "conversation_id": row["id"],
                        "notices": int(total),
                        "unread": int(unread),
                        "latest_at": None if latest is None else utc_iso(latest),
                        "_latest": latest or 0.0,
                    }
                )
        out.sort(key=lambda s: (-float(s.pop("_latest")), s["sender"]))
        return out

    def read_notices(
        self, binding_id: str, sender: str, after: int | None = None, limit: int = 50
    ) -> dict[str, Any]:
        """A sender's notices to this session after `after` (by default after what it has read), oldest
        first, at most `limit`. What is returned counts as read: the read mark only moves forward."""
        if not 1 <= limit <= NOTICES_LIMIT:
            raise Invalid(f"limit is 1 to {NOTICES_LIMIT}")
        with self._write() as db:
            row = db.execute(
                "SELECT id, read_seq FROM conversations"
                " WHERE kind = 'notices' AND owner = ? AND dm_binding_id = ?",
                (sender, binding_id),
            ).fetchone()
            if row is None:
                raise NotFound(f"no notices from {sender} for this session")
            start = int(row["read_seq"]) if after is None else max(after, 0)
            found = db.execute(
                self._NOTICE_PAGE,
                (row["id"], sender, start, limit + 1),
            ).fetchall()
            page, more = found[:limit], len(found) > limit
            if page and page[-1]["seq"] > row["read_seq"]:
                db.execute(
                    "UPDATE conversations SET read_seq = MAX(read_seq, ?) WHERE id = ?",
                    (page[-1]["seq"], row["id"]),
                )
                self._note_activity(db, binding_id)
            read_to = db.execute("SELECT read_seq FROM conversations WHERE id = ?", (row["id"],)).fetchone()[
                0
            ]
            unread = db.execute(self._NOTICE_UNREAD, (row["id"], sender, read_to)).fetchone()[0]
            return {
                "sender": sender,
                "conversation_id": row["id"],
                "notices": [
                    {
                        "id": n["message_id"],
                        "seq": n["seq"],
                        "text": n["text"],
                        "sent_at": utc_iso(n["created_at"]),
                    }
                    for n in page
                ],
                "next_after": page[-1]["seq"] if more else None,
                "unread": int(unread),
            }

    def add_member(self, actor: Actor, conversation_id: str, binding_id: str) -> None:
        with self._write() as db:
            conversation = self._conversation(db, conversation_id)
            if conversation.kind != "group":
                raise Forbidden(f"{conversation.kind} conversation membership is fixed")
            if actor != self.owner_of(conversation):
                raise Forbidden("only the owner adds members")
            if conversation.archived:
                raise Forbidden(REMOVED)
            binding = self._binding(db, binding_id)
            if not binding.active:
                raise Invalid(f"binding {binding_id} is not active")
            self._require_available_recipient(binding, self._now())
            db.execute(
                "INSERT OR IGNORE INTO conversation_members VALUES (?, 'binding', ?, 'session')",
                (conversation_id, binding_id),
            )

    def set_paused(self, actor: Actor, conversation_id: str, paused: bool) -> Conversation:
        with self._write() as db:
            conversation = self._conversation(db, conversation_id)
            if actor != self.owner_of(conversation):
                raise Forbidden("only the owner pauses a conversation")
            db.execute("UPDATE conversations SET paused = ? WHERE id = ?", (int(paused), conversation_id))
            self._append(
                db,
                conversation_id,
                "collaboration.paused" if paused else "collaboration.resumed",
                actor,
                None,
                {},
            )
            return self._conversation(db, conversation_id)

    def set_archived(self, actor: Actor, conversation_id: str, archived: bool) -> Conversation:
        """The owner removes a group from every list, or restores it. History is kept. Removing
        stops any collaboration, cancels queued deliveries and tells each member session; a removed
        group takes no post from the owner, and a member session's post reopens it."""
        with self._write() as db:
            conversation = self._conversation(db, conversation_id)
            if actor != self.owner_of(conversation):
                raise Forbidden("only the owner removes a group")
            if conversation.kind != "group":
                raise Invalid("only a group can be removed")
            if conversation.archived == archived:
                return conversation
            before = self._collaboration(db, conversation_id)
            if archived:
                self._stop_collaboration(db, conversation_id, GROUP_REMOVED, actor)
                queued = db.execute(
                    "SELECT d.id FROM deliveries d JOIN messages m ON m.id = d.message_id"
                    " WHERE m.conversation_id = ? AND d.state = 'queued' ORDER BY d.seq",
                    (conversation_id,),
                ).fetchall()
                for row in queued:
                    self._set_state(
                        db, row["id"], "cancelled", None, actor, reason="the owner removed the group"
                    )
            db.execute("UPDATE conversations SET archived = ? WHERE id = ?", (int(archived), conversation_id))
            event = "conversation.archived" if archived else "conversation.restored"
            self._append(db, conversation_id, event, actor, None, {})
            if archived:
                self._notify_archived(db, self._conversation(db, conversation_id), before)
            else:
                self._resume_after_reopen(db, conversation_id, actor)
            return self._conversation(db, conversation_id)

    def _reopen(self, db: sqlite3.Connection, conversation: Conversation, actor: Actor) -> Conversation:
        """A member session posted into a removed group: the group comes back for everyone, and a
        collaboration the removal stopped resumes while it has time and turns left."""
        db.execute("UPDATE conversations SET archived = 0 WHERE id = ?", (conversation.id,))
        self._append(
            db, conversation.id, "conversation.restored", actor, None, {"reason": "a member session posted"}
        )
        self._resume_after_reopen(db, conversation.id, actor)
        return self._conversation(db, conversation.id)

    def _resume_after_reopen(self, db: sqlite3.Connection, conversation_id: str, actor: Actor) -> None:
        collaboration = self._collaboration(db, conversation_id)
        if (
            collaboration is None
            or collaboration.active
            or collaboration.stopped_reason != GROUP_REMOVED
            or self._now() >= collaboration.expires_at
            or collaboration.turns_used >= collaboration.max_turns
        ):
            return
        db.execute(
            "UPDATE collaborations SET active = 1, stopped_reason = NULL WHERE conversation_id = ?",
            (conversation_id,),
        )
        db.execute("UPDATE conversations SET mode = 'collaborate' WHERE id = ?", (conversation_id,))
        self._append(
            db,
            conversation_id,
            "collaboration.reopened",
            actor,
            None,
            {
                "turns_left": collaboration.max_turns - collaboration.turns_used,
                "expires_at": collaboration.expires_at,
            },
        )

    def _notify_archived(
        self, db: sqlite3.Connection, conversation: Conversation, before: Collaboration | None
    ) -> None:
        """Tell each active member session the owner removed the group, so none of them is left
        waiting on a reply that cannot come. The notice is delivered and wakes like any message."""
        at = self._now()
        bindings = (
            self._binding_row(row)
            for row in db.execute(
                "SELECT b.* FROM conversation_members m JOIN session_bindings b ON b.id = m.member_id"
                " WHERE m.conversation_id = ? AND m.member_kind = 'binding' AND b.active = 1"
                " AND b.id != ? ORDER BY m.member_id",
                (conversation.id, BROKER_BINDING_ID),
            )
        )
        targets = tuple(binding.id for binding in bindings if not self._expired(binding, at))
        if not targets:
            return
        running = before is not None and before.active and at < before.expires_at
        text = f"{conversation.owner} archived {conversation.title} at {utc_iso(at)}."
        if running and before is not None:
            minutes_left = max(1, int((before.expires_at - at) // 60))
            turns_left = before.max_turns - before.turns_used
            text += (
                f" Its collaboration stopped with {turns_left} turns and about {minutes_left} minutes left."
                " A message you send here reopens the group and resumes the collaboration"
                " while its time lasts."
            )
        else:
            text += " A message you send here reopens it."
        notice = {
            "kind": "conversation_archived",
            "conversation_id": conversation.id,
            "collaboration_stopped": running,
            "at": utc_iso(at),
        }
        self._insert_message(
            db,
            self._broker_member(db),
            conversation,
            f"notice:archived:{conversation.id}:{at}",
            text,
            targets,
            None,
            None,
            0,
            notice,
        )

    def conversations_for(self, reader: Actor) -> list[Conversation]:
        """The conversations a reader is in; for the broker's owner, every service's direct one as well."""
        owner = reader == Actor.user(self.owner)
        with self._read() as db:
            rows = db.execute(
                "SELECT c.id FROM conversations c WHERE c.archived = 0 AND (EXISTS (SELECT 1"
                " FROM conversation_members m WHERE m.conversation_id = c.id AND m.member_kind = ?"
                " AND m.member_id = ?) OR (? AND c.kind = 'direct' AND c.owner != ?))"
                " ORDER BY c.created_at, c.id",
                (reader.kind, reader.id, owner, self.owner),
            ).fetchall()
            return [self._conversation(db, row["id"]) for row in rows]

    def get_conversation(self, reader: Actor, conversation_id: str) -> Conversation:
        with self._read() as db:
            self._require_member(db, reader, conversation_id)
            return self._conversation(db, conversation_id)

    def members(self, reader: Actor, conversation_id: str) -> list[Actor]:
        with self._read() as db:
            self._require_member(db, reader, conversation_id)
            return self._members(db, conversation_id)

    def member_details(self, reader: Actor, conversation_id: str) -> list[Member]:
        """Members with the names a session addresses them by; no workspace or endpoint."""
        with self._read() as db:
            self._require_member(db, reader, conversation_id)
            highest = self._highest_adapter_version(db)
            now = self._now()
            members = []
            for actor in self._members(db, conversation_id):
                if actor.kind != "binding":
                    members.append(Member(actor.kind, actor.id, actor.id, None, True))
                    continue
                binding = self._binding(db, actor.id)
                state = self.binding_state(db, binding, now)
                expired = state == "expired"
                members.append(
                    Member(
                        actor.kind,
                        actor.id,
                        binding.title,
                        binding.provider,
                        # Existing clients use active for name resolution.
                        active=binding.active and not expired,
                        adapter=binding.adapter,
                        adapter_behind=adapter_behind(binding, highest),
                        idle=state == "idle",
                        send_modes=binding.send_modes,
                        declared=binding.declared,
                        expired=expired,
                        last_activity_at=binding.last_activity_at,
                    )
                )
            return members

    def _conversation(self, db: sqlite3.Connection, conversation_id: str) -> Conversation:
        row = db.execute("SELECT * FROM conversations WHERE id = ?", (conversation_id,)).fetchone()
        if row is None:
            raise NotFound(f"conversation {conversation_id}")
        return Conversation(
            id=row["id"],
            kind=row["kind"],
            title=row["title"],
            owner=row["owner"],
            mode=row["mode"],
            dm_binding_id=row["dm_binding_id"],
            paused=bool(row["paused"]),
            archived=bool(row["archived"]),
        )

    def _members(self, db: sqlite3.Connection, conversation_id: str) -> list[Actor]:
        rows = db.execute(
            "SELECT member_kind, member_id FROM conversation_members WHERE conversation_id = ?"
            " ORDER BY member_kind DESC, member_id",
            (conversation_id,),
        ).fetchall()
        return [Actor(row["member_kind"], row["member_id"]) for row in rows]

    def _require_member(self, db: sqlite3.Connection, actor: Actor, conversation_id: str) -> None:
        """A member of the conversation; the broker's owner also reads every service's direct conversation,
        so a service's requests are never out of the owner's sight."""
        conversation = self._conversation(db, conversation_id)
        if actor == Actor.user(self.owner) and self.service_owned(conversation):
            return
        row = db.execute(
            "SELECT 1 FROM conversation_members"
            " WHERE conversation_id = ? AND member_kind = ? AND member_id = ?",
            (conversation_id, actor.kind, actor.id),
        ).fetchone()
        if row is None:
            raise Forbidden(f"{actor.kind} {actor.id} is not a member of {conversation_id}")

    # Messages

    def post_message(
        self,
        actor: Actor,
        conversation_id: str,
        client_message_id: str,
        text: str,
        recipients: Sequence[str] | None = None,
        parent_id: str | None = None,
        mode: str = "auto",
    ) -> PostResult:
        """Persist a message, its deliveries and its event in one transaction.

        A retry with the same client_message_id returns the original; the same id with different content,
        recipients, parent, conversation or mode is refused. A mode a recipient cannot take refuses the post.
        """
        if not client_message_id:
            raise Invalid("client_message_id is required")
        if len(text.encode()) > MAX_MESSAGE_BYTES:
            raise Invalid(f"message exceeds {MAX_MESSAGE_BYTES} bytes")
        if actor.kind == "binding":
            self.expire_collaborations()
        with self._write() as db:
            return self._post(
                db, actor, conversation_id, client_message_id, text, recipients, parent_id, mode
            )

    def _post(
        self,
        db: sqlite3.Connection,
        actor: Actor,
        conversation_id: str,
        client_message_id: str,
        text: str,
        recipients: Sequence[str] | None,
        parent_id: str | None,
        mode: str = "auto",
        notice: dict[str, Any] | None = None,
    ) -> PostResult:
        self._require_member(db, actor, conversation_id)
        conversation = self._conversation(db, conversation_id)
        if conversation.kind == "direct" and conversation.dm_binding_id is not None:
            binding = self._binding(db, conversation.dm_binding_id)
            if problem := self._owner_direct_problem(conversation.owner, binding):
                raise Forbidden(problem)
        if conversation.archived:
            if actor.kind != "binding":
                raise Forbidden(REMOVED)
            conversation = self._reopen(db, conversation, actor)
        if conversation.dm_binding_id == BROKER_BINDING_ID and actor.kind == "user":
            raise Forbidden("the broker's notices take no replies")
        answers = actor.kind == "binding" and self.service_owned(conversation)
        if actor == Actor.user(self.owner) and self.service_owned(conversation):
            raise Forbidden(
                f"only {conversation.owner} posts in its requests; write to the session in your own direct"
                " conversation with it"
            )
        targets = self._resolve_recipients(db, conversation, actor, recipients)
        existing = db.execute(
            "SELECT * FROM messages WHERE actor_kind = ? AND actor_id = ? AND client_message_id = ?",
            (actor.kind, actor.id, client_message_id),
        ).fetchone()
        # An answer posted without a parent is stored under the request it answered; a retry names neither.
        stored_parent = existing["parent_id"] if existing and answers and parent_id is None else parent_id
        sha = _content_sha(conversation_id, text, targets, stored_parent)
        if existing:
            if existing["content_sha"] != sha or existing["mode"] != mode:
                raise Conflict(f"client_message_id {client_message_id} was used for different content")
            message = self._message_row(existing)
            deliveries = self._deliveries_for(db, message.id)
            return PostResult(message, deliveries, False, _owner_only(conversation, actor, deliveries))
        now = self._now()
        for binding_id in targets:
            self._require_available_recipient(self._binding(db, binding_id), now)
        answering = self._take_answer(db, conversation, actor, parent_id) if answers else None
        if actor.kind == "binding" and self._binding(db, actor.id).proxy_only:
            if parent_id is None or targets:
                raise Invalid("a proxy endpoint posts only one answer parented to its input")
            if conversation.kind == "group":
                answering = self._take_proxy_group_answer(db, conversation, actor, parent_id)
        if answering is not None:
            parent_id = answering
        parent: Message | None = None
        if parent_id is not None:
            row = db.execute("SELECT * FROM messages WHERE id = ?", (parent_id,)).fetchone()
            if row is None or row["conversation_id"] != conversation_id:
                raise Invalid("parent message is not in this conversation")
            parent = self._message_row(row)
        root_id, depth = self._chain(parent)
        if actor.kind == "binding" and not targets and actor.id != BROKER_BINDING_ID and not answers:
            self._check_reaches_someone(db, conversation, actor)
        if actor.kind == "binding" and targets:
            self._check_peer_message(db, conversation, actor, targets, parent, root_id, depth, text)
        if actor.kind == "binding" and parent_id is not None and not targets and not answers:
            from . import handoffs

            handoffs.answer(self, db, actor, parent_id, text)
        result = self._insert_message(
            db,
            actor,
            conversation,
            client_message_id,
            text,
            targets,
            parent_id,
            root_id if actor.kind == "binding" else None,
            depth if actor.kind == "binding" else 0,
            notice=notice,
            mode=mode,
        )
        if (
            actor.kind == "binding"
            and targets
            and self._conversation(db, conversation_id).mode == "collaborate"
        ):
            self._spend_turn(db, conversation_id, actor)
        if answering is not None:
            self._answered(db, answering, actor.id)
        return result

    def _where_owner(self, db: sqlite3.Connection, actor: Actor) -> str:
        """How a session reaches the broker's owner: its direct conversation with the owner, if open."""
        mine = db.execute(
            "SELECT id FROM conversations WHERE kind = 'direct' AND owner = ? AND dm_binding_id = ?",
            (self.owner, actor.id),
        ).fetchone()
        where = (
            f"write in your direct conversation with {self.owner_name}, {reply_id(mine['id'])}"
            if mine
            else f"{self.owner_name} has no direct conversation open with this session"
        )
        return f"To reach {self.owner_name}: {where}."

    def _check_reaches_someone(
        self, db: sqlite3.Connection, conversation: Conversation, actor: Actor
    ) -> None:
        """A session's post with no recipients reaches the conversation's owner only, through the app. It is
        refused where nobody reads it: a service's notices (a service's direct conversation takes it as a
        request's answer instead), and a delegated task's conversation, whose notices tell both sessions that
        nobody reads it. The refusal names who the session can address there."""
        others = [
            self._binding(db, m.id)
            for m in self._members(db, conversation.id)
            if m.kind == "binding" and m.id not in (actor.id, BROKER_BINDING_ID)
        ]
        now = self._now()
        here = (
            ", ".join(
                f"{b.title} ({reply_id(b.id)})" for b in others if b.active and not self._expired(b, now)
            )
            or "none"
        )
        if conversation.owner != self.owner:
            raise NoRecipient(
                f"{conversation.owner} reads nothing in its notices, so this message would reach nobody."
                f" Sessions you can address here: {here}. {self._where_owner(db, actor)}"
            )
        task = db.execute(
            "SELECT id FROM tasks WHERE conversation_id = ? LIMIT 1", (conversation.id,)
        ).fetchone()
        if task is not None:
            raise NoRecipient(
                f"nobody reads a task's conversation, so this message without `to` would reach nobody."
                f" Address a session with to=[its title or id], or use the task tools (bridge_task_report,"
                f" bridge_task_ask, bridge_task_answer). Sessions you can address here: {here}."
            )

    def _insert_message(
        self,
        db: sqlite3.Connection,
        actor: Actor,
        conversation: Conversation,
        client_message_id: str,
        text: str,
        targets: tuple[str, ...],
        parent_id: str | None,
        root_id: str | None,
        depth: int,
        notice: dict[str, Any] | None = None,
        mode: str = "auto",
    ) -> PostResult:
        """Write a message, its envelope in the message.accepted event and a queued delivery per target.
        Every target is admitted first (`admit`), so a message no target can take creates nothing."""
        self.admit(db, targets, mode, None if notice is None else notice.get("kind"))
        conversation_id = conversation.id
        message_id = _new_id()
        now = self._now()
        db.execute(
            "INSERT INTO messages (id, conversation_id, actor_kind, actor_id, client_message_id,"
            " content_sha, text, recipients, parent_id, created_at, root_id, depth, mode)"
            " VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                message_id,
                conversation_id,
                actor.kind,
                actor.id,
                client_message_id,
                _content_sha(conversation_id, text, targets, parent_id),
                text,
                json.dumps(list(targets)),
                parent_id,
                now,
                root_id,
                depth,
                mode,
            ),
        )
        payload: dict[str, Any] = {
            "text": text,
            "recipients": list(targets),
            "parent_id": parent_id,
            **self._envelope(
                db,
                actor,
                conversation.owner,
                targets,
                now,
                reader=conversation.dm_binding_id if conversation.kind == "notices" else None,
            ),
        }
        if notice is not None:
            payload["notice"] = notice
        self._append(db, conversation_id, "message.accepted", actor, message_id, payload)
        if actor.kind == "binding" and actor.id != BROKER_BINDING_ID:
            self._note_activity(db, actor.id, at=now)
        for binding_id in targets:
            self._enqueue(db, message_id, binding_id)
        message = self._message(db, message_id)
        deliveries = self._deliveries_for(db, message_id)
        return PostResult(message, deliveries, True, _owner_only(conversation, actor, deliveries))

    def _post_broker(
        self,
        db: sqlite3.Connection,
        conversation: Conversation,
        client_message_id: str,
        text: str,
        targets: tuple[str, ...],
        notice: dict[str, Any],
        mode: str = "auto",
    ) -> PostResult:
        """A broker notice with a stable client_message_id: a repeat finds the first and posts nothing."""
        broker = self._broker_member(db)
        existing = db.execute(
            "SELECT * FROM messages WHERE actor_kind = ? AND actor_id = ? AND client_message_id = ?",
            (broker.kind, broker.id, client_message_id),
        ).fetchone()
        if existing:
            message = self._message_row(existing)
            return PostResult(message, self._deliveries_for(db, message.id), created=False)
        return self._insert_message(
            db, broker, conversation, client_message_id, text, targets, None, None, 0, notice, mode
        )

    def admit(self, db: sqlite3.Connection, targets: Sequence[str], mode: str, kind: str | None) -> None:
        """Whether every target may be sent a message in this mode and of this notice kind. The one rule for
        every delivery the broker creates (`_insert_message`), and again for queued ones when a session
        registers. Refusals name each target and why."""
        if mode not in SEND_MODES:
            raise Invalid(f"mode must be one of {', '.join(SEND_MODES)}")
        problems = [
            p
            for binding_id in targets
            if (p := self.admission_problem(self._binding(db, binding_id), mode, kind))
        ]
        if problems:
            raise (TasksUnsupported if problems[0][0] == "tasks" else ModeUnsupported)(
                "; ".join(text for _, text in problems)
            )

    @staticmethod
    def admission_problem(binding: Binding, mode: str, kind: str | None) -> tuple[str, str] | None:
        """The reason a binding cannot be sent this, as (class, text), or None. `auto` is the adapter's own
        choice among the modes it declares, so it is always admitted; any other mode must be declared, and a
        steer needs a running turn. A task notice needs `tasks: true`."""
        supports = f"(supports: {', '.join(binding.send_modes)})"
        if kind in TASK_NOTICE_KINDS and not binding.takes_tasks:
            return (
                "tasks",
                f'"{binding.title}" ({binding.id}) has no task tools: its adapter does not declare tasks',
            )
        if mode != "auto" and mode not in binding.send_modes:
            return ("mode", f'{mode} is not supported by "{binding.title}" {supports}')
        if mode == "steer" and binding.turn_state == "idle":
            return ("mode", f'"{binding.title}" has no running turn {supports}')
        return None

    def _party(self, db: sqlite3.Connection, actor: Actor) -> dict[str, Any]:
        """A sender or recipient as every surface names it, with the identity a session declared, if any."""
        party: dict[str, Any] = {"kind": actor.kind, "id": actor.id, "title": actor.id}
        if actor.kind == "binding":
            row = db.execute("SELECT * FROM session_bindings WHERE id = ?", (actor.id,)).fetchone()
            if row:
                party["title"] = row["title"]
                declared = _declared_of(row)
                if declared is not None:
                    party["declared"] = asdict(declared)
        return party

    def _envelope(
        self,
        db: sqlite3.Connection,
        actor: Actor,
        owner: str,
        recipients: Sequence[str],
        sent_at: float,
        reader: str | None = None,
    ) -> dict[str, Any]:
        """Sender, recipients and the broker's sent time. A message with no recipients reaches the
        conversation's owner only, through the app, so "to" names the owner; a notice names the session
        that reads it (`reader`)."""
        to = [self._party(db, Actor.binding(b)) for b in recipients]
        if reader is not None:
            to.append(self._party(db, Actor.binding(reader)))
        elif not recipients and actor != self._owner_actor(owner):
            to.append(self._party(db, self._owner_actor(owner)))
        return {"from": self._party(db, actor), "to": to, "sent_at": utc_iso(sent_at)}

    def envelope(self, message: Message) -> dict[str, Any]:
        """The envelope as the message.accepted event carries it, with the notice a broker notice holds."""
        with self._read() as db:
            return self._envelope_of(db, message)

    @staticmethod
    def _envelope_of(db: sqlite3.Connection, message: Message) -> dict[str, Any]:
        row = db.execute(
            "SELECT payload FROM events WHERE conversation_id = ? AND message_id = ?"
            " AND type = 'message.accepted'",
            (message.conversation_id, message.id),
        ).fetchone()
        payload = json.loads(row["payload"]) if row else {}
        return {key: payload[key] for key in ENVELOPE if key in payload}

    def _add_envelopes(self, db: sqlite3.Connection) -> None:
        """Migration 10: the envelope on every message.accepted event written before it."""
        rows = db.execute(
            "SELECT e.conversation_id, e.seq, e.payload, m.actor_kind, m.actor_id, m.recipients,"
            " m.created_at, c.owner FROM events e JOIN messages m ON m.id = e.message_id"
            " JOIN conversations c ON c.id = e.conversation_id WHERE e.type = 'message.accepted'"
        ).fetchall()
        for row in rows:
            payload = json.loads(row["payload"])
            actor = Actor(row["actor_kind"], row["actor_id"])
            recipients = json.loads(row["recipients"])
            payload.update(self._envelope(db, actor, row["owner"], recipients, row["created_at"]))
            db.execute(
                "UPDATE events SET payload = ? WHERE conversation_id = ? AND seq = ?",
                (json.dumps(payload), row["conversation_id"], row["seq"]),
            )

    @staticmethod
    def _chain(parent: Message | None) -> tuple[str | None, int]:
        """(root owner message, agent hops from it) for a message answering `parent`."""
        if parent is None:
            return None, 1
        if parent.actor.kind != "binding":
            return parent.id, 1
        return parent.root_id, parent.depth + 1

    def _check_peer_message(
        self,
        db: sqlite3.Connection,
        conversation: Conversation,
        actor: Actor,
        targets: tuple[str, ...],
        parent: Message | None,
        root_id: str | None,
        depth: int,
        text: str,
    ) -> None:
        """A session addressing other sessions. No grant from the owner is needed (2026-11-15).

        consult: one question per session per owner message (depth 1), and one answer to it, to the
        asker only (depth 2), spending nothing. collaborate: while the collaboration is active, within its
        turn budget and deadline; a message may not repeat the one it answers. Any other peer message
        starts a collaboration itself, at the largest limits, unless the owner stopped the last one and
        has not written since. A turn or time limit only closes a window and the next peer message opens
        another, so a limit never ends coordination; the owner's stop and pause are the brakes, and the
        no-repeat rule catches an echo.
        """
        if conversation.mode == "consult" and self._consult_move(db, actor, targets, parent, root_id, depth):
            return
        if conversation.mode == "collaborate":
            collaboration = self._collaboration(db, conversation.id)
            if collaboration is not None and collaboration.active and self._now() < collaboration.expires_at:
                if parent is not None and parent.text.strip() == text.strip():
                    raise Invalid("a message may not repeat the one it answers")
                return
            self._stop_collaboration(db, conversation.id, "time limit", self.owner_of(conversation))
        self._session_collaboration(db, conversation, actor, text)

    def _consult_move(
        self,
        db: sqlite3.Connection,
        actor: Actor,
        targets: tuple[str, ...],
        parent: Message | None,
        root_id: str | None,
        depth: int,
    ) -> bool:
        """Whether a peer message is a consult question or its answer."""
        if parent is None or root_id is None:
            return False
        if depth == 1:
            if actor.id not in parent.recipients:
                return False
            asked = db.execute(
                "SELECT COUNT(*) FROM messages WHERE root_id = ? AND actor_kind = 'binding'"
                " AND actor_id = ? AND depth = 1 AND recipients != '[]'",
                (root_id, actor.id),
            ).fetchone()[0]
            return not asked
        if depth == 2 and parent.actor.kind == "binding" and actor.id in parent.recipients:
            if targets != (parent.actor.id,):
                return False
            answered = db.execute(
                "SELECT COUNT(*) FROM messages WHERE parent_id = ? AND actor_kind = 'binding'"
                " AND actor_id = ? AND recipients != '[]'",
                (parent.id, actor.id),
            ).fetchone()[0]
            return not answered
        return False

    def _session_collaboration(
        self, db: sqlite3.Connection, conversation: Conversation, actor: Actor, text: str
    ) -> None:
        """Start a collaboration for a session's peer message, unless the owner stopped the last one."""
        stop = db.execute(
            "SELECT json_extract(payload, '$.reason') AS reason, seq FROM events"
            " WHERE conversation_id = ? AND type = 'collaboration.stopped' ORDER BY seq DESC LIMIT 1",
            (conversation.id,),
        ).fetchone()
        if stop is not None and stop["reason"] == "stopped by owner":
            # The event sequence orders the stop and the owner's message; two clock readings can tie.
            spoke = db.execute(
                "SELECT 1 FROM events WHERE conversation_id = ? AND type = 'message.accepted'"
                " AND actor_kind = 'user' AND seq > ? LIMIT 1",
                (conversation.id, stop["seq"]),
            ).fetchone()
            if spoke is None:
                raise Forbidden(
                    f"the last collaboration here ended ({stop['reason']}); sessions address each other"
                    " again after the owner's next message"
                )
        title = self._binding(db, actor.id).title
        first = " ".join(text.strip().splitlines()[0].split()) if text.strip() else ""
        objective = f"{title}: {first[:SESSION_OBJECTIVE_CHARS]}" if first else f"started by {title}"
        self._begin_collaboration(
            db, conversation.id, objective, MAX_COLLABORATION_TURNS, MAX_COLLABORATION_MINUTES, actor
        )

    def _spend_turn(self, db: sqlite3.Connection, conversation_id: str, actor: Actor) -> None:
        db.execute(
            "UPDATE collaborations SET turns_used = turns_used + 1 WHERE conversation_id = ?",
            (conversation_id,),
        )
        collaboration = self._collaboration(db, conversation_id)
        if collaboration is not None and collaboration.turns_used >= collaboration.max_turns:
            conversation = self._conversation(db, conversation_id)
            self._stop_collaboration(db, conversation_id, "turn limit", self.owner_of(conversation))

    # Modes

    def set_mode(self, actor: Actor, conversation_id: str, mode: Mode) -> Conversation:
        """The owner switches a group between user_directed and consult. Collaborate starts
        through start_collaboration, which needs an objective and limits."""
        if mode == "collaborate":
            raise Invalid("start a collaboration with an objective and limits instead")
        with self._write() as db:
            conversation = self._owned_group(db, actor, conversation_id)
            if conversation.mode == "collaborate":
                self._stop_collaboration(db, conversation_id, "mode changed", actor)
            db.execute("UPDATE conversations SET mode = ? WHERE id = ?", (mode, conversation_id))
            self._append(db, conversation_id, "conversation.mode_changed", actor, None, {"mode": mode})
            return self._conversation(db, conversation_id)

    def start_collaboration(
        self, actor: Actor, conversation_id: str, objective: str, max_turns: int = 6, minutes: float = 10
    ) -> Collaboration:
        if not objective.strip():
            raise Invalid("a collaboration needs an objective")
        if not 1 <= max_turns <= MAX_COLLABORATION_TURNS:
            raise Invalid(f"max_turns must be 1 to {MAX_COLLABORATION_TURNS}")
        if not 0 < minutes <= MAX_COLLABORATION_MINUTES:
            raise Invalid(f"minutes must be above 0 and at most {MAX_COLLABORATION_MINUTES}")
        with self._write() as db:
            self._owned_group(db, actor, conversation_id)
            db.execute("UPDATE conversations SET paused = 0 WHERE id = ?", (conversation_id,))
            return self._begin_collaboration(
                db, conversation_id, objective.strip(), max_turns, minutes, actor
            )

    def _begin_collaboration(
        self,
        db: sqlite3.Connection,
        conversation_id: str,
        objective: str,
        max_turns: int,
        minutes: float,
        actor: Actor,
    ) -> Collaboration:
        now = self._now()
        db.execute(
            "INSERT INTO collaborations (conversation_id, objective, max_turns, turns_used, started_at,"
            " expires_at, active, stopped_reason) VALUES (?, ?, ?, 0, ?, ?, 1, NULL)"
            " ON CONFLICT (conversation_id) DO UPDATE SET objective = excluded.objective,"
            " max_turns = excluded.max_turns, turns_used = 0, started_at = excluded.started_at,"
            " expires_at = excluded.expires_at, active = 1, stopped_reason = NULL",
            (conversation_id, objective, max_turns, now, now + minutes * 60),
        )
        db.execute("UPDATE conversations SET mode = 'collaborate' WHERE id = ?", (conversation_id,))
        self._append(
            db,
            conversation_id,
            "collaboration.started",
            actor,
            None,
            {"objective": objective, "max_turns": max_turns, "expires_at": now + minutes * 60},
        )
        collaboration = self._collaboration(db, conversation_id)
        assert collaboration is not None
        return collaboration

    def stop_collaboration(self, actor: Actor, conversation_id: str) -> Conversation:
        with self._write() as db:
            self._owned_group(db, actor, conversation_id)
            self._stop_collaboration(db, conversation_id, "stopped by owner", actor)
            db.execute("UPDATE conversations SET mode = 'user_directed' WHERE id = ?", (conversation_id,))
            return self._conversation(db, conversation_id)

    def expire_collaborations(self) -> int:
        """Stop every collaboration past its deadline; returns how many stopped."""
        with self._read() as db:
            due = db.execute(
                "SELECT 1 FROM collaborations WHERE active = 1 AND expires_at <= ? LIMIT 1", (self._now(),)
            ).fetchone()
        if due is None:
            return 0
        with self._write() as db:
            rows = db.execute(
                "SELECT c.conversation_id, v.owner FROM collaborations c"
                " JOIN conversations v ON v.id = c.conversation_id"
                " WHERE c.active = 1 AND c.expires_at <= ?",
                (self._now(),),
            ).fetchall()
            for row in rows:
                self._stop_collaboration(
                    db, row["conversation_id"], "time limit", self._owner_actor(row["owner"])
                )
            return len(rows)

    def collaboration(self, reader: Actor, conversation_id: str) -> Collaboration | None:
        with self._read() as db:
            self._require_member(db, reader, conversation_id)
            return self._collaboration(db, conversation_id)

    def _owned_group(self, db: sqlite3.Connection, actor: Actor, conversation_id: str) -> Conversation:
        conversation = self._conversation(db, conversation_id)
        if actor != self.owner_of(conversation):
            raise Forbidden("only the owner changes a conversation's mode")
        if conversation.kind != "group":
            raise Invalid("modes apply to groups; a direct conversation has one session")
        if conversation.archived:
            raise Forbidden(REMOVED)
        return conversation

    def _stop_collaboration(
        self, db: sqlite3.Connection, conversation_id: str, reason: str, actor: Actor
    ) -> None:
        collaboration = self._collaboration(db, conversation_id)
        if collaboration is None or not collaboration.active:
            return
        db.execute(
            "UPDATE collaborations SET active = 0, stopped_reason = ? WHERE conversation_id = ?",
            (reason, conversation_id),
        )
        db.execute("UPDATE conversations SET mode = 'user_directed' WHERE id = ?", (conversation_id,))
        self._append(
            db,
            conversation_id,
            "collaboration.stopped",
            actor,
            None,
            {"reason": reason, "turns_used": collaboration.turns_used},
        )

    def _collaboration(self, db: sqlite3.Connection, conversation_id: str) -> Collaboration | None:
        row = db.execute(
            "SELECT * FROM collaborations WHERE conversation_id = ?", (conversation_id,)
        ).fetchone()
        if row is None:
            return None
        return Collaboration(
            conversation_id=row["conversation_id"],
            objective=row["objective"],
            max_turns=row["max_turns"],
            turns_used=row["turns_used"],
            started_at=row["started_at"],
            expires_at=row["expires_at"],
            active=bool(row["active"]),
            stopped_reason=row["stopped_reason"],
        )

    def _require_available_recipient(self, binding: Binding, now: float) -> None:
        if self._expired(binding, now):
            raise NoRecipient(f"{binding.title!r} has aged out. Its adapter can resume the session.")

    def _resolve_recipients(
        self,
        db: sqlite3.Connection,
        conversation: Conversation,
        actor: Actor,
        requested: Sequence[str] | None,
    ) -> tuple[str, ...]:
        member_bindings = {m.id for m in self._members(db, conversation.id) if m.kind == "binding"}
        if conversation.kind == "notices":
            if requested:
                raise Invalid("a notices conversation has no recipients: its session reads it on demand")
            return ()
        if conversation.kind == "direct":
            derived: tuple[str, ...] = (
                (cast(str, conversation.dm_binding_id),) if actor.kind != "binding" else ()
            )
            if requested is not None and tuple(sorted(requested)) != derived:
                raise Invalid("a direct conversation's recipient is fixed")
            return derived
        wanted = tuple(sorted(set(requested or ())))
        if len(wanted) != len(requested or ()):
            raise Invalid("duplicate recipients")
        unknown = [r for r in wanted if r not in member_bindings]
        if unknown:
            raise Invalid(f"recipients are not session members of this conversation: {unknown}")
        if actor.kind == "user":
            if not wanted:
                raise Invalid("a group message needs at least one recipient")
            return wanted
        if actor.id in wanted:
            raise Invalid("a session cannot address itself")
        if wanted and conversation.paused:
            raise Forbidden("the owner paused this group: no session may be addressed")
        return wanted

    def recent_messages(
        self, reader: Actor, conversation_id: str, up_to_message_id: str, limit: int = 200
    ) -> list[Message]:
        """The conversation's last `limit` messages up to and including one, oldest first."""
        with self._read() as db:
            self._require_member(db, reader, conversation_id)
            marker = db.execute(
                "SELECT rowid FROM messages WHERE id = ? AND conversation_id = ?",
                (up_to_message_id, conversation_id),
            ).fetchone()
            if marker is None:
                raise NotFound(f"message {up_to_message_id}")
            rows = db.execute(
                "SELECT * FROM messages WHERE conversation_id = ? AND rowid <= ? ORDER BY rowid DESC LIMIT ?",
                (conversation_id, marker[0], limit),
            ).fetchall()
            return [self._message_row(row) for row in reversed(rows)]

    def _message(self, db: sqlite3.Connection, message_id: str) -> Message:
        row = db.execute("SELECT * FROM messages WHERE id = ?", (message_id,)).fetchone()
        if row is None:
            raise NotFound(f"message {message_id}")
        return self._message_row(row)

    @staticmethod
    def _message_row(row: sqlite3.Row) -> Message:
        return Message(
            id=row["id"],
            conversation_id=row["conversation_id"],
            actor=Actor(row["actor_kind"], row["actor_id"]),
            client_message_id=row["client_message_id"],
            text=row["text"],
            recipients=tuple(json.loads(row["recipients"])),
            parent_id=row["parent_id"],
            created_at=row["created_at"],
            root_id=row["root_id"],
            depth=row["depth"],
            mode=row["mode"],
        )

    # Events

    def _append(
        self,
        db: sqlite3.Connection,
        conversation_id: str,
        event_type: str,
        actor: Actor,
        message_id: str | None,
        payload: dict[str, Any],
    ) -> Event:
        seq = db.execute(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE conversation_id = ?", (conversation_id,)
        ).fetchone()[0]
        event = Event(conversation_id, seq, _new_id(), event_type, actor, message_id, payload, self._now())
        db.execute(
            "INSERT INTO events VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                conversation_id,
                seq,
                event.event_id,
                event_type,
                actor.kind,
                actor.id,
                message_id,
                json.dumps(payload),
                event.created_at,
            ),
        )
        self._pending.append(event)
        return event

    def events_after(
        self, reader: Actor, conversation_id: str, after: int = 0, limit: int = 500
    ) -> list[Event]:
        with self._read() as db:
            self._require_member(db, reader, conversation_id)
            rows = db.execute(
                "SELECT * FROM events WHERE conversation_id = ? AND seq > ? ORDER BY seq LIMIT ?",
                (conversation_id, after, limit),
            ).fetchall()
            return [
                Event(
                    row["conversation_id"],
                    row["seq"],
                    row["event_id"],
                    row["type"],
                    Actor(row["actor_kind"], row["actor_id"]),
                    row["message_id"],
                    json.loads(row["payload"]),
                    row["created_at"],
                )
                for row in rows
            ]

    def message_record(self, reader: Actor, message_id: str, event_limit: int = 200) -> MessageRecord:
        """One message by id for a member of its conversation. It shows nothing a member could not already
        read through events_after; it saves paging the whole conversation to find one message."""
        with self._read() as db:
            message = self._message(db, message_id)
            self._require_member(db, reader, message.conversation_id)
            rows = db.execute(
                "SELECT * FROM events WHERE conversation_id = ? AND message_id = ? ORDER BY seq LIMIT ?",
                (message.conversation_id, message_id, event_limit),
            ).fetchall()
            events = tuple(
                Event(
                    row["conversation_id"],
                    row["seq"],
                    row["event_id"],
                    row["type"],
                    Actor(row["actor_kind"], row["actor_id"]),
                    row["message_id"],
                    json.loads(row["payload"]),
                    row["created_at"],
                )
                for row in rows
            )
            seq = next((e.seq for e in events if e.type == "message.accepted"), 0)
            read_at = {
                row["delivery_id"]: row["at"]
                for row in db.execute(
                    "SELECT json_extract(payload, '$.delivery_id') AS delivery_id, MIN(created_at) AS at"
                    " FROM events WHERE conversation_id = ? AND message_id = ? AND type = 'delivery.changed'"
                    " AND json_extract(payload, '$.state') IN ('consumed', 'responded')"
                    " GROUP BY delivery_id",
                    (message.conversation_id, message_id),
                )
            }
            views = []
            for row in db.execute(
                "SELECT d.*, b.title AS recipient_title FROM deliveries d"
                " JOIN session_bindings b ON b.id = d.binding_id WHERE d.message_id = ? ORDER BY d.seq",
                (message_id,),
            ).fetchall():
                views.append(
                    DeliveryView(
                        self._delivery_row(row),
                        row["recipient_title"],
                        row["updated_at"],
                        read_at.get(row["id"]),
                    )
                )
            return MessageRecord(message, seq, tuple(views), events)

    # Deliveries

    def claim_next(self, binding_id: str, lease_generation: int) -> tuple[Delivery, Message] | None:
        """Hand the oldest queued delivery for a session to its adapter, across every conversation, when
        `may_claim` allows its mode; nothing is handed out while the wake ladder holds the session."""
        with self._write() as db:
            binding = self._require_lease(db, binding_id, lease_generation)
            # A request past its deadline ends before the claim looks at the queue, so it is never handed
            # out and what waited behind it is the head now.
            now = self._now()
            self._expire_requests(db, now, binding_id)
            if (
                self._expired(binding, now)
                or binding.held_at is not None
                or runtime_hold(db, binding) is not None
            ):
                return None
            row = self._next_queued(db, binding_id)
            if row is None:
                return None
            rows = db.execute(
                f"{INFLIGHT_STATES_BY_BINDING} AND {untransferred_delivery()} GROUP BY d.state",
                (binding_id, *INFLIGHT),
            ).fetchall()
            in_flight = {r["state"] for r in rows}
            if not may_claim(
                row["mode"],
                in_flight,
                binding,
                request=bool(row["request"]),
                request_in_flight=any(r["request"] for r in rows),
                turn_released=self._turn_released(db, binding, now),
            ):
                # Held, and so are the deliveries behind it: nothing enters flight, so no ladder runs.
                return None
            delivery = self._set_state(
                db, row["id"], "dispatching", None, Actor.binding(binding_id), lease_generation
            )
            if row["request"]:
                # Handed to a session in no turn: the turn this starts is the request's until it ends.
                db.execute(
                    "UPDATE session_bindings SET turn_request = ?, turn_request_began_at = NULL WHERE id = ?",
                    (delivery.id, binding_id),
                )
            runtime = runtime_of(binding)
            db.execute(
                "UPDATE deliveries SET runtime_version = ? WHERE id = ?",
                (runtime[1] if runtime else None, delivery.id),
            )
            return delivery, self._message(db, delivery.message_id)

    @staticmethod
    def _next_queued(db: sqlite3.Connection, binding_id: str) -> sqlite3.Row | None:
        """The head of a session's queue: its oldest queued delivery with its message's mode."""
        return cast(
            sqlite3.Row | None,
            db.execute(
                f"SELECT d.id, d.message_id, m.mode, m.conversation_id, {IS_REQUEST} AS request"
                " FROM deliveries d JOIN messages m ON m.id = d.message_id"
                " WHERE d.binding_id = ? AND d.state = 'queued'"
                f" AND {untransferred_delivery()} ORDER BY d.seq LIMIT 1",
                (binding_id,),
            ).fetchone(),
        )

    def transition(
        self,
        delivery_id: str,
        binding_id: str,
        lease_generation: int,
        to_state: DeliveryState,
        native_turn_id: str | None = None,
        reason: str | None = None,
    ) -> Delivery:
        with self._write() as db:
            return self._transition(
                db, delivery_id, binding_id, lease_generation, to_state, native_turn_id, reason
            )

    def cancel_pending(self, actor: Actor, conversation_id: str) -> list[Delivery]:
        """Conversation-scoped stop: cancel this conversation's queued deliveries only."""
        with self._write() as db:
            conversation = self._conversation(db, conversation_id)
            if actor != self.owner_of(conversation):
                raise Forbidden("only the owner stops a conversation")
            rows = db.execute(
                "SELECT d.id FROM deliveries d JOIN messages m ON m.id = d.message_id"
                " WHERE m.conversation_id = ? AND d.state = 'queued'"
                f" AND {untransferred_delivery()} ORDER BY d.seq",
                (conversation_id,),
            ).fetchall()
            return [
                self._set_state(
                    db, row["id"], "cancelled", None, actor, reason="the owner stopped the conversation"
                )
                for row in rows
            ]

    def redirect(
        self, actor: Actor, delivery_id: str, to_binding_id: str, expected_state: DeliveryState
    ) -> RedirectResult:
        """The owner sends one of their messages again, to the right session.

        The copy is a new owner message: in the same group, or in the owner's direct conversation
        with the target, since a direct conversation keeps its one session. A source still queued
        is cancelled; one already handed over keeps its state. A repeat returns the first copy.
        """
        with self._write() as db:
            source = self._delivery(db, delivery_id)
            original = self._message(db, source.message_id)
            conversation = self._conversation(db, original.conversation_id)
            if actor != self.owner_of(conversation):
                raise Forbidden("only the owner redirects a message")
            if original.actor != actor:
                raise Invalid("only the owner's own messages are redirected")
            client_message_id = f"redirect:{original.id}:{to_binding_id}"
            earlier = db.execute(
                "SELECT id FROM messages WHERE actor_kind = ? AND actor_id = ? AND client_message_id = ?",
                (actor.kind, actor.id, client_message_id),
            ).fetchone()
            if earlier:
                copy = self._message(db, earlier["id"])
                recorded = db.execute(
                    "SELECT payload FROM events WHERE conversation_id = ? AND message_id = ?"
                    " AND type = 'delivery.redirected'",
                    (conversation.id, original.id),
                ).fetchall()
                disposition: Literal["moved", "copied"] = "copied"
                for row in recorded:
                    payload = json.loads(row["payload"])
                    if payload["to_message_id"] == copy.id:
                        disposition = payload["disposition"]
                return RedirectResult(source, copy, self._deliveries_for(db, copy.id)[0], disposition, False)
            from . import handoffs

            if handoffs.delivery_in_custody(db, source.id):
                raise Conflict("this delivery is in the expiry handoff")
            if source.state != expected_state:
                raise Conflict(f"delivery {delivery_id} is {source.state}, not {expected_state}")
            target = self._binding(db, to_binding_id)
            if not target.active:
                raise Invalid(f"binding {to_binding_id} is not active")
            if to_binding_id == source.binding_id:
                raise Invalid("the delivery is already that session's")
            if conversation.kind == "direct":
                destination = self._open_direct(db, conversation.owner, to_binding_id)
                recipients: list[str] | None = None
            else:
                if to_binding_id in original.recipients:
                    raise Conflict("the message already went to that session")
                destination = conversation
                recipients = [to_binding_id]
            posted = self._post(
                db, actor, destination.id, client_message_id, original.text, recipients, None, original.mode
            )
            disposition = "copied"
            if source.state == "queued":
                source = self._set_state(
                    db, source.id, "cancelled", None, actor, reason=f"moved to session {to_binding_id}"
                )
                disposition = "moved"
            delivery = posted.deliveries[0]
            self._append(
                db,
                conversation.id,
                "delivery.redirected",
                actor,
                original.id,
                {
                    "delivery_id": source.id,
                    "binding_id": source.binding_id,
                    "to_binding_id": to_binding_id,
                    "to_conversation_id": destination.id,
                    "to_message_id": posted.message.id,
                    "to_delivery_id": delivery.id,
                    "disposition": disposition,
                },
            )
            return RedirectResult(source, posted.message, delivery, disposition, created=True)

    def deliveries_for(self, message_id: str) -> tuple[Delivery, ...]:
        with self._read() as db:
            return self._deliveries_for(db, message_id)

    def _require_lease(self, db: sqlite3.Connection, binding_id: str, lease_generation: int) -> Binding:
        binding = self._binding(db, binding_id)
        if not binding.active:
            raise Forbidden(f"binding {binding_id} is not active")
        if binding.lease_generation != lease_generation:
            raise Conflict(
                f"stale lease generation {lease_generation}; current is {binding.lease_generation}"
            )
        return binding

    def _require_delivery_access(self, db: sqlite3.Connection, binding: Binding, delivery_id: str) -> None:
        from . import handoffs

        if self.binding_expired(binding) or handoffs.delivery_in_custody(db, delivery_id):
            raise Conflict("this delivery is in the expiry handoff")

    def _transition(
        self,
        db: sqlite3.Connection,
        delivery_id: str,
        binding_id: str,
        lease_generation: int,
        to_state: DeliveryState,
        native_turn_id: str | None,
        reason: str | None = None,
    ) -> Delivery:
        binding = self._require_lease(db, binding_id, lease_generation)
        current = self._delivery(db, delivery_id)
        if current.binding_id != binding_id:
            raise Forbidden("delivery belongs to another session")
        self._require_delivery_access(db, binding, delivery_id)
        if current.lease_generation != lease_generation:
            raise Conflict("delivery was issued under another lease generation")
        if to_state == "responded" and binding.proxy_only:
            if current.state == "responded":
                return current
            raise Invalid("a proxy delivery responds only when the broker stores its answer")
        if to_state == "responded" and is_request(db, current.message_id):
            # Only the broker answers a request, when the session's answer is stored; an adapter's report that
            # it responded says only that the request was handed over, so it is kept as read, unanswered.
            if current.state in ("responded", "consumed"):
                return current
            to_state = "consumed"
        if to_state not in TRANSITIONS[current.state]:
            raise Invalid(f"delivery cannot go from {current.state} to {to_state}")
        if to_state in REASON_STATES and not (reason and reason.strip()):
            reason = f"the adapter reported {to_state} with no reason"
        delivery = self._set_state(
            db, delivery_id, to_state, native_turn_id, Actor.binding(binding_id), reason=reason
        )
        if to_state in READ_STATES and current.state not in READ_STATES:
            # A delivery counts as read once, when it first reaches a read state: a reply to one already
            # read does not end a hold or reset the closures counted since.
            self._resume(db, binding_id, "the session read a message")
        return delivery

    def _set_state(
        self,
        db: sqlite3.Connection,
        delivery_id: str,
        to_state: DeliveryState,
        native_turn_id: str | None,
        actor: Actor,
        lease_generation: int | None = None,
        reason: str | None = None,
    ) -> Delivery:
        """Write a state change and its event. The lease generation is stamped when dispatch starts.
        Leaving flight clears the wake ladder; a non-normal end must say why. Every path into a read or a
        failed end passes here, so this is where the sender's receipt or failure notice is written."""
        if to_state in REASON_STATES and not reason:
            raise ValueError(f"a change to {to_state} needs a reason")
        if to_state == "queued" and not self._enqueueing:
            raise AssertionError("a delivery enters the queue only through _enqueue, which admits it")
        before = self._delivery(db, delivery_id).state
        attempt_bump = 1 if to_state == "dispatching" else 0
        in_flight = to_state in INFLIGHT
        at = self._now()
        db.execute(
            "UPDATE deliveries SET state = ?, attempt = attempt + ?,"
            " native_turn_id = COALESCE(?, native_turn_id),"
            " lease_generation = COALESCE(?, lease_generation), updated_at = ?,"
            " reason = COALESCE(?, reason),"
            " wake_due_at = CASE WHEN ? THEN wake_due_at END,"
            " close_at = CASE WHEN ? THEN close_at END,"
            " rewake_wanted = CASE WHEN ? THEN rewake_wanted ELSE 0 END WHERE id = ?",
            (
                to_state,
                attempt_bump,
                native_turn_id,
                lease_generation,
                at,
                reason,
                in_flight,
                in_flight,
                in_flight,
                delivery_id,
            ),
        )
        delivery = self._delivery(db, delivery_id)
        message = self._message(db, delivery.message_id)
        payload: dict[str, Any] = {
            "delivery_id": delivery.id,
            "binding_id": delivery.binding_id,
            "state": to_state,
            "native_turn_id": delivery.native_turn_id,
        }
        if reason:
            payload["reason"] = reason
        self._append(db, message.conversation_id, "delivery.changed", actor, message.id, payload)
        if to_state in READ_STATES and actor == Actor.binding(delivery.binding_id):
            from . import handoffs

            handoffs.acknowledge(db, delivery.binding_id, message.id, at)
            self._note_activity(db, delivery.binding_id, at=at)
        if to_state in READ_STATES and before not in READ_STATES:
            self._record_read(db, delivery, message)
        elif to_state in FAILED_STATES and actor != message.actor:
            # A sender who ended the delivery itself (the owner retiring a session) is not told of it.
            self._notify_failure(db, delivery, message, cast(str, reason))
        return delivery

    def _told(self, message: Message) -> bool:
        """Whether a message's sender hears about its deliveries: the owner and the sessions. The broker's
        own notices never produce another (no loops), and other users, such as a service, read nothing."""
        if message.actor.kind != "binding":
            return message.actor == Actor.user(self.owner)
        return message.actor.id != BROKER_BINDING_ID

    def _record_read(self, db: sqlite3.Connection, delivery: Delivery, message: Message) -> None:
        """A session sender's receipt, kept until its next read takes it. The owner reads read state
        from the message itself (message_record), so needs no row."""
        if message.actor.kind != "binding" or not self._told(message):
            return
        db.execute(
            "INSERT OR IGNORE INTO sender_notices (kind, delivery_id, message_id, sender_kind, sender_id,"
            " state, at) VALUES ('read', ?, ?, 'binding', ?, ?, ?)",
            (delivery.id, message.id, message.actor.id, delivery.state, self._now()),
        )

    def _notify_failure(
        self, db: sqlite3.Connection, delivery: Delivery, message: Message, reason: str
    ) -> None:
        """Tell the sender one recipient's delivery ended failed or uncertain. The owner gets a post in
        the `Duplex broker` conversation; a session gets a broker message in the conversation it wrote
        in, addressed to it, which is delivered and wakes it like any other."""
        if not self._told(message):
            return
        at = self._now()
        conversation = self._conversation(db, message.conversation_id)
        recipient = self._party(db, Actor.binding(delivery.binding_id))
        notice = {
            "kind": "delivery_failed",
            "message_id": message.id,
            "conversation_id": conversation.id,
            "recipient": recipient,
            "state": delivery.state,
            "reason": reason,
            "at": utc_iso(at),
        }
        text = (
            f"Delivery of your message {reply_id(message.id)} in {conversation.title} to "
            f"{recipient['title']} ended {delivery.state} at {notice['at']}: {reason}"
        )
        broker = self._broker_member(db)
        client_message_id = f"notice:{delivery.id}"
        if message.actor.kind == "user":
            notices = self._conversation(db, self._open_notices(db, self.owner))
            posted = self._insert_message(
                db, broker, notices, client_message_id, text, (), None, None, 0, notice
            )
        else:
            sender = self._binding(db, message.actor.id)
            targets = (sender.id,) if sender.active else ()
            posted = self._insert_message(
                db, broker, conversation, client_message_id, text, targets, message.id, None, 0, notice
            )
        db.execute(
            "INSERT OR IGNORE INTO sender_notices (kind, delivery_id, message_id, sender_kind, sender_id,"
            " state, reason, at, notice_message_id) VALUES ('failed', ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                delivery.id,
                message.id,
                message.actor.kind,
                message.actor.id,
                delivery.state,
                reason,
                at,
                posted.message.id,
            ),
        )

    def take_receipts(self, binding_id: str) -> list[Receipt]:
        """A session's receipts not yet reported, oldest first; each is reported once."""
        with self._write() as db:
            rows = db.execute(
                "SELECT n.id, n.message_id, n.state, n.at, m.conversation_id, m.created_at, b.title"
                " FROM sender_notices n JOIN messages m ON m.id = n.message_id"
                " JOIN deliveries d ON d.id = n.delivery_id JOIN session_bindings b ON b.id = d.binding_id"
                " WHERE n.kind = 'read' AND n.sender_kind = 'binding' AND n.sender_id = ?"
                " AND n.reported_at IS NULL ORDER BY n.id",
                (binding_id,),
            ).fetchall()
            db.executemany(
                "UPDATE sender_notices SET reported_at = ? WHERE id = ?",
                [(self._now(), row["id"]) for row in rows],
            )
            if rows:
                self._note_activity(db, binding_id)
        return [
            Receipt(
                message_id=row["message_id"],
                conversation_id=row["conversation_id"],
                recipient=row["title"],
                state=row["state"],
                read_at=row["at"],
                sent_at=row["created_at"],
            )
            for row in rows
        ]

    def _delivery(self, db: sqlite3.Connection, delivery_id: str) -> Delivery:
        row = db.execute("SELECT * FROM deliveries WHERE id = ?", (delivery_id,)).fetchone()
        if row is None:
            raise NotFound(f"delivery {delivery_id}")
        return self._delivery_row(row)

    def _deliveries_for(self, db: sqlite3.Connection, message_id: str) -> tuple[Delivery, ...]:
        rows = db.execute(
            "SELECT * FROM deliveries WHERE message_id = ? ORDER BY seq", (message_id,)
        ).fetchall()
        return tuple(self._delivery_row(row) for row in rows)

    def deliveries_in_states(self, binding_id: str, states: Sequence[str]) -> list[dict[str, Any]]:
        """One session's own deliveries in the given states, oldest first, for its adapter to reconcile
        against. Reads only."""
        bad = [x for x in states if x not in DELIVERY_STATES]
        if bad or not states:
            raise Invalid(f"state must be a list of: {', '.join(DELIVERY_STATES)}")
        with self._read() as db:
            if self.binding_expired(self._binding(db, binding_id)):
                return []
            rows = db.execute(
                "SELECT d.id, d.state, d.native_turn_id, d.message_id, m.conversation_id FROM deliveries d"
                " JOIN messages m ON m.id = d.message_id"
                f" WHERE d.binding_id = ? AND d.state IN ({', '.join('?' * len(states))})"
                f" AND {untransferred_delivery()} ORDER BY d.seq",
                (binding_id, *states),
            ).fetchall()
        return [dict(r) for r in rows]

    @staticmethod
    def _delivery_row(row: sqlite3.Row) -> Delivery:
        return Delivery(
            id=row["id"],
            message_id=row["message_id"],
            binding_id=row["binding_id"],
            state=row["state"],
            attempt=row["attempt"],
            native_turn_id=row["native_turn_id"],
            lease_generation=row["lease_generation"],
            rewakes=row["rewakes"],
            reason=row["reason"],
            wakes_sent=row["wakes_sent"],
        )
