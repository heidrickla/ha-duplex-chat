BEGIN TRANSACTION;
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
CREATE TABLE connector_clients (
  client_id TEXT PRIMARY KEY,
  redirect_uris TEXT NOT NULL,
  created_at REAL NOT NULL
);
CREATE TABLE connector_subscriptions (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  arguments TEXT NOT NULL,
  url TEXT NOT NULL,
  secret TEXT NOT NULL,
  refresh_before REAL NOT NULL,
  created_at REAL NOT NULL, renewed_at REAL, renewals INTEGER NOT NULL DEFAULT 0, last_event_at REAL, last_event_id TEXT, last_status INTEGER,
  UNIQUE (name, url)
);
CREATE TABLE connector_tokens (
  token_sha TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('access', 'refresh')),
  client_id TEXT NOT NULL,
  expires_at REAL NOT NULL,
  created_at REAL NOT NULL
);
CREATE TABLE conversation_members (
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  member_kind TEXT NOT NULL CHECK (member_kind IN ('user', 'binding')),
  member_id TEXT NOT NULL,
  role TEXT NOT NULL,
  PRIMARY KEY (conversation_id, member_kind, member_id)
);
INSERT INTO "conversation_members" VALUES('7e666770a9cb452cae986932e0ae20eb','user','owner','owner');
INSERT INTO "conversation_members" VALUES('7e666770a9cb452cae986932e0ae20eb','binding','67655caeb46b483eb00ea26d413b1d08','session');
INSERT INTO "conversation_members" VALUES('9e648dc568d148228a7dfbd1e6c0a47c','user','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('9e648dc568d148228a7dfbd1e6c0a47c','binding','67655caeb46b483eb00ea26d413b1d08','session');
CREATE TABLE conversations (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('group', 'direct', 'notices')),
  title TEXT NOT NULL,
  owner TEXT NOT NULL,
  mode TEXT NOT NULL CHECK (mode IN ('user_directed', 'consult', 'collaborate')),
  dm_binding_id TEXT REFERENCES session_bindings (id),
  paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
  created_at REAL NOT NULL, archived INTEGER NOT NULL DEFAULT 0, read_seq INTEGER NOT NULL DEFAULT 0,
  CHECK ((kind IN ('direct', 'notices')) = (dm_binding_id IS NOT NULL)),
  CHECK (kind = 'group' OR mode = 'user_directed')
);
INSERT INTO "conversations" VALUES('7e666770a9cb452cae986932e0ae20eb','direct','worker','owner','user_directed','67655caeb46b483eb00ea26d413b1d08',0,1800000002.0,0,0);
INSERT INTO "conversations" VALUES('9e648dc568d148228a7dfbd1e6c0a47c','direct','worker','forge-queue','user_directed','67655caeb46b483eb00ea26d413b1d08',0,1800000013.0,0,0);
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
  updated_at REAL NOT NULL, wake_due_at REAL, rewakes INTEGER NOT NULL DEFAULT 0, rewake_wanted INTEGER NOT NULL DEFAULT 0, wakes_sent INTEGER NOT NULL DEFAULT 0, close_at REAL, reason TEXT, runtime_version TEXT,
  UNIQUE (message_id, binding_id)
);
INSERT INTO "deliveries" VALUES('1b7a04a643df429e945f2ea58c000586','369a666808a346818cc771b782c8a3b1','67655caeb46b483eb00ea26d413b1d08','accepted',1,'turn-1',1,1,1800000009.0,NULL,0,0,0,NULL,NULL,NULL);
INSERT INTO "deliveries" VALUES('2ffaa8a1df954c80a00159e264a7c2cb','da3ae7ea0a144865b1f724e4f788fff0','67655caeb46b483eb00ea26d413b1d08','queued',0,NULL,1,2,1800000017.0,NULL,0,0,0,NULL,NULL,NULL);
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
INSERT INTO "events" VALUES('7e666770a9cb452cae986932e0ae20eb',1,'f5b27df5d2b8428db7d9620d1c9e30ea','message.accepted','user','owner','369a666808a346818cc771b782c8a3b1','{"text": "the owner''s plan", "recipients": ["67655caeb46b483eb00ea26d413b1d08"], "parent_id": null, "from": {"kind": "user", "id": "owner", "title": "owner"}, "to": [{"kind": "binding", "id": "67655caeb46b483eb00ea26d413b1d08", "title": "worker"}], "sent_at": "2027-01-15T08:00:03Z"}',1800000004.0);
INSERT INTO "events" VALUES('7e666770a9cb452cae986932e0ae20eb',2,'f0020fda3e0a4321a58ea3d5c7668f64','delivery.changed','user','owner','369a666808a346818cc771b782c8a3b1','{"delivery_id": "1b7a04a643df429e945f2ea58c000586", "binding_id": "67655caeb46b483eb00ea26d413b1d08", "state": "queued"}',1800000006.0);
INSERT INTO "events" VALUES('7e666770a9cb452cae986932e0ae20eb',3,'2de95c6dbf474fa0af5a2fe79534390f','delivery.changed','binding','67655caeb46b483eb00ea26d413b1d08','369a666808a346818cc771b782c8a3b1','{"delivery_id": "1b7a04a643df429e945f2ea58c000586", "binding_id": "67655caeb46b483eb00ea26d413b1d08", "state": "dispatching", "native_turn_id": null}',1800000008.0);
INSERT INTO "events" VALUES('7e666770a9cb452cae986932e0ae20eb',4,'f69ee2fd52f642c69e53836d652cf203','delivery.changed','binding','67655caeb46b483eb00ea26d413b1d08','369a666808a346818cc771b782c8a3b1','{"delivery_id": "1b7a04a643df429e945f2ea58c000586", "binding_id": "67655caeb46b483eb00ea26d413b1d08", "state": "accepted", "native_turn_id": "turn-1"}',1800000010.0);
INSERT INTO "events" VALUES('9e648dc568d148228a7dfbd1e6c0a47c',1,'c7de513bbed1428abc9d4d625a76a037','message.accepted','user','forge-queue','da3ae7ea0a144865b1f724e4f788fff0','{"text": "review the brief", "recipients": ["67655caeb46b483eb00ea26d413b1d08"], "parent_id": null, "from": {"kind": "user", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "67655caeb46b483eb00ea26d413b1d08", "title": "worker"}], "sent_at": "2027-01-15T08:00:15Z"}',1800000016.0);
INSERT INTO "events" VALUES('9e648dc568d148228a7dfbd1e6c0a47c',2,'93ec423dc001438e93fb16cf0ca71437','delivery.changed','user','forge-queue','da3ae7ea0a144865b1f724e4f788fff0','{"delivery_id": "2ffaa8a1df954c80a00159e264a7c2cb", "binding_id": "67655caeb46b483eb00ea26d413b1d08", "state": "queued"}',1800000018.0);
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
  created_at REAL NOT NULL, root_id TEXT, depth INTEGER NOT NULL DEFAULT 0, mode TEXT NOT NULL DEFAULT 'auto'
  CHECK (mode IN ('auto', 'queue', 'steer', 'restart')),
  UNIQUE (actor_kind, actor_id, client_message_id)
);
INSERT INTO "messages" VALUES('369a666808a346818cc771b782c8a3b1','7e666770a9cb452cae986932e0ae20eb','user','owner','owner-1','6a08ca1a0768785cf352835dff5a9e7f5f08056d876bdc7a22c07d8a68831334','the owner''s plan','["67655caeb46b483eb00ea26d413b1d08"]',NULL,1800000003.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('da3ae7ea0a144865b1f724e4f788fff0','9e648dc568d148228a7dfbd1e6c0a47c','user','forge-queue','req-1','526650c7869d959dae885034650c025a01d97b8d3a9571ab863889ab7c2166dd','review the brief','["67655caeb46b483eb00ea26d413b1d08"]',NULL,1800000015.0,NULL,0,'auto');
CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
INSERT INTO "meta" VALUES('owner_id','owner');
CREATE TABLE refusals (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at REAL NOT NULL,
  source TEXT NOT NULL,
  what TEXT NOT NULL,
  reason TEXT NOT NULL
);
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
CREATE TABLE schema_version (version INTEGER NOT NULL);
INSERT INTO "schema_version" VALUES(16);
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
CREATE TABLE session_bindings (
  id TEXT PRIMARY KEY,
  provider TEXT NOT NULL CHECK (provider IN ('claude', 'codex', 'mock', 'model', 'broker', 'chatgpt', 'opencode')),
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
, expiries INTEGER NOT NULL DEFAULT 0, held_at REAL, adapter TEXT, turn_state TEXT NOT NULL DEFAULT 'unknown'
  CHECK (turn_state IN ('busy', 'idle', 'waiting', 'unknown')), turn_waiting_for TEXT, turn_state_at REAL, turn_seq INTEGER NOT NULL DEFAULT 0, notice_at REAL);
INSERT INTO "session_bindings" VALUES('67655caeb46b483eb00ea26d413b1d08','codex','thread-1','worker','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"]}',1,'0425b83640c7a2222a2a44bedc595d315466ad5c36c2aaa0f959a3957a354320',1,1800000000.0,1800000001.0,0,NULL,NULL,'busy',NULL,1800000011.0,0,NULL);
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
CREATE UNIQUE INDEX one_active_binding ON session_bindings (provider, native_id) WHERE active = 1;
CREATE UNIQUE INDEX one_dm ON conversations (owner, dm_binding_id) WHERE kind = 'direct';
CREATE INDEX deliveries_by_binding ON deliveries (binding_id, state, seq);
CREATE INDEX refusals_at ON refusals (at)
;
CREATE INDEX sender_notices_by_sender ON sender_notices (sender_kind, sender_id, kind, reported_at);
CREATE INDEX sender_notices_by_notice ON sender_notices (notice_message_id)
;
CREATE INDEX tasks_by_assignee ON tasks (assignee_id, status);
CREATE INDEX tasks_by_requester ON tasks (requester_id, status);
CREATE INDEX tasks_by_parent ON tasks (parent_id);
CREATE INDEX task_questions_by_task ON task_questions (task_id, state);
CREATE INDEX scheduled_sends_by_state ON scheduled_sends (state, due_at);
CREATE INDEX scheduled_sends_by_message ON scheduled_sends (message_id);
CREATE INDEX waker_starts_by_request ON waker_starts (request_id, at)
;
CREATE UNIQUE INDEX one_live_breach ON runtime_breaches (runtime, runtime_version, clause, "check")
  WHERE state != 'closed';
CREATE INDEX deliveries_by_end ON deliveries (state, updated_at, runtime_version, binding_id)
;
CREATE UNIQUE INDEX one_notices ON conversations (owner, dm_binding_id) WHERE kind = 'notices'
;
DELETE FROM "sqlite_sequence";
COMMIT;
