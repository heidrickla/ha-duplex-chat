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
  member_kind TEXT NOT NULL CHECK (member_kind IN ('user', 'binding', 'service')),
  member_id TEXT NOT NULL,
  role TEXT NOT NULL,
  PRIMARY KEY (conversation_id, member_kind, member_id)
);
INSERT INTO "conversation_members" VALUES('2c754f97c09145d08ea124c623ac0256','user','owner','owner');
INSERT INTO "conversation_members" VALUES('2c754f97c09145d08ea124c623ac0256','binding','6764202ec8f842958c357a589ca39af1','session');
INSERT INTO "conversation_members" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e','binding','6764202ec8f842958c357a589ca39af1','session');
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
INSERT INTO "conversations" VALUES('2c754f97c09145d08ea124c623ac0256','direct','worker','owner','user_directed','6764202ec8f842958c357a589ca39af1',0,1800000000.0,0,0);
INSERT INTO "conversations" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e','direct','worker','forge-queue','user_directed','6764202ec8f842958c357a589ca39af1',0,1800000000.0,0,0);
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
INSERT INTO "deliveries" VALUES('ba4e739549a24f1a8a9f77efe12b61f4','b12dd0904ed54a8abe66235ac78d6706','6764202ec8f842958c357a589ca39af1','responded',1,'turn-1',1,1,1800000000.0,NULL,0,0,0,NULL,NULL,NULL);
INSERT INTO "deliveries" VALUES('92ab96e11d4c4399af571718ec10f4b3','afc8c977aa2d4576877f53c37c5b31f5','6764202ec8f842958c357a589ca39af1','accepted',1,'turn-2',1,2,1800000000.0,NULL,0,0,0,NULL,NULL,NULL);
INSERT INTO "deliveries" VALUES('77366eda02804a0fa3742d2da4aacd72','cda5f87d45d241af924446b5cdc242fb','6764202ec8f842958c357a589ca39af1','queued',0,NULL,1,3,1800003600.0,NULL,0,0,0,NULL,NULL,NULL);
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
INSERT INTO "events" VALUES('2c754f97c09145d08ea124c623ac0256',1,'ef15201dc6ba437dbb7ca66b137ad02f','message.accepted','user','owner','b12dd0904ed54a8abe66235ac78d6706','{"text": "the owner''s plan", "recipients": ["6764202ec8f842958c357a589ca39af1"], "parent_id": null, "from": {"kind": "user", "id": "owner", "title": "owner"}, "to": [{"kind": "binding", "id": "6764202ec8f842958c357a589ca39af1", "title": "worker"}], "sent_at": "2027-01-15T08:00:00Z"}',1800000000.0);
INSERT INTO "events" VALUES('2c754f97c09145d08ea124c623ac0256',2,'1780361f649f47fa9c7578317da01c09','delivery.changed','user','owner','b12dd0904ed54a8abe66235ac78d6706','{"delivery_id": "ba4e739549a24f1a8a9f77efe12b61f4", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "queued"}',1800000000.0);
INSERT INTO "events" VALUES('2c754f97c09145d08ea124c623ac0256',3,'be058f1852124b4e9f6be08a3e6d2749','delivery.changed','binding','6764202ec8f842958c357a589ca39af1','b12dd0904ed54a8abe66235ac78d6706','{"delivery_id": "ba4e739549a24f1a8a9f77efe12b61f4", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "dispatching", "native_turn_id": null}',1800000000.0);
INSERT INTO "events" VALUES('2c754f97c09145d08ea124c623ac0256',4,'9484d23541524204b73463e1eb1ba101','delivery.changed','binding','6764202ec8f842958c357a589ca39af1','b12dd0904ed54a8abe66235ac78d6706','{"delivery_id": "ba4e739549a24f1a8a9f77efe12b61f4", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "accepted", "native_turn_id": "turn-1"}',1800000000.0);
INSERT INTO "events" VALUES('2c754f97c09145d08ea124c623ac0256',5,'bbd79fea7c58426dbe39fd7115d4242b','delivery.changed','binding','6764202ec8f842958c357a589ca39af1','b12dd0904ed54a8abe66235ac78d6706','{"delivery_id": "ba4e739549a24f1a8a9f77efe12b61f4", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "responded", "native_turn_id": "turn-1"}',1800000000.0);
INSERT INTO "events" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e',1,'64c9ec6a1cfa406e9ba5188bf0d7c0eb','message.accepted','service','forge-queue','afc8c977aa2d4576877f53c37c5b31f5','{"text": "review the brief", "recipients": ["6764202ec8f842958c357a589ca39af1"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "6764202ec8f842958c357a589ca39af1", "title": "worker"}], "sent_at": "2027-01-15T08:00:00Z"}',1800000000.0);
INSERT INTO "events" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e',2,'ee962b333bd5483eb3b1e91d9b1dc2be','delivery.changed','service','forge-queue','afc8c977aa2d4576877f53c37c5b31f5','{"delivery_id": "92ab96e11d4c4399af571718ec10f4b3", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "queued"}',1800000000.0);
INSERT INTO "events" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e',3,'82ceaa5ae2c14f9e80977006c4a432ff','delivery.changed','binding','6764202ec8f842958c357a589ca39af1','afc8c977aa2d4576877f53c37c5b31f5','{"delivery_id": "92ab96e11d4c4399af571718ec10f4b3", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "dispatching", "native_turn_id": null}',1800000000.0);
INSERT INTO "events" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e',4,'dbb6551487a6456b9caf37f1dc436f09','delivery.changed','binding','6764202ec8f842958c357a589ca39af1','afc8c977aa2d4576877f53c37c5b31f5','{"delivery_id": "92ab96e11d4c4399af571718ec10f4b3", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "accepted", "native_turn_id": "turn-2"}',1800000000.0);
INSERT INTO "events" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e',5,'75461bace198478e9aafe6f29d4444b1','message.accepted','service','forge-queue','cda5f87d45d241af924446b5cdc242fb','{"text": "review the plan", "recipients": ["6764202ec8f842958c357a589ca39af1"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "6764202ec8f842958c357a589ca39af1", "title": "worker"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('49e7a87ad3cc4c07a0ee0ac49e06b07e',6,'a93f23381b8941058267d997f1088402','delivery.changed','service','forge-queue','cda5f87d45d241af924446b5cdc242fb','{"delivery_id": "77366eda02804a0fa3742d2da4aacd72", "binding_id": "6764202ec8f842958c357a589ca39af1", "state": "queued"}',1800003600.0);
CREATE TABLE messages (
  id TEXT PRIMARY KEY,
  conversation_id TEXT NOT NULL REFERENCES conversations (id),
  actor_kind TEXT NOT NULL CHECK (actor_kind IN ('user', 'binding', 'service')),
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
INSERT INTO "messages" VALUES('b12dd0904ed54a8abe66235ac78d6706','2c754f97c09145d08ea124c623ac0256','user','owner','owner-1','3681578703f7867681ae6146885883f7f5154c2867a6351ac31baf45f22203d5','the owner''s plan','["6764202ec8f842958c357a589ca39af1"]',NULL,1800000000.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('afc8c977aa2d4576877f53c37c5b31f5','49e7a87ad3cc4c07a0ee0ac49e06b07e','service','forge-queue','req-1','31f15f50c8ecf94d2c17c8286a64736a90983d9439f4fff80739309fb63db564','review the brief','["6764202ec8f842958c357a589ca39af1"]',NULL,1800000000.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('cda5f87d45d241af924446b5cdc242fb','49e7a87ad3cc4c07a0ee0ac49e06b07e','service','forge-queue','req-2','6891ced4d7443671820b792350854520167f43e5b50e919527d92893289de2cb','review the plan','["6764202ec8f842958c357a589ca39af1"]',NULL,1800003600.0,NULL,0,'queue');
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
INSERT INTO "schema_version" VALUES(17);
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
INSERT INTO "session_bindings" VALUES('6764202ec8f842958c357a589ca39af1','codex','thread-1','worker','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue"], "turn_state": true}',1,'2fb19284c6eec5806e09b3dd8df76e05a37c62c987dcae3b632da46b1c30207c',1,1800000000.0,1800000000.0,0,NULL,NULL,'unknown',NULL,NULL,0,NULL);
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
