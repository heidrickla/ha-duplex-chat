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
INSERT INTO "conversation_members" VALUES('1f2a0ea78a7341af9300a646d3212f77','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('1f2a0ea78a7341af9300a646d3212f77','binding','a4882ab4884942c0bd9e2a3ed123c518','session');
INSERT INTO "conversation_members" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888','binding','22634faa894f4418af45f0fdbb421caa','session');
INSERT INTO "conversation_members" VALUES('bc245f04a3ad4077ad25bb5e70237978','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('bc245f04a3ad4077ad25bb5e70237978','binding','b2edf046d84f4a758850c647ce8cc445','session');
INSERT INTO "conversation_members" VALUES('bd3ac4ef84ee442d853bf067138be351','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('bd3ac4ef84ee442d853bf067138be351','binding','09670cce4dde4d5a8c3a36ec04cb4af4','session');
INSERT INTO "conversation_members" VALUES('b853ba0597184bdfa1c9a231e988af22','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('b853ba0597184bdfa1c9a231e988af22','binding','1d5481e367ec42b3b1b3488bf4ed1f2d','session');
INSERT INTO "conversation_members" VALUES('c48f6e1059e141b0b86fb0c08b290e76','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('c48f6e1059e141b0b86fb0c08b290e76','binding','c4ca66ddda104ea79f5c8f2f72ce4f98','session');
INSERT INTO "conversation_members" VALUES('8fd13ded279e417ab95627b457009bbf','service','forge-queue','owner');
INSERT INTO "conversation_members" VALUES('8fd13ded279e417ab95627b457009bbf','binding','1296f906e8d044d7810006e2061b36a6','session');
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
INSERT INTO "conversations" VALUES('1f2a0ea78a7341af9300a646d3212f77','direct','stuck','forge-queue','user_directed','a4882ab4884942c0bd9e2a3ed123c518',0,1800000007.0,0,0);
INSERT INTO "conversations" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888','direct','two','forge-queue','user_directed','22634faa894f4418af45f0fdbb421caa',0,1800000010.0,0,0);
INSERT INTO "conversations" VALUES('bc245f04a3ad4077ad25bb5e70237978','direct','dispatching','forge-queue','user_directed','b2edf046d84f4a758850c647ce8cc445',0,1800000015.0,0,0);
INSERT INTO "conversations" VALUES('bd3ac4ef84ee442d853bf067138be351','direct','ownread','forge-queue','user_directed','09670cce4dde4d5a8c3a36ec04cb4af4',0,1800000017.0,0,0);
INSERT INTO "conversations" VALUES('b853ba0597184bdfa1c9a231e988af22','direct','joined','forge-queue','user_directed','1d5481e367ec42b3b1b3488bf4ed1f2d',0,1800000023.0,0,0);
INSERT INTO "conversations" VALUES('c48f6e1059e141b0b86fb0c08b290e76','direct','reader','forge-queue','user_directed','c4ca66ddda104ea79f5c8f2f72ce4f98',0,1800000025.0,0,0);
INSERT INTO "conversations" VALUES('8fd13ded279e417ab95627b457009bbf','direct','owner','forge-queue','user_directed','1296f906e8d044d7810006e2061b36a6',0,1800003600.0,0,0);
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
INSERT INTO "deliveries" VALUES('b20c46719d0840808cc4534641dbe22b','6f2fda4f579745ec88c5b58d5ee6a7ba','a4882ab4884942c0bd9e2a3ed123c518','uncertain',1,'turn-s1',1,1,1800087000.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:07Z): it was with the session, unread or in a turn that did not end',NULL,1800086407.0);
INSERT INTO "deliveries" VALUES('2949c5c97200473797ad5a33710c0012','0dd317f3e99c40629493ec4b04e100c4','22634faa894f4418af45f0fdbb421caa','failed',1,'turn-t1',1,2,1800087000.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:10Z): it was read by the session and not answered',NULL,1800086410.0);
INSERT INTO "deliveries" VALUES('2a8d332cae0b4205b375ed67ad642279','4b44f0d9b94b4424a28bd04a290084f3','b2edf046d84f4a758850c647ce8cc445','uncertain',1,NULL,1,3,1800087000.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:15Z): it was being handed to the session',NULL,1800086415.0);
INSERT INTO "deliveries" VALUES('88654e82f36046e5803aef21dc9fdecb','7ce12579c278461f9b6ee0b086d4d634','09670cce4dde4d5a8c3a36ec04cb4af4','failed',1,'turn-o1',1,4,1800087000.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:17Z): it was read by the session and not answered',NULL,1800086417.0);
INSERT INTO "deliveries" VALUES('68a91742637440a9b092f1bfbde6bcf0','d9bed3b361714179bf0304cccb962178','1d5481e367ec42b3b1b3488bf4ed1f2d','uncertain',1,'turn-j1',1,5,1800087000.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:23Z): it was with the session, unread or in a turn that did not end',NULL,1800086423.0);
INSERT INTO "deliveries" VALUES('2555c25133494702a7bf58bff5dbf2be','67b0f7b319e044afb30e99a875813a31','c4ca66ddda104ea79f5c8f2f72ce4f98','failed',1,'turn-d',1,6,1800087000.0,NULL,0,0,0,NULL,'no answer by its deadline (2027-01-16T08:00:25Z): it was read by the session and not answered',NULL,1800086425.0);
INSERT INTO "deliveries" VALUES('99faf4bfabb1426ab073d811d02cf3e5','32a81052fd4c42e5a498d38b9cbc2c44','22634faa894f4418af45f0fdbb421caa','accepted',1,'turn-t2',1,7,1800001802.0,NULL,0,0,0,NULL,NULL,NULL,1800088200.0);
INSERT INTO "deliveries" VALUES('2010a371bc3f4d50b4da6f989d76ab21','04b185c294ad4616a13c31070d84adf8','a4882ab4884942c0bd9e2a3ed123c518','queued',0,NULL,1,8,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
INSERT INTO "deliveries" VALUES('2f2eded06e564e5099151136f2761c05','5f1d813311284e7fbe5eb90bd8bf3431','22634faa894f4418af45f0fdbb421caa','queued',0,NULL,1,9,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
INSERT INTO "deliveries" VALUES('9aa821bc6de54e80b39b77c078ab217a','63f3ba88408046fcbc6d32582e4e50c1','b2edf046d84f4a758850c647ce8cc445','queued',0,NULL,1,10,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
INSERT INTO "deliveries" VALUES('52200d4b87a546868a12d2a9f3f6d4c6','aaac3425ab6e464091e63dcce1ff1a60','09670cce4dde4d5a8c3a36ec04cb4af4','queued',0,NULL,1,11,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
INSERT INTO "deliveries" VALUES('67eafeae1afe44998ce86b6cd95cb293','f9a184fd771a4bfdb3c7cf7b3991fdd1','1296f906e8d044d7810006e2061b36a6','queued',0,NULL,1,12,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
INSERT INTO "deliveries" VALUES('bc958b44ccf743498af1be9bf1814386','0d615e2265f849d59c70ecf4b9d6d308','1d5481e367ec42b3b1b3488bf4ed1f2d','queued',0,NULL,1,13,1800003600.0,NULL,0,0,0,NULL,NULL,NULL,1800090000.0);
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
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',1,'641969bca9d6479aadcec2c253518cbc','message.accepted','service','forge-queue','6f2fda4f579745ec88c5b58d5ee6a7ba','{"text": "review s1", "recipients": ["a4882ab4884942c0bd9e2a3ed123c518"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a4882ab4884942c0bd9e2a3ed123c518", "title": "stuck"}], "sent_at": "2027-01-15T08:00:07Z"}',1800000007.0);
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',2,'259a83796584427cb66e060989993b67','delivery.changed','service','forge-queue','6f2fda4f579745ec88c5b58d5ee6a7ba','{"delivery_id": "b20c46719d0840808cc4534641dbe22b", "binding_id": "a4882ab4884942c0bd9e2a3ed123c518", "state": "queued"}',1800000007.0);
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',3,'72032357b9654855815b9c05bd0a8fec','delivery.changed','binding','a4882ab4884942c0bd9e2a3ed123c518','6f2fda4f579745ec88c5b58d5ee6a7ba','{"delivery_id": "b20c46719d0840808cc4534641dbe22b", "binding_id": "a4882ab4884942c0bd9e2a3ed123c518", "state": "dispatching", "native_turn_id": null}',1800000008.0);
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',4,'6d581efbebdc4c26885ead1b81910ebd','delivery.changed','binding','a4882ab4884942c0bd9e2a3ed123c518','6f2fda4f579745ec88c5b58d5ee6a7ba','{"delivery_id": "b20c46719d0840808cc4534641dbe22b", "binding_id": "a4882ab4884942c0bd9e2a3ed123c518", "state": "accepted", "native_turn_id": "turn-s1"}',1800000009.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',1,'fde608541fc24d87843678d3538d2ff9','message.accepted','service','forge-queue','0dd317f3e99c40629493ec4b04e100c4','{"text": "review t1", "recipients": ["22634faa894f4418af45f0fdbb421caa"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "22634faa894f4418af45f0fdbb421caa", "title": "two"}], "sent_at": "2027-01-15T08:00:10Z"}',1800000010.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',2,'c5e0df0b87f041579c2a38dad42f1585','delivery.changed','service','forge-queue','0dd317f3e99c40629493ec4b04e100c4','{"delivery_id": "2949c5c97200473797ad5a33710c0012", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "queued"}',1800000010.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',3,'1235946598314e65bd7555510b63fa34','delivery.changed','binding','22634faa894f4418af45f0fdbb421caa','0dd317f3e99c40629493ec4b04e100c4','{"delivery_id": "2949c5c97200473797ad5a33710c0012", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "dispatching", "native_turn_id": null}',1800000011.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',4,'a91bd3780e96480db05a0706ed904f04','delivery.changed','binding','22634faa894f4418af45f0fdbb421caa','0dd317f3e99c40629493ec4b04e100c4','{"delivery_id": "2949c5c97200473797ad5a33710c0012", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "accepted", "native_turn_id": "turn-t1"}',1800000012.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',5,'fef6f4a035a74a8b95a3453b734c8b24','delivery.changed','binding','22634faa894f4418af45f0fdbb421caa','0dd317f3e99c40629493ec4b04e100c4','{"delivery_id": "2949c5c97200473797ad5a33710c0012", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "consumed", "native_turn_id": "turn-t1"}',1800000013.0);
INSERT INTO "events" VALUES('bc245f04a3ad4077ad25bb5e70237978',1,'f05bb08195b54f5f8bd3bc596937467d','message.accepted','service','forge-queue','4b44f0d9b94b4424a28bd04a290084f3','{"text": "review p1", "recipients": ["b2edf046d84f4a758850c647ce8cc445"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "b2edf046d84f4a758850c647ce8cc445", "title": "dispatching"}], "sent_at": "2027-01-15T08:00:15Z"}',1800000015.0);
INSERT INTO "events" VALUES('bc245f04a3ad4077ad25bb5e70237978',2,'dcf3cdaef32e43cf9f616c87dc714f8f','delivery.changed','service','forge-queue','4b44f0d9b94b4424a28bd04a290084f3','{"delivery_id": "2a8d332cae0b4205b375ed67ad642279", "binding_id": "b2edf046d84f4a758850c647ce8cc445", "state": "queued"}',1800000015.0);
INSERT INTO "events" VALUES('bc245f04a3ad4077ad25bb5e70237978',3,'af9ec34b8eb94cf0add947a40e993229','delivery.changed','binding','b2edf046d84f4a758850c647ce8cc445','4b44f0d9b94b4424a28bd04a290084f3','{"delivery_id": "2a8d332cae0b4205b375ed67ad642279", "binding_id": "b2edf046d84f4a758850c647ce8cc445", "state": "dispatching", "native_turn_id": null}',1800000016.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',1,'0fecabceb9ca4c5e87e754ff073b3172','message.accepted','service','forge-queue','7ce12579c278461f9b6ee0b086d4d634','{"text": "review o1", "recipients": ["09670cce4dde4d5a8c3a36ec04cb4af4"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "09670cce4dde4d5a8c3a36ec04cb4af4", "title": "ownread"}], "sent_at": "2027-01-15T08:00:17Z"}',1800000017.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',2,'24d0343a71d64ea9b8318da7d451c75d','delivery.changed','service','forge-queue','7ce12579c278461f9b6ee0b086d4d634','{"delivery_id": "88654e82f36046e5803aef21dc9fdecb", "binding_id": "09670cce4dde4d5a8c3a36ec04cb4af4", "state": "queued"}',1800000017.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',3,'0d31dab19feb4ebe86e1467026811af6','delivery.changed','binding','09670cce4dde4d5a8c3a36ec04cb4af4','7ce12579c278461f9b6ee0b086d4d634','{"delivery_id": "88654e82f36046e5803aef21dc9fdecb", "binding_id": "09670cce4dde4d5a8c3a36ec04cb4af4", "state": "dispatching", "native_turn_id": null}',1800000018.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',4,'b80edfd16e7444edb82fb362a6650e96','delivery.changed','binding','09670cce4dde4d5a8c3a36ec04cb4af4','7ce12579c278461f9b6ee0b086d4d634','{"delivery_id": "88654e82f36046e5803aef21dc9fdecb", "binding_id": "09670cce4dde4d5a8c3a36ec04cb4af4", "state": "accepted", "native_turn_id": "turn-o1"}',1800000019.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',5,'32f9ccaf65de429e8c4071baec1786c2','delivery.changed','binding','09670cce4dde4d5a8c3a36ec04cb4af4','7ce12579c278461f9b6ee0b086d4d634','{"delivery_id": "88654e82f36046e5803aef21dc9fdecb", "binding_id": "09670cce4dde4d5a8c3a36ec04cb4af4", "state": "consumed", "native_turn_id": "turn-o1"}',1800000020.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',1,'b1747289e45e485581f3bca588618405','message.accepted','service','forge-queue','d9bed3b361714179bf0304cccb962178','{"text": "review j1", "recipients": ["1d5481e367ec42b3b1b3488bf4ed1f2d"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "title": "joined"}], "sent_at": "2027-01-15T08:00:23Z"}',1800000023.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',2,'7de30275531e4217befb713198231f69','delivery.changed','service','forge-queue','d9bed3b361714179bf0304cccb962178','{"delivery_id": "68a91742637440a9b092f1bfbde6bcf0", "binding_id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "state": "queued"}',1800000023.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',3,'d6d0598dcdbe4b0e9656b877d113f453','delivery.changed','binding','1d5481e367ec42b3b1b3488bf4ed1f2d','d9bed3b361714179bf0304cccb962178','{"delivery_id": "68a91742637440a9b092f1bfbde6bcf0", "binding_id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "state": "dispatching", "native_turn_id": null}',1800000024.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',4,'e2e68f956399482f95d170332d8a12a8','delivery.changed','binding','1d5481e367ec42b3b1b3488bf4ed1f2d','d9bed3b361714179bf0304cccb962178','{"delivery_id": "68a91742637440a9b092f1bfbde6bcf0", "binding_id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "state": "accepted", "native_turn_id": "turn-j1"}',1800000025.0);
INSERT INTO "events" VALUES('c48f6e1059e141b0b86fb0c08b290e76',1,'677a7aaa34264fe2bb160acf2f99897b','message.accepted','service','forge-queue','67b0f7b319e044afb30e99a875813a31','{"text": "review d", "recipients": ["c4ca66ddda104ea79f5c8f2f72ce4f98"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "c4ca66ddda104ea79f5c8f2f72ce4f98", "title": "reader"}], "sent_at": "2027-01-15T08:00:25Z"}',1800000025.0);
INSERT INTO "events" VALUES('c48f6e1059e141b0b86fb0c08b290e76',2,'c5855371035b4db4b5e32b988aac874a','delivery.changed','service','forge-queue','67b0f7b319e044afb30e99a875813a31','{"delivery_id": "2555c25133494702a7bf58bff5dbf2be", "binding_id": "c4ca66ddda104ea79f5c8f2f72ce4f98", "state": "queued"}',1800000025.0);
INSERT INTO "events" VALUES('c48f6e1059e141b0b86fb0c08b290e76',3,'fc1ceff2957f418d8e5b2d259b409769','delivery.changed','binding','c4ca66ddda104ea79f5c8f2f72ce4f98','67b0f7b319e044afb30e99a875813a31','{"delivery_id": "2555c25133494702a7bf58bff5dbf2be", "binding_id": "c4ca66ddda104ea79f5c8f2f72ce4f98", "state": "dispatching", "native_turn_id": null}',1800000026.0);
INSERT INTO "events" VALUES('c48f6e1059e141b0b86fb0c08b290e76',4,'cb132516a47a49059add7f686e79765f','delivery.changed','binding','c4ca66ddda104ea79f5c8f2f72ce4f98','67b0f7b319e044afb30e99a875813a31','{"delivery_id": "2555c25133494702a7bf58bff5dbf2be", "binding_id": "c4ca66ddda104ea79f5c8f2f72ce4f98", "state": "accepted", "native_turn_id": "turn-d"}',1800000027.0);
INSERT INTO "events" VALUES('c48f6e1059e141b0b86fb0c08b290e76',5,'4d548dfcff1f4e88aa22a0d8e73ed000','delivery.changed','binding','c4ca66ddda104ea79f5c8f2f72ce4f98','67b0f7b319e044afb30e99a875813a31','{"delivery_id": "2555c25133494702a7bf58bff5dbf2be", "binding_id": "c4ca66ddda104ea79f5c8f2f72ce4f98", "state": "consumed", "native_turn_id": "turn-d"}',1800000028.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',6,'711efb68c61d4b73afe4f5ca24d6f874','message.accepted','service','forge-queue','32a81052fd4c42e5a498d38b9cbc2c44','{"text": "review t2", "recipients": ["22634faa894f4418af45f0fdbb421caa"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "22634faa894f4418af45f0fdbb421caa", "title": "two"}], "sent_at": "2027-01-15T08:30:00Z"}',1800001800.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',7,'898c21588eb74d709ac625f08ba70ed0','delivery.changed','service','forge-queue','32a81052fd4c42e5a498d38b9cbc2c44','{"delivery_id": "99faf4bfabb1426ab073d811d02cf3e5", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "queued"}',1800001800.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',8,'35e6e7a8378d44a5991d02f7d001a0d4','delivery.changed','binding','22634faa894f4418af45f0fdbb421caa','32a81052fd4c42e5a498d38b9cbc2c44','{"delivery_id": "99faf4bfabb1426ab073d811d02cf3e5", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "dispatching", "native_turn_id": null}',1800001801.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',9,'4a6f2836ec16483caf300ed1bf3888ab','delivery.changed','binding','22634faa894f4418af45f0fdbb421caa','32a81052fd4c42e5a498d38b9cbc2c44','{"delivery_id": "99faf4bfabb1426ab073d811d02cf3e5", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "accepted", "native_turn_id": "turn-t2"}',1800001802.0);
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',5,'178c66a660c3434db18ff2ff63287bda','message.accepted','service','forge-queue','04b185c294ad4616a13c31070d84adf8','{"text": "review s2", "recipients": ["a4882ab4884942c0bd9e2a3ed123c518"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "a4882ab4884942c0bd9e2a3ed123c518", "title": "stuck"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',6,'62b80103cb054d688882e5048dad9d97','delivery.changed','service','forge-queue','04b185c294ad4616a13c31070d84adf8','{"delivery_id": "2010a371bc3f4d50b4da6f989d76ab21", "binding_id": "a4882ab4884942c0bd9e2a3ed123c518", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',10,'9df30d98818546999d635229b380878a','message.accepted','service','forge-queue','5f1d813311284e7fbe5eb90bd8bf3431','{"text": "review t3", "recipients": ["22634faa894f4418af45f0fdbb421caa"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "22634faa894f4418af45f0fdbb421caa", "title": "two"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',11,'b89be1bce3e941b7aa769fa456b4b3e0','delivery.changed','service','forge-queue','5f1d813311284e7fbe5eb90bd8bf3431','{"delivery_id": "2f2eded06e564e5099151136f2761c05", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('bc245f04a3ad4077ad25bb5e70237978',4,'ecc4198137f043acb89dd540045553bb','message.accepted','service','forge-queue','63f3ba88408046fcbc6d32582e4e50c1','{"text": "review p2", "recipients": ["b2edf046d84f4a758850c647ce8cc445"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "b2edf046d84f4a758850c647ce8cc445", "title": "dispatching"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('bc245f04a3ad4077ad25bb5e70237978',5,'29f9729a54074cec9b913af0ae9d2a8e','delivery.changed','service','forge-queue','63f3ba88408046fcbc6d32582e4e50c1','{"delivery_id": "9aa821bc6de54e80b39b77c078ab217a", "binding_id": "b2edf046d84f4a758850c647ce8cc445", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',6,'37e4184bc66f402a98dad5f4a9f7529d','message.accepted','service','forge-queue','aaac3425ab6e464091e63dcce1ff1a60','{"text": "review o2", "recipients": ["09670cce4dde4d5a8c3a36ec04cb4af4"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "09670cce4dde4d5a8c3a36ec04cb4af4", "title": "ownread"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',7,'8bb80a6de5ee4e2bb1f00b0e7e77de18','delivery.changed','service','forge-queue','aaac3425ab6e464091e63dcce1ff1a60','{"delivery_id": "52200d4b87a546868a12d2a9f3f6d4c6", "binding_id": "09670cce4dde4d5a8c3a36ec04cb4af4", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('8fd13ded279e417ab95627b457009bbf',1,'ba78cb6a50574b6e8a962aa86cde86fd','message.accepted','service','forge-queue','f9a184fd771a4bfdb3c7cf7b3991fdd1','{"text": "review c", "recipients": ["1296f906e8d044d7810006e2061b36a6"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "1296f906e8d044d7810006e2061b36a6", "title": "owner"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('8fd13ded279e417ab95627b457009bbf',2,'6260cf575da94a9fa68187c144867509','delivery.changed','service','forge-queue','f9a184fd771a4bfdb3c7cf7b3991fdd1','{"delivery_id": "67eafeae1afe44998ce86b6cd95cb293", "binding_id": "1296f906e8d044d7810006e2061b36a6", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',5,'94f357a42c334224b7aebef893b26046','message.accepted','service','forge-queue','0d615e2265f849d59c70ecf4b9d6d308','{"text": "review j2", "recipients": ["1d5481e367ec42b3b1b3488bf4ed1f2d"], "parent_id": null, "from": {"kind": "service", "id": "forge-queue", "title": "forge-queue"}, "to": [{"kind": "binding", "id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "title": "joined"}], "sent_at": "2027-01-15T09:00:00Z"}',1800003600.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',6,'2c6fc9f6d9e64bba9d51ae6716782857','delivery.changed','service','forge-queue','0d615e2265f849d59c70ecf4b9d6d308','{"delivery_id": "bc958b44ccf743498af1be9bf1814386", "binding_id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "state": "queued"}',1800003600.0);
INSERT INTO "events" VALUES('1f2a0ea78a7341af9300a646d3212f77',7,'15c7fcb49d3048dab43b3de9dea70434','delivery.changed','binding','broker','6f2fda4f579745ec88c5b58d5ee6a7ba','{"delivery_id": "b20c46719d0840808cc4534641dbe22b", "binding_id": "a4882ab4884942c0bd9e2a3ed123c518", "state": "uncertain", "native_turn_id": "turn-s1", "reason": "no answer by its deadline (2027-01-16T08:00:07Z): it was with the session, unread or in a turn that did not end"}',1800087000.0);
INSERT INTO "events" VALUES('807d7a2453ff4c28ad0a5d4a53e8d888',12,'8f22c81019b64fe7bba1fe664bdddc1c','delivery.changed','binding','broker','0dd317f3e99c40629493ec4b04e100c4','{"delivery_id": "2949c5c97200473797ad5a33710c0012", "binding_id": "22634faa894f4418af45f0fdbb421caa", "state": "failed", "native_turn_id": "turn-t1", "reason": "no answer by its deadline (2027-01-16T08:00:10Z): it was read by the session and not answered"}',1800087000.0);
INSERT INTO "events" VALUES('bc245f04a3ad4077ad25bb5e70237978',6,'83576be8a2f64ee8ae55d3ec3f53608d','delivery.changed','binding','broker','4b44f0d9b94b4424a28bd04a290084f3','{"delivery_id": "2a8d332cae0b4205b375ed67ad642279", "binding_id": "b2edf046d84f4a758850c647ce8cc445", "state": "uncertain", "native_turn_id": null, "reason": "no answer by its deadline (2027-01-16T08:00:15Z): it was being handed to the session"}',1800087000.0);
INSERT INTO "events" VALUES('bd3ac4ef84ee442d853bf067138be351',8,'f2ab440392cf49a3be6cc27bf3dcd75e','delivery.changed','binding','broker','7ce12579c278461f9b6ee0b086d4d634','{"delivery_id": "88654e82f36046e5803aef21dc9fdecb", "binding_id": "09670cce4dde4d5a8c3a36ec04cb4af4", "state": "failed", "native_turn_id": "turn-o1", "reason": "no answer by its deadline (2027-01-16T08:00:17Z): it was read by the session and not answered"}',1800087000.0);
INSERT INTO "events" VALUES('b853ba0597184bdfa1c9a231e988af22',7,'5e2fb22851c14d7ba6d45c9c5369dacf','delivery.changed','binding','broker','d9bed3b361714179bf0304cccb962178','{"delivery_id": "68a91742637440a9b092f1bfbde6bcf0", "binding_id": "1d5481e367ec42b3b1b3488bf4ed1f2d", "state": "uncertain", "native_turn_id": "turn-j1", "reason": "no answer by its deadline (2027-01-16T08:00:23Z): it was with the session, unread or in a turn that did not end"}',1800087000.0);
INSERT INTO "events" VALUES('c48f6e1059e141b0b86fb0c08b290e76',6,'e6bbd97272a94db5a2f96c56e4a60b9e','delivery.changed','binding','broker','67b0f7b319e044afb30e99a875813a31','{"delivery_id": "2555c25133494702a7bf58bff5dbf2be", "binding_id": "c4ca66ddda104ea79f5c8f2f72ce4f98", "state": "failed", "native_turn_id": "turn-d", "reason": "no answer by its deadline (2027-01-16T08:00:25Z): it was read by the session and not answered"}',1800087000.0);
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
INSERT INTO "messages" VALUES('6f2fda4f579745ec88c5b58d5ee6a7ba','1f2a0ea78a7341af9300a646d3212f77','service','forge-queue','s1','2dc3d907d770dfac3ddf5a12667fcd8745fb5cbe7af61c9f72d553506ba0c6a1','review s1','["a4882ab4884942c0bd9e2a3ed123c518"]',NULL,1800000007.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('0dd317f3e99c40629493ec4b04e100c4','807d7a2453ff4c28ad0a5d4a53e8d888','service','forge-queue','t1','6a6714a74ec8cb8699b93a2d87c2d31d32a4bc40212bcd59d5561206e31ae374','review t1','["22634faa894f4418af45f0fdbb421caa"]',NULL,1800000010.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('4b44f0d9b94b4424a28bd04a290084f3','bc245f04a3ad4077ad25bb5e70237978','service','forge-queue','p1','564a88768ec6562a7696e1c8b2e04385dd4b5d34d606414cd918f913a4a80ce7','review p1','["b2edf046d84f4a758850c647ce8cc445"]',NULL,1800000015.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('7ce12579c278461f9b6ee0b086d4d634','bd3ac4ef84ee442d853bf067138be351','service','forge-queue','o1','8f6084c2d0ea2f09f5cf5d2c31d6f301f43ed757b4262daa7fd180646600e0e9','review o1','["09670cce4dde4d5a8c3a36ec04cb4af4"]',NULL,1800000017.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('d9bed3b361714179bf0304cccb962178','b853ba0597184bdfa1c9a231e988af22','service','forge-queue','j1','94605a564a71b654beecef9ddaad64b9cc2c0229ac43e65da1b698ee670ed86e','review j1','["1d5481e367ec42b3b1b3488bf4ed1f2d"]',NULL,1800000023.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('67b0f7b319e044afb30e99a875813a31','c48f6e1059e141b0b86fb0c08b290e76','service','forge-queue','d','8e332461446b826e212f05ff7673d724cde8657ae22f7ec0b76a9134c15c0ab8','review d','["c4ca66ddda104ea79f5c8f2f72ce4f98"]',NULL,1800000025.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('32a81052fd4c42e5a498d38b9cbc2c44','807d7a2453ff4c28ad0a5d4a53e8d888','service','forge-queue','t2','92bf3ba6db1e8908fb5934d98574ca8e3720f1ad38d9e345baac696292b4774c','review t2','["22634faa894f4418af45f0fdbb421caa"]',NULL,1800001800.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('04b185c294ad4616a13c31070d84adf8','1f2a0ea78a7341af9300a646d3212f77','service','forge-queue','s2','10f720912c548be78b6da1afcd100b0d2518fd0b2aa41bfef1168f532e58ad0a','review s2','["a4882ab4884942c0bd9e2a3ed123c518"]',NULL,1800003600.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('5f1d813311284e7fbe5eb90bd8bf3431','807d7a2453ff4c28ad0a5d4a53e8d888','service','forge-queue','t3','14c7783217a37e5366b30ee6ade1e59564077ad5d20f2ca8bdc9c5f34ec15164','review t3','["22634faa894f4418af45f0fdbb421caa"]',NULL,1800003600.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('63f3ba88408046fcbc6d32582e4e50c1','bc245f04a3ad4077ad25bb5e70237978','service','forge-queue','p2','072fa2add869422e8fbf0d2812e8e6f76d1afd5e54e039cd9fe8ad49320d81c1','review p2','["b2edf046d84f4a758850c647ce8cc445"]',NULL,1800003600.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('aaac3425ab6e464091e63dcce1ff1a60','bd3ac4ef84ee442d853bf067138be351','service','forge-queue','o2','ba951d37bede6c5c5080be40f9a6a1cc31b855fa5c0f5b8c92c8ad9ef20c117d','review o2','["09670cce4dde4d5a8c3a36ec04cb4af4"]',NULL,1800003600.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('f9a184fd771a4bfdb3c7cf7b3991fdd1','8fd13ded279e417ab95627b457009bbf','service','forge-queue','c','5119119396cf42eeb1db28e1a2836f3eb539bf9c1c126b6b09c17d391b0d678f','review c','["1296f906e8d044d7810006e2061b36a6"]',NULL,1800003600.0,NULL,0,'queue');
INSERT INTO "messages" VALUES('0d615e2265f849d59c70ecf4b9d6d308','b853ba0597184bdfa1c9a231e988af22','service','forge-queue','j2','441fb26549ff7c55e517e31819c810413fe499dc3c5f3500169ed76882a8550c','review j2','["1d5481e367ec42b3b1b3488bf4ed1f2d"]',NULL,1800003600.0,NULL,0,'queue');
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
INSERT INTO "schema_version" VALUES(19);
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
INSERT INTO "session_bindings" VALUES('a4882ab4884942c0bd9e2a3ed123c518','codex','thread-stuck','stuck','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'1613ebe83726a5d917ac05ca3721490ce0abe7d76778972c66b846803996eede',1,1800000000.0,1800000000.0,0,NULL,NULL,'busy',NULL,1800000010.0,2,NULL);
INSERT INTO "session_bindings" VALUES('22634faa894f4418af45f0fdbb421caa','codex','thread-two','two','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'ba4877567b9e8d398efd686c8011ceb7d97eb6fd2dfbd1496f28135d88e3f57c',1,1800000000.0,1800000000.0,0,NULL,NULL,'busy',NULL,1800001803.0,4,NULL);
INSERT INTO "session_bindings" VALUES('b2edf046d84f4a758850c647ce8cc445','codex','thread-dispatching','dispatching','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'731b005b3c2e4f0c3a9887b7d6b14bb83a4252549de7aeed92c59e11bee8d376',1,1800000000.0,1800000000.0,0,NULL,NULL,'busy',NULL,1800000017.0,2,NULL);
INSERT INTO "session_bindings" VALUES('09670cce4dde4d5a8c3a36ec04cb4af4','codex','thread-ownread','ownread','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'3c8de29b00d18d60e59352a84dea738cbd1e42a212ff5530ae4a34aefed8dd6e',1,1800000000.0,1800000000.0,0,NULL,NULL,'busy',NULL,1800000021.0,2,NULL);
INSERT INTO "session_bindings" VALUES('1296f906e8d044d7810006e2061b36a6','codex','thread-owner','owner','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'a9207acdd1675242469c434b311bb7f93c158f672ab1d494a36b8e6073474b47',1,1800000000.0,1800000000.0,0,NULL,NULL,'busy',NULL,1800000022.0,2,NULL);
INSERT INTO "session_bindings" VALUES('1d5481e367ec42b3b1b3488bf4ed1f2d','codex','thread-joined','joined','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'a1b360a7ece26b5dbe6de8eab3be7555bf15b9c491ab417277477ed6c2f62c8a',1,1800000000.0,1800000000.0,0,NULL,NULL,'busy',NULL,1800000023.0,2,NULL);
INSERT INTO "session_bindings" VALUES('c4ca66ddda104ea79f5c8f2f72ce4f98','codex','thread-reader','reader','/work','local','{"receive_messages": "verified", "send_modes": ["auto", "queue", "steer", "restart"], "turn_state": true}',1,'fbee3ce06a8802fdf920832f041acb17c8f320e981508a13f9be040c826702b5',1,1800000000.0,1800000000.0,0,NULL,NULL,'idle',NULL,1800000007.0,1,NULL);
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
