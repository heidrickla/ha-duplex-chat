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
INSERT INTO "conversation_members" VALUES('8d3a6707935f4c969aece0c947c3f62a','user','owner','owner');
INSERT INTO "conversation_members" VALUES('8d3a6707935f4c969aece0c947c3f62a','binding','a44af39ca91140c38eeaefa1282e960c','session');
INSERT INTO "conversation_members" VALUES('67af5774dfb349c384b1e168d56bd777','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('67af5774dfb349c384b1e168d56bd777','binding','a44af39ca91140c38eeaefa1282e960c','session');
INSERT INTO "conversation_members" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6','binding','568c5f2a7c0846abb88cca765b673948','session');
INSERT INTO "conversation_members" VALUES('1950d2b3c4214ac887d494a29b779d66','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('1950d2b3c4214ac887d494a29b779d66','binding','ee21cbea133a4bc1a8a2f903ce9659f5','session');
INSERT INTO "conversation_members" VALUES('72b7e07d40e54d22b3c0c50033e8d44c','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('72b7e07d40e54d22b3c0c50033e8d44c','binding','a44af39ca91140c38eeaefa1282e960c','session');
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
INSERT INTO "conversations" VALUES('8d3a6707935f4c969aece0c947c3f62a','direct','worker','owner','user_directed','a44af39ca91140c38eeaefa1282e960c',0,1799992800.0,0,0);
INSERT INTO "conversations" VALUES('67af5774dfb349c384b1e168d56bd777','notices','Notices from forge-queue','forge-queue','user_directed','a44af39ca91140c38eeaefa1282e960c',0,1799992800.0,0,14);
INSERT INTO "conversations" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6','notices','Notices from forge-queue','forge-queue','user_directed','568c5f2a7c0846abb88cca765b673948',0,1799992800.0,0,5);
INSERT INTO "conversations" VALUES('1950d2b3c4214ac887d494a29b779d66','notices','Notices from forge-queue','forge-queue','user_directed','ee21cbea133a4bc1a8a2f903ce9659f5',0,1799992800.0,0,5);
INSERT INTO "conversations" VALUES('72b7e07d40e54d22b3c0c50033e8d44c','direct','worker','forge-queue','user_directed','a44af39ca91140c38eeaefa1282e960c',0,1799996400.0,0,0);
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
  updated_at REAL NOT NULL, wake_due_at REAL, rewakes INTEGER NOT NULL DEFAULT 0, rewake_wanted INTEGER NOT NULL DEFAULT 0, wakes_sent INTEGER NOT NULL DEFAULT 0, close_at REAL, reason TEXT, runtime_version TEXT, answer_by REAL,
  UNIQUE (message_id, binding_id)
);
INSERT INTO "deliveries" VALUES('bbf7f20599264b75934bb95dd75ee3e5','87a7d84a05054508b50b353da49dafb0','a44af39ca91140c38eeaefa1282e960c','failed',1,'turn-n3',1,1,1800007200.0,NULL,0,0,0,NULL,'the session read it and gave no answer for 3 hours (read 2027-01-15T06:00:00Z)',NULL,1800079200.0);
INSERT INTO "deliveries" VALUES('a67c9c156a0944a3a9543ed26949418c','e663a80c2bb64301938fbf026a29dcef','568c5f2a7c0846abb88cca765b673948','failed',1,'turn-n4',1,2,1800007200.0,NULL,0,0,0,NULL,'the owner retired the session',NULL,1800079200.0);
INSERT INTO "deliveries" VALUES('9494c302bd8a401caafd735ce06a1aae','dd3d1d260f75424ba926ecd590a266f3','ee21cbea133a4bc1a8a2f903ce9659f5','uncertain',1,'turn-n5',1,3,1799992800.0,NULL,0,0,0,NULL,'the session registered again before reading it',NULL,1800079200.0);
INSERT INTO "deliveries" VALUES('b780fcd587db4831a608bb7ba08ed3f5','7d615222ab0d44c8b8a4450af67aa188','a44af39ca91140c38eeaefa1282e960c','failed',1,'turn-n1',1,4,1800086400.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:00Z): it was read by the session and not answered',NULL,1800086400.0);
INSERT INTO "deliveries" VALUES('d02bb3fefbce4522a312f0f6ddd24bfb','ca6484e5442146ba8b44edc643fb82ed','a44af39ca91140c38eeaefa1282e960c','accepted',1,'turn-n2',1,5,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
INSERT INTO "deliveries" VALUES('ee20bf7b8f8847b387e41997fc70dc5f','94e48be0d14f40619714c6e3cfdcf375','a44af39ca91140c38eeaefa1282e960c','failed',0,NULL,1,6,1800086400.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T07:00:00Z): it was still queued, never handed to the session',NULL,1800082800.0);
INSERT INTO "deliveries" VALUES('8383b688db3042c6af133c6f580dc014','54957fbe7b5f4c9986fb4f70e6a1337f','a44af39ca91140c38eeaefa1282e960c','queued',0,NULL,1,7,1800084600.0,NULL,0,0,0,NULL,NULL,NULL,1800171000.0);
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
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',1,'40271cd29b404ce7b1adbe41fcd5e0b5','message.accepted','service','forge-queue','87a7d84a05054508b50b353da49dafb0','{"text": "[forge-queue status data] n3", "recipients": ["a44af39ca91140c38eeaefa1282e960c"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a44af39ca91140c38eeaefa1282e960c", "title": "worker"}], "sent_at": "2027-01-15T06:00:00Z"}',1799992800.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',2,'cae902b868da47379d542731b1ec3da3','delivery.changed','service','forge-queue','87a7d84a05054508b50b353da49dafb0','{"delivery_id": "bbf7f20599264b75934bb95dd75ee3e5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "queued"}',1799992800.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',3,'2253f8e464b14fb2be3f01cd44f1e724','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','87a7d84a05054508b50b353da49dafb0','{"delivery_id": "bbf7f20599264b75934bb95dd75ee3e5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "dispatching", "native_turn_id": null}',1799992800.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',4,'4115b6d5fa4b423d90d40921d79b54c6','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','87a7d84a05054508b50b353da49dafb0','{"delivery_id": "bbf7f20599264b75934bb95dd75ee3e5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "accepted", "native_turn_id": "turn-n3"}',1799992800.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',5,'f537637748fc4341a02f2c5be53aa7db','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','87a7d84a05054508b50b353da49dafb0','{"delivery_id": "bbf7f20599264b75934bb95dd75ee3e5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "consumed", "native_turn_id": "turn-n3"}',1799992800.0);
INSERT INTO "events" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6',1,'2b83ad63765a43d7b7a0e86929ed31ae','message.accepted','service','forge-queue','e663a80c2bb64301938fbf026a29dcef','{"text": "[forge-queue status data] n4", "recipients": ["568c5f2a7c0846abb88cca765b673948"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "568c5f2a7c0846abb88cca765b673948", "title": "retiree"}], "sent_at": "2027-01-15T06:00:00Z"}',1799992800.0);
INSERT INTO "events" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6',2,'f7a3b95a4534469691aa4e249de41bc3','delivery.changed','service','forge-queue','e663a80c2bb64301938fbf026a29dcef','{"delivery_id": "a67c9c156a0944a3a9543ed26949418c", "binding_id": "568c5f2a7c0846abb88cca765b673948", "state": "queued"}',1799992800.0);
INSERT INTO "events" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6',3,'81f72ee1011e4bb8a69a4702128ec030','delivery.changed','binding','568c5f2a7c0846abb88cca765b673948','e663a80c2bb64301938fbf026a29dcef','{"delivery_id": "a67c9c156a0944a3a9543ed26949418c", "binding_id": "568c5f2a7c0846abb88cca765b673948", "state": "dispatching", "native_turn_id": null}',1799992800.0);
INSERT INTO "events" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6',4,'9f33d830afa04f178ef2f58c04e378ff','delivery.changed','binding','568c5f2a7c0846abb88cca765b673948','e663a80c2bb64301938fbf026a29dcef','{"delivery_id": "a67c9c156a0944a3a9543ed26949418c", "binding_id": "568c5f2a7c0846abb88cca765b673948", "state": "accepted", "native_turn_id": "turn-n4"}',1799992800.0);
INSERT INTO "events" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6',5,'fd088cb8de99420daa646eec63927678','delivery.changed','binding','568c5f2a7c0846abb88cca765b673948','e663a80c2bb64301938fbf026a29dcef','{"delivery_id": "a67c9c156a0944a3a9543ed26949418c", "binding_id": "568c5f2a7c0846abb88cca765b673948", "state": "consumed", "native_turn_id": "turn-n4"}',1799992800.0);
INSERT INTO "events" VALUES('1950d2b3c4214ac887d494a29b779d66',1,'49995314a97045c88f6fcecffa301e59','message.accepted','service','forge-queue','dd3d1d260f75424ba926ecd590a266f3','{"text": "[forge-queue status data] n5", "recipients": ["ee21cbea133a4bc1a8a2f903ce9659f5"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "ee21cbea133a4bc1a8a2f903ce9659f5", "title": "rereg"}], "sent_at": "2027-01-15T06:00:00Z"}',1799992800.0);
INSERT INTO "events" VALUES('1950d2b3c4214ac887d494a29b779d66',2,'49d3cffb358c47268a1f0ea6cdda75d0','delivery.changed','service','forge-queue','dd3d1d260f75424ba926ecd590a266f3','{"delivery_id": "9494c302bd8a401caafd735ce06a1aae", "binding_id": "ee21cbea133a4bc1a8a2f903ce9659f5", "state": "queued"}',1799992800.0);
INSERT INTO "events" VALUES('1950d2b3c4214ac887d494a29b779d66',3,'2a033c06dc47428c89375875a1084716','delivery.changed','binding','ee21cbea133a4bc1a8a2f903ce9659f5','dd3d1d260f75424ba926ecd590a266f3','{"delivery_id": "9494c302bd8a401caafd735ce06a1aae", "binding_id": "ee21cbea133a4bc1a8a2f903ce9659f5", "state": "dispatching", "native_turn_id": null}',1799992800.0);
INSERT INTO "events" VALUES('1950d2b3c4214ac887d494a29b779d66',4,'79b3e7f40a28407999c919548212075c','delivery.changed','binding','ee21cbea133a4bc1a8a2f903ce9659f5','dd3d1d260f75424ba926ecd590a266f3','{"delivery_id": "9494c302bd8a401caafd735ce06a1aae", "binding_id": "ee21cbea133a4bc1a8a2f903ce9659f5", "state": "accepted", "native_turn_id": "turn-n5"}',1799992800.0);
INSERT INTO "events" VALUES('1950d2b3c4214ac887d494a29b779d66',5,'0bf380376db14d4a82226225e9ee8881','delivery.changed','binding','ee21cbea133a4bc1a8a2f903ce9659f5','dd3d1d260f75424ba926ecd590a266f3','{"delivery_id": "9494c302bd8a401caafd735ce06a1aae", "binding_id": "ee21cbea133a4bc1a8a2f903ce9659f5", "state": "uncertain", "native_turn_id": "turn-n5", "reason": "the session registered again before reading it"}',1799992800.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',6,'69b12cedcca54c2abdf68d6752736ab3','message.accepted','service','forge-queue','7d615222ab0d44c8b8a4450af67aa188','{"text": "[forge-queue status data] n1", "recipients": ["a44af39ca91140c38eeaefa1282e960c"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a44af39ca91140c38eeaefa1282e960c", "title": "worker"}], "sent_at": "2027-01-15T08:00:00Z"}',1800000000.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',7,'4b359cd9dd184b35b3e7893bfdf3bbea','delivery.changed','service','forge-queue','7d615222ab0d44c8b8a4450af67aa188','{"delivery_id": "b780fcd587db4831a608bb7ba08ed3f5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "queued"}',1800000000.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',8,'c6e38ba314814457b7f593e4f9b35263','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','7d615222ab0d44c8b8a4450af67aa188','{"delivery_id": "b780fcd587db4831a608bb7ba08ed3f5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "dispatching", "native_turn_id": null}',1800000000.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',9,'bd1b2f3ac5b0473ab86973150ddc315c','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','7d615222ab0d44c8b8a4450af67aa188','{"delivery_id": "b780fcd587db4831a608bb7ba08ed3f5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "accepted", "native_turn_id": "turn-n1"}',1800000000.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',10,'64f1a47719dc4d2585c0b33677904fc8','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','7d615222ab0d44c8b8a4450af67aa188','{"delivery_id": "b780fcd587db4831a608bb7ba08ed3f5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "consumed", "native_turn_id": "turn-n1"}',1800000000.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',11,'077a355f142541b08e20257736a85ed6','message.accepted','service','forge-queue','ca6484e5442146ba8b44edc643fb82ed','{"text": "[forge-queue status data] n2", "recipients": ["a44af39ca91140c38eeaefa1282e960c"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a44af39ca91140c38eeaefa1282e960c", "title": "worker"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',12,'69d31154bab44f0cad98d1f129b69eff','delivery.changed','service','forge-queue','ca6484e5442146ba8b44edc643fb82ed','{"delivery_id": "d02bb3fefbce4522a312f0f6ddd24bfb", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',13,'58e9fd73eae84a929deffd567c888571','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','ca6484e5442146ba8b44edc643fb82ed','{"delivery_id": "d02bb3fefbce4522a312f0f6ddd24bfb", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "dispatching", "native_turn_id": null}',1800003600.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',14,'6b731305a6ad4b93863e4256f9581691','delivery.changed','binding','a44af39ca91140c38eeaefa1282e960c','ca6484e5442146ba8b44edc643fb82ed','{"delivery_id": "d02bb3fefbce4522a312f0f6ddd24bfb", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "accepted", "native_turn_id": "turn-n2"}',1800003600.0);
INSERT INTO "events" VALUES('dbb91bd8c5c7424b94eb131131c2c5a6',6,'95f9eb1bad16412eb97e31f4a22d259a','delivery.changed','user','owner','e663a80c2bb64301938fbf026a29dcef','{"delivery_id": "a67c9c156a0944a3a9543ed26949418c", "binding_id": "568c5f2a7c0846abb88cca765b673948", "state": "failed", "native_turn_id": "turn-n4", "reason": "the owner retired the session"}',1800007200.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',15,'bd5f4e9e127d4704a7d63c6a1f79c26f','delivery.changed','binding','broker','87a7d84a05054508b50b353da49dafb0','{"delivery_id": "bbf7f20599264b75934bb95dd75ee3e5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "failed", "native_turn_id": "turn-n3", "reason": "the session read it and gave no answer for 3 hours (read 2027-01-15T06:00:00Z)"}',1800007200.0);
INSERT INTO "events" VALUES('72b7e07d40e54d22b3c0c50033e8d44c',1,'f7b2aadfeb73479d95a11ef10d4caba9','message.accepted','service','forge-queue','94e48be0d14f40619714c6e3cfdcf375','{"text": "review the plan", "recipients": ["a44af39ca91140c38eeaefa1282e960c"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a44af39ca91140c38eeaefa1282e960c", "title": "worker"}], "sent_at": "2027-01-15T07:00:00Z"}',1799996400.0);
INSERT INTO "events" VALUES('72b7e07d40e54d22b3c0c50033e8d44c',2,'0a7443296c914e7d88d0620b08d47e75','delivery.changed','service','forge-queue','94e48be0d14f40619714c6e3cfdcf375','{"delivery_id": "ee20bf7b8f8847b387e41997fc70dc5f", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "queued"}',1799996400.0);
INSERT INTO "events" VALUES('72b7e07d40e54d22b3c0c50033e8d44c',3,'057c8ff8e9d84e8fb111cfc0ebb1948a','message.accepted','service','forge-queue','54957fbe7b5f4c9986fb4f70e6a1337f','{"text": "review the brief", "recipients": ["a44af39ca91140c38eeaefa1282e960c"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a44af39ca91140c38eeaefa1282e960c", "title": "worker"}], "sent_at": "2027-01-16T07:30:00Z"}',1800084600.0);
INSERT INTO "events" VALUES('72b7e07d40e54d22b3c0c50033e8d44c',4,'68434a4702334c759762d50a6be95e54','delivery.changed','service','forge-queue','54957fbe7b5f4c9986fb4f70e6a1337f','{"delivery_id": "8383b688db3042c6af133c6f580dc014", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "queued"}',1800084600.0);
INSERT INTO "events" VALUES('67af5774dfb349c384b1e168d56bd777',16,'0eb74523caef4a629439698bb308d8f5','delivery.changed','binding','broker','7d615222ab0d44c8b8a4450af67aa188','{"delivery_id": "b780fcd587db4831a608bb7ba08ed3f5", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "failed", "native_turn_id": "turn-n1", "reason": "no answer by its deadline (2027-01-16T08:00:00Z): it was read by the session and not answered"}',1800086400.0);
INSERT INTO "events" VALUES('72b7e07d40e54d22b3c0c50033e8d44c',5,'e761e92626f24dae98558639091e0b0e','delivery.changed','binding','broker','94e48be0d14f40619714c6e3cfdcf375','{"delivery_id": "ee20bf7b8f8847b387e41997fc70dc5f", "binding_id": "a44af39ca91140c38eeaefa1282e960c", "state": "failed", "native_turn_id": null, "reason": "no answer by its deadline (2027-01-16T07:00:00Z): it was still queued, never handed to the session"}',1800086400.0);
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
INSERT INTO "messages" VALUES('87a7d84a05054508b50b353da49dafb0','67af5774dfb349c384b1e168d56bd777','service','forge-queue','n3','e2159942089df8b1f513aca6c1f3ee38ad5afd8ff5a2a11d1df66128bc80feb2','[forge-queue status data] n3','["a44af39ca91140c38eeaefa1282e960c"]',NULL,1799992800.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('e663a80c2bb64301938fbf026a29dcef','dbb91bd8c5c7424b94eb131131c2c5a6','service','forge-queue','n4','fc9edd4ad8266bbe8957bd3af734e2b7533bab9cfb6479f3fe7b2714e17f645e','[forge-queue status data] n4','["568c5f2a7c0846abb88cca765b673948"]',NULL,1799992800.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('dd3d1d260f75424ba926ecd590a266f3','1950d2b3c4214ac887d494a29b779d66','service','forge-queue','n5','769d622fc801c1b3311b40f050a3513c89fe7c69639c4faa545a7247157665d7','[forge-queue status data] n5','["ee21cbea133a4bc1a8a2f903ce9659f5"]',NULL,1799992800.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('7d615222ab0d44c8b8a4450af67aa188','67af5774dfb349c384b1e168d56bd777','service','forge-queue','n1','34b7bfb32085705aa75b04a1ce3ca1e0f1f054c2b14c69f0c7e6dc738a8e5480','[forge-queue status data] n1','["a44af39ca91140c38eeaefa1282e960c"]',NULL,1800000000.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('ca6484e5442146ba8b44edc643fb82ed','67af5774dfb349c384b1e168d56bd777','service','forge-queue','n2','f2f1f1774efd2d344733eb96db82a3c356d7a2d4269be1f91580f573477c5f18','[forge-queue status data] n2','["a44af39ca91140c38eeaefa1282e960c"]',NULL,1800003600.0,NULL,0,'auto');
INSERT INTO "messages" VALUES('94e48be0d14f40619714c6e3cfdcf375','72b7e07d40e54d22b3c0c50033e8d44c','service','forge-queue','req-0','c8cd802359e940e71abea0c60a2690dd5f0b7258bd69f631404b641c99dd65c7','review the plan','["a44af39ca91140c38eeaefa1282e960c"]',NULL,1799996400.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('54957fbe7b5f4c9986fb4f70e6a1337f','72b7e07d40e54d22b3c0c50033e8d44c','service','forge-queue','req-1','5dcc2cbc86bb64aec39e006f582c9cda23d2d062c4c72378728ecaa6f040d106','review the brief','["a44af39ca91140c38eeaefa1282e960c"]',NULL,1800084600.0,NULL,0,'queue');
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
INSERT INTO "schema_version" VALUES(18);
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
INSERT INTO "session_bindings" VALUES('a44af39ca91140c38eeaefa1282e960c','codex','thread-worker','worker','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue"], "turn_state": true}',1,'ce31613f8975cbe3f3bbe342dffad6c7dcec884fe359893fb432a3f17cced382',1,1799992800.0,1799992800.0,0,NULL,NULL,'unknown',NULL,NULL,0,NULL);
INSERT INTO "session_bindings" VALUES('568c5f2a7c0846abb88cca765b673948','codex','thread-retiree','retiree','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue"], "turn_state": true}',1,'37d3c48d6238ed44e756eaed06c56ab2464aff9c3b03c0537378e34839583b01',0,1799992800.0,1799992800.0,0,NULL,NULL,'unknown',NULL,NULL,0,NULL);
INSERT INTO "session_bindings" VALUES('ee21cbea133a4bc1a8a2f903ce9659f5','codex','thread-rereg','rereg','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue"], "turn_state": true}',2,'2590a3d852ea7fa01196d3f24c155709d2b05633eb404621ef9d78738d09f397',1,1799992800.0,1799992800.0,0,NULL,NULL,'unknown',NULL,NULL,0,NULL);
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
CREATE INDEX deliveries_by_answer ON deliveries (answer_by) WHERE answer_by IS NOT NULL
;
DELETE FROM "sqlite_sequence";
COMMIT;
