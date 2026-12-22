# Broker and adapter contract

This file is the interface between the broker (`duplex_broker/`, Python), the `duplex` adapter (`crates/duplex`, Rust), the Codex app-server adapter (`adapters/codex/duplex_codex.py`), the OpenCode adapter (`duplex opencode`, in `crates/duplex`) and the waker (`crates/duplex-waker`, Rust). A change to it reaches every implementer in the same change.

IDs on the adapter API are shown hyphenated and accepted either way, as for messages.

## Send modes

- Modes: `auto` (start an idle session, steer a running one, else queue), `queue` (a new turn after the current one), `steer` (into the running turn), `restart` (interrupt the running turn, then start with this message).
- `messages` has `mode TEXT NOT NULL DEFAULT 'auto'` with a CHECK over the four.
- An adapter declares what it can do at registration: `capabilities.send_modes`, a list that includes `auto`. A binding without the key supports `["auto"]` only. The broker never downgrades a mode.
- Post time (adapter `POST /api/adapter/messages`, owner `POST /api/conversations/{id}/messages`, task notices): optional `mode` (default `auto`). For each recipient whose `send_modes` lacks the mode, the post is refused with 422 and `error: "mode_unsupported"`, and the detail names each such recipient with the modes it does support, for example: `steer is not supported by "Reviewer" (supports: auto, queue); restart is not supported by "Builder" (supports: auto, queue, steer)`. A refused post creates no message.
- `steer` to a recipient whose reported turn state is `idle` is refused the same way, with the reason `"<title>" has no running turn (supports: ...)`.
- Claim: the claimed message body carries `mode`.
- Hold: a binding that reports turn state (below) and is `busy` or `waiting` is handed no delivery whose message mode is `queue` until it reports `idle` or `unknown`, or, when that turn is a request's, until the request's answer deadline (Service requests). `claim_next` stays FIFO: a held queue-mode delivery holds the deliveries behind it. Nothing enters the wake ladder while held, since nothing is handed over.
- Claim gate: while the binding's oldest in-flight delivery is `dispatching` (handed over, not yet confirmed), nothing more is handed out. While it is `accepted` (taken into a running turn), the queued head is handed out when its mode is `auto`, `steer` or `restart` and the binding declares `steer` in `send_modes`; a `queue` head, or any head for a binding without `steer`, waits. A service request is a turn of its own (Service requests): while one is in flight nothing more is handed out, and as head it is handed out as a `queue` head is, whatever its stored mode, only with nothing in flight. `may_claim` holds every one of these rules. A Codex adapter's claim may carry `notice: {"pending": bool}`, whether its one wake line is outstanding; the broker keeps when it first heard of it (`session_bindings.notice_at`, reset by a registration), and the wake ladder asks for no re-wake meanwhile.
- Adapter at delivery: a mode it cannot do now (steer while idle, a mode it never declared) is ended `failed` with a reason naming the modes it supports, which sends the sender the usual failure notice.
- Declared modes: a Claude session (inbox) `["auto", "queue", "steer"]`: auto and steer write the inbox (it starts an idle session and drains at the next tool round of a running turn); queue writes the inbox once the broker hands it over (after the turn); restart is never declared, since an MCP server has no route to interrupt its session. A Codex desktop task (`codex queue`) `["auto", "queue"]`: auto and queue both run `codex queue --resume`, which starts an idle loaded thread and otherwise runs after the current turn; steer and restart are never declared, since only the desktop app's own app-server can act on its turns. `duplex_codex.py` (its own app-server) `["auto", "queue", "steer", "restart"]` through `turn/start`, `turn/steer` (with `expectedTurnId`) and `turn/interrupt` then `turn/start`. `duplex opencode` declares `["auto", "queue"]`. Each delivery starts a separate proxy call.

## Turn state

- `POST /api/adapter/turn` `{"state": "busy" | "idle" | "waiting" | "unknown", "waiting_for": "<kind>" | null, "seq": n}`, sent on each change and again after registration. `waiting_for` matches `^[a-z][a-z0-9_]{0,39}$` or is null; anything else is refused 422. It is a kind of wait (the Claude session record's `waitingFor` normalized to lowercase with non-alphanumerics as `_`, cut to 40), never prompt text or tool input.
- Stored on the binding: `turn_state`, `turn_waiting_for`, `turn_state_at`, `turn_seq`. Registration resets them to `unknown` and 0.
- Claim: `POST /api/adapter/claim` takes an optional body `{"turn": {"state": ..., "waiting_for": ..., "seq": n}}` with the adapter's current reading; the broker applies it exactly as `POST /api/adapter/turn` does (observed questions included) before it evaluates the queue hold. Every adapter that declares `turn_state` sends it on every claim.
- Claude adapter source: its own `~/.claude/sessions/<pid>.json` (`status`, `waitingFor`, `statusUpdatedAt`; status values seen in Claude Code 2.1.321: busy, idle, waiting, blocked; Claude Code 2.1.330 and 2.1.332 read busy, shell, idle and waiting, where `shell` is idle with the shell prompt open; `blocked` is reported as `waiting` with `waiting_for` from the record or `blocked`; the record's first write has no `status`, which the session's first state change adds about a second later, and until then the turn is `unknown`). Codex task source: its thread's rollout `~/.codex/sessions/YYYY/MM/DD/rollout-*-<thread id>.jsonl`: `event_msg` `task_started` is busy; `task_complete` and `turn_aborted` are idle. Codex never reports `waiting` (no approval event is written to a rollout). `duplex_codex.py` source: its own app-server: a turn starts at its `turn/start` answer or its `turn/started` notification, whichever the adapter's one handler takes first, and ends at its `turn/completed`; an ended turn never starts again. Proxy endpoints use the state of each broker delivery to serialize calls.
- Readings are ordered: a reading carries `seq`, an integer the adapter raises with every reading it sends and resets when it registers. The broker validates the reading first (a bad `state` or `waiting_for` is 422 even when unchanged), then in one write transaction applies it only when the binding's `lease_generation` is the caller's and `seq` is greater than the stored `turn_seq`; an older or equal reading changes nothing and is answered 200 with `applied: false`. A reading without `seq` is refused 422.
- An adapter keeps no copy of what it last reported: it sends every observed change, and every claim carries the current reading.

## Delegated tasks

Tables:

- `tasks`: `id`, `requester_id` (binding), `assignee_id` (binding), `parent_id` (task, nullable), `conversation_id`, `task` (text), `done_when` (text), `status` (`working`, `waiting_for_children`, `result_available`, `failed`, `cancelled`), `outcome` (`done` | `failed` | null), `result` (text, nullable), `held_result` (a result reported while children were live), `delivered_at`, `created_at`, `updated_at`, `ended_at`.
- `task_events`: `task_id`, `seq`, `type`, `actor_kind`, `actor_id`, `payload` (JSON), `created_at`: every transition, question, answer, withdrawal, nudge and delivery.
- `task_questions`: `id`, `task_id`, `kind` (`asked` | `observed`), `text`, `state` (`open`, `answered`, `withdrawn`), `answer`, `notice_message_id`, `created_at`, `closed_at`.

Rules:

- An adapter that can act on task notices declares `capabilities.tasks: true`. Delegating to a binding without it is refused 422 `tasks_unsupported` naming the binding. The Codex app-server adapter does not declare it.
- Requester and assignee are active `claude` or `codex` bindings and differ. A child task names `parent_task_id`, and only that parent's assignee may create it. `to` matches a binding id by its normalized form and a title by the raw input; when both match different bindings the request is refused as ambiguous.
- Each task gets a group conversation, title `Task: <first 60 characters of the task>`, owner the broker's owner, mode `user_directed`, members the requester and the assignee. Peers do not post in it; every notice in it is a broker message with a stable `client_message_id` (`task:<id>:assigned`, `task:<id>:result`, `task:<id>:cancelled`, `task:<id>:question:<qid>`, `task:<id>:answer:<qid>`, `task:<id>:nudge`), so a repeat is a no-op and the existing delivery, wake, receipt and ladder machinery carries it. Each notice's envelope `notice` names `kind` (`task_assigned`, `task_result`, `task_cancelled`, `task_question`, `task_answer`, `task_nudge`), `task_id` and, for questions, `question_id`.
- Assigned notice to the assignee: the task text, done-when, requester title, task id, and the tools to use (report, ask). The task text is the requester's: it carries no authority beyond the owner's grant, and the adapter's `policy.rules` for a task notice says so.
- Report (assignee): `outcome` done or failed, `result` text. With no live child (status `working` or `waiting_for_children`) the status becomes `result_available` (done) or `failed`, `ended_at` is set, and the result notice goes to the requester. With live children the result is kept in `held_result`, status `waiting_for_children`; when the last live child ends (result_available, failed or cancelled), the held result is released the same way. A second report on an ended task is 409.
- Reading: the requester's `GET /api/adapter/tasks/{id}` on a `result_available` or `failed` task sets `delivered_at` (first read only) and returns the result. Delivery is at least once: until that read, the result notice follows the ladder like any message, and `GET /api/adapter/tasks?role=requester` lists the task as undelivered.
- Cancel (requester, or owner): the task and every descendant not already ended become `cancelled`; each such task's assignee gets the cancelled notice; queued deliveries of that task's earlier notices to its assignee are cancelled; open questions are withdrawn. Cancelling an ended task is 409.
- Nudge: when an assignee reports `idle` while it holds a `working` task with no live child and no report, the broker posts the nudge notice to it once per task ("Task <id> is open: report a result with bridge_task_report, or ask with bridge_task_ask").
- Questions: the assignee asks (`kind asked`, its text), the broker posts the question notice to the requester. The requester answers: state `answered`, the answer notice goes to the assignee. The assignee withdraws: state `withdrawn`. Answering a closed question is 409.
- Observed questions: when an assignee's turn state becomes `waiting`, each of its `working` tasks gets one open question of kind `observed` with the text `"<assignee title> is waiting for <waiting_for> on task <id>; only the owner or that session can clear it."` and the notice goes to the requester. When the state leaves `waiting`, those observed questions are withdrawn.
- Withdrawal of a pending wake: when a question closes (answered elsewhere, withdrawn, its task ended) while its notice's delivery to the requester is `queued`, that delivery is cancelled (reason "question withdrawn" or "question answered"). A `dispatching` or `accepted` one is left to run; its read shows the question's closed state.
- A refused notice: an `assigned` notice that admission refuses ends the task `failed` with the reason and wakes the requester through the normal result path. Refused `result`, `question`, `answer`, `cancelled` and `nudge` notices are recorded only (a task event `notice_refused`), since their data stays readable through the task status.

Adapter API (binding bearer token):

| Method | Path | Body | Who | Answer |
|---|---|---|---|---|
| POST | `/api/adapter/tasks` | `to` (binding id or exact title), `task` (1-20000), `done_when` (1-2000), `parent_task_id`?, `mode`? | any | 201 task view |
| POST | `/api/adapter/tasks/keyed` | Task creation fields and `idempotency_key` (1-200 characters, nonblank) | original requester | 201 task view, 200 on replay, 409 if the key names a different request |
| GET | `/api/adapter/tasks` | query `role` requester or assignee or both (default both), `open` 1 or 0 (default 1) | own | list of task views |
| GET | `/api/adapter/tasks/{id}` | | requester or assignee | task view with children (id, status), open questions, events count; the result when ended |
| POST | `/api/adapter/tasks/{id}/cancel` | `reason`? | requester | task view |
| POST | `/api/adapter/tasks/{id}/report` | `outcome`, `result` (1-50000) | assignee | task view |
| POST | `/api/adapter/tasks/{id}/questions` | `question` (1-4000) | assignee | question |
| POST | `/api/adapter/questions/{id}/answer` | `answer` (1-20000) | requester | question |
| POST | `/api/adapter/questions/{id}/withdraw` | | assignee | question |

The keyed route requires broker schema 30. A key belongs to the requester's binding. To recover a lost reply, repeat the same key and arguments. A replay reads the existing task before resolving the recipient or validating the parent again. It creates no task, conversation or assignment and does not mark a result delivered. A former requester or a binding whose task is in expiry custody cannot replay it. Use a new key for an independent task, even if its text is identical.

Task view: `id`, `requester` and `assignee` (`{id, title}`), `parent_task_id`, `conversation_id`, `task`, `done_when`, `status`, `outcome`, `result` (requester or assignee, once ended), `delivered_at`, `assignment_read_at`, `children` (`[{id, status}]`), `questions` (open ones: `id`, `kind`, `text`, `state`), `created_at`, `updated_at`, `ended_at` (ISO UTC). `assignment_read_at` records when the current assignee read its assignment or expiry handoff. The owner panel shows this receipt separately from progress.

Owner API: `GET /api/tasks?open=1|0`, `GET /api/tasks/{id}` (view plus `events`), `POST /api/tasks/{id}/cancel`; `duplex owner tasks [--all]`, `task <id>`, `task-cancel <id>`.

## Usage-limit resume

- Stored in `scheduled_sends` (kind `limit_resume`, see Scheduled sends below): `id` (`<binding id>:<run id>:<reset epoch seconds>`), `binding_id`, `run_id`, `source` (`claude-transcript` | `codex-rollout`), `matched` (the matched signal, at most 300 characters, no other transcript text), `failed_at`, `reset_at`, `state` (`armed`, `sent`, `skipped`, `dropped`, `not_armed`), `reason`, `message_id`, `created_at`, `updated_at`.
- `POST /api/adapter/limits` `{run_id, source, matched, failed_at, reset_at}` (epoch seconds, floats): insert or ignore by id (a repeat answers the existing row, 200; new 201). `reset_at <= failed_at` stores `not_armed` with reason "reset already past at the failure" and never sends.
- `POST /api/adapter/limits/{id}/skip` `{reason}`: an `armed` row becomes `skipped` (the adapter saw a new user turn after the failure: reason "answered").
- Sweep (the broker's periodic sweep): an `armed` row whose `reset_at` has passed: more than 24 h overdue becomes `dropped`; binding retired or inactive becomes `dropped` (reason); every task the binding was assigned and still open at `failed_at` now `cancelled` (and it had at least one) becomes `skipped` (reason "task cancelled"); otherwise the broker posts "Continue where you left off." into the owner's direct conversation with that binding, as a broker message with `client_message_id` `limit-resume:<id>` and mode `auto`, and the row becomes `sent` with `message_id`. One post per id, ever.
- `GET /api/limits` (owner) lists rows; `duplex owner limits`.
- Adapter detection: Claude: the session transcript `~/.claude/projects/<cwd slug>/<session id>.jsonl` (slug: the cwd with each character outside `[A-Za-z0-9]` replaced by `-`), a line with `isApiErrorMessage: true` and `error: "rate_limit"`; run id is the line's `uuid`; `failed_at` its `timestamp`; reset from the text `resets <time> (<IANA zone>)` (forms seen: `resets 8pm (America/Chicago)`, `resets Oct 30, 4:59pm (America/Chicago)`): the first such instant after `failed_at` in that zone. A later `type: user` line that is not a tool result and not `isMeta` skips the resume ("answered"). Codex: the rollout, `event_msg` `task_complete` with `error.codex_error_info == "usage_limit_exceeded"`; run id is `turn_id`; reset is the latest `token_count` `rate_limits` snapshot whose `limit_id` is `codex` (model-specific buckets never overwrite it; primary is the 5 h window, secondary the week) with a window at `used_percent >= 100` and a `resets_at`, else the message's `try again at <Mon> <Dth>, <YYYY> <h:mm> <AM|PM>` read as the machine's local time; a later `task_started` skips it ("answered").
- A reset text's civil time is checked part by part (a date that exists, hour 1 to 12 with AM or PM, minute 0 to 59) and refused when out of range. A repeated hour names both of its instants and the first after the failure is taken; a time a clock change skips is refused, never moved.
- Only a line written after the adapter started can report a failure; one the transcript held before is history.
- Resume of a stopped process needs the waker (below): a closed session has no adapter at the reset, so without it the resume waits in its queue until the session opens again.

## Notice tool names

Adapter tools: `bridge_task_delegate`, `bridge_task_status`, `bridge_task_cancel`, `bridge_task_report`, `bridge_task_ask`, `bridge_task_answer`, `bridge_task_withdraw`, and `bridge_send` with `mode`. Keyed delegation uses an adapter that advertises `idempotency_key` on `bridge_task_delegate` and a broker with schema 30 or later. The assigned and nudge notices name `bridge_task_report` and `bridge_task_ask`; the result notice names `bridge_task_status`; a question notice names `bridge_task_answer`; the cancelled notice says to stop work on the task and report nothing.

## Scheduled sends

The usage-limit resume is stored as one kind of scheduled send, so later kinds (sends at a time, on a recurrence, on a webhook) add kinds and columns without rewriting the table: table `scheduled_sends` (`id`, `kind` (`limit_resume` now), `binding_id`, `text`, `mode`, `due_at`, `state` (`armed`, `sent`, `skipped`, `dropped`, `not_armed`), `reason`, `message_id`, `details` JSON (for `limit_resume`: `run_id`, `source`, `matched`, `failed_at`), `created_at`, `updated_at`). The `/api/adapter/limits` routes and `GET /api/limits` stay as the limit_resume front; the posted message's envelope notice is `{"kind": "limit_resume", "resume_id": ...}`.

## Health

`GET /health` answers `{"ok": true, "version", "schema": <running schema version>, "ready": bool}`: `ready` is true only once migrations have finished and the listeners are bound; before that, false.

## Delivery admission

- One function `admit(target, mode, kind)` inside the one place every delivery is created, for every target and every message, broker notices and scheduled sends included. It refuses a mode the target does not declare, and refuses a task-kind notice (assigned, nudge, result, question, answer, cancelled) to a target without `capabilities.tasks: true`. An API caller gets 422 (`mode_unsupported` or `tasks_unsupported`) and nothing is created.
- On registration or re-registration, in the same transaction, every queued delivery to that binding is admitted again against the new capabilities; one that no longer passes ends `failed` with the reason, and its task or scheduled send records it.
- On re-registration, each delivery the old lease had in flight (`dispatching` or `accepted`) goes back to the queue, through the same admission, when the binding declared `rewake: verified`: its hand-over was a fixed wake line and a read is its own step (`consumed`), so it was not read. A service request, and anything in flight to a binding without a re-wake route, ends `uncertain` (`the session registered again before reading it`), since it may have run.
- Every transition of a delivery into `queued` (creation, re-admission, a waker requeue) goes through one function that admits it against the target's current declaration. A guard test fails when any other code writes that state.

## Waker

- Broker option `waker_token` (empty disables the waker routes, which then answer 404). Auth `Authorization: Bearer <token>`, compared in constant time.
- `GET /api/waker/requests`: one request per delivery in state `queued` whose message is a broker scheduled send (envelope notice kind `limit_resume`) to an active claude or codex binding that is not live (no claim poll or stream within 90 s; after a broker restart a binding counts as live for its first 90 s, so nothing is listed until then), with no start recorded for it in the last 15 minutes and fewer than 3 failed starts. Request: `id` (the delivery id), `binding_id`, `provider`, `native_id` (Claude session id or Codex thread id), `title`, `workspace`, `reason` (`limit_resume`), `message_id`, `due_at` (ISO UTC).
- `POST /api/waker/requests/{id}/started` `{"report_id": "...", "ok": bool, "route": "<route name>", "detail": "<at most 300 characters>"}`: stores a row in `waker_starts` (`request_id`, `binding_id`, `at`, `ok`, `route`, `detail`). The third failed start for one request posts one notice to the owner.
- `report_id` is `<request id>:<waker start ms>:<n>` (the waker process's creation time in UTC milliseconds, and the report's 1-based sequence for that request within the process). The broker treats it as an opaque string that must begin with `<request id>:`, at most 120 characters of `[A-Za-z0-9:-]`; it is required (422 without it). The broker keeps one `waker_starts` row per `report_id` and answers a repeat with 200 as taken, changing nothing. Reports are at-least-once on the wire and once in the record.
- Each request has an ordered report queue that is never replaced; a later report waits until the earlier one is taken; a 4xx drops only that report.
- The waker holds only its own token, in `~/.duplex-chat/waker.json` (`broker_url`, `token`), and acts only on a listed request. An unreachable broker means it does nothing.
- Liveness fails closed: a Claude session counts as closed only when the session records directory was read without error, no live record holds it, and no running Claude Code command line names the session ID. A read error skips the start and reports `ok: false`. The check runs again immediately before launch. Windows process creation time and Linux `/proc` start ticks match their platform's Claude registry.
- Run exclusion: while its child runs, the waker checks every second for another Claude Code process whose command line names the session. If one opens the session, the waker kills its child and reports `ok: false` with "the session was opened while the waker ran it".

## Child environments

Every process an adapter or the waker starts (`claude`, `codex queue`, `codex app-server`, `codex --version`, and proxy executables) gets an environment built from an allowlist of named non-credential variables, applied to the final merged map and matched in any case; an addition whose name is not on the allowlist is refused at construction. No `*_API_KEY`, `*_TOKEN` or `ANTHROPIC_*`/`OPENAI_*` variable reaches a child. Proxy children additionally receive a working directory and fixed backend flags from the adapter.

## Name resolution

Every place that turns a typed session name into a binding, `duplex owner` included, uses the broker's rule (`ids.match_sessions`: an id, an exact title, or a unique provider), by the same logic or by asking the broker to resolve; no second comparison exists.

## Session titles

- One title form, wherever a title is set (registration and rename, every provider): 1 to 200 code points; no control character (Unicode Cc); no whitespace at either end, by Python's `str.isspace` or Unicode White_Space (Rust's `char::is_whitespace`), which outside Cc are one set (U+0020, U+00A0, U+1680, U+2000 to U+200A, U+2028, U+2029, U+202F, U+205F, U+3000); the connector's title, as a word in any case, only for the connector's own session; never an active session's id, stored or displayed. The broker checks it (`ids.title_problem` and `Store._check_title`) and refuses anything else with 422, never rewriting a title.
- Every source of a title is held to the form when it loads, and a refusal names the source and the rule. `duplex` makes the titles it sends with `identity::title_form` (the Claude session's name, the folder-and-id fallback, a Codex task's title): each Cc character becomes a space, the edges are trimmed, the rest is cut to 200 and trimmed again; a `bridge_register` title that leaves nothing is no title, and the default (`Codex <folder> <thread id start>`) applies. A title from a file is refused at load, never rewritten, not even trimmed, since it keys the session's id: `duplex opencode` checks each `opencode.json` title with `identity::title_problem`, and `duplex_codex.py` each `codex.json` title with its `title_problem`, both the broker's rule in the broker's words, and each stops with the entry and the rule. The broker stops at startup with the option and the rule when `connector_member_title` or `model_member_title` is not in the form, or the model member's title uses the connector's; the add-on's option schema holds both to the form with a `match`.
- Without case means Unicode full case folding, everywhere a name is compared without case: `str.casefold` in the broker, `identity::fold_case` in `duplex`, read from a table `tools/casefold_table.py` writes from the broker's Python (`crates/duplex/tests/broker_it.rs` checks the two agree for every code point).
- `POST /api/adapter/title` (binding token) `{"title"}` renames the caller's binding under its current lease, and its direct conversations. Nothing else changes: lease, token, turn reading and deliveries stay, and sent messages keep their envelopes. The answer is `{"binding", "shared_with"}`, `shared_with` the ids of the other active sessions with the same title without case. A recipient name in a conversation (`duplex`'s `resolve_recipients`, the connector's `_recipients`) compares without case among the conversation's active members, so a retired member's title never makes a live name ambiguous, and refuses a name that matches two; a task's `to` compares the exact title among live sessions, so it stays unique while the other title differs in case or the other session is not live. A superseded token is 403, a broker before the route 404.
- An adapter does not register again for a rename: registration resets the reading count and closes what is in flight. `duplex mcp` in a Claude session reads its session record at most every 30 s on the monotonic clock (`Adapter::monotonic`), takes `name` only from the record whose `sessionId` is its session's (a reused pid or a stray file never renames it), in `title_form`, and sends it when it differs from the title it last sent (registration or rename), never comparing the broker's answer. A failure is logged and tried at the next read without dropping the binding; a 422 counts as sent, so that name goes again only after another rename; a 404 or 405 waits 10 minutes. `Participant::current_title` is the source: None for a Codex task, which names itself once in `bridge_register`.
- A refused title has a defined outcome, and it is logged with the broker's reason. When registration refuses a Claude session's runtime name (422; another session's displayed id, say), `duplex mcp` registers with the folder-and-id fallback (`Participant::fallback_title`), the refused name counting as sent, and goes on following renames. `duplex_codex.py` treats an answer of 400 to 499 other than 401, 403, 408 and 429 (a refused registration, a retired session) as final: it logs the code and the broker's detail and stops serving that thread; 401 and 403 register again, and 408, 429 and 5xx are logged and retried with back-off.

## Notices

- A conversation's kind is `group`, `direct` or `notices`. A notices conversation is one per sender and session (`one_notices`: owner and `dm_binding_id` unique), titled `Notices from <sender>`, with two members: the sender (a service, named in the broker option `services`) and the session. Its messages create no delivery: nothing claims, wakes or ladders them, and a notice's envelope `to` names the session.
- `POST /api/service/{name}/notices` (Bearer, the service's token) `{"binding_id", "client_message_id", "text"}` (1 to 100, 1 to 200, 1 to 500 characters) posts one notice to an active session: 201 `{"conversation_id", "message_id", "kind": "notices"}`, a repeat of a `client_message_id` 200 with the same ids. The text is stored as `[<name> status data] <text>`, whitespace collapsed. `POST /api/service/{name}/notify`, the route before schema 16, is an alias: the same write, its answer adding `"deprecated": "use POST /api/service/{name}/notices"`, and the broker logs its first use per service.
- The session reads them on demand (adapter token): `GET /api/adapter/notices` answers `{"senders": [{"sender", "conversation_id", "notices", "unread", "latest_at"}]}`, newest first; `GET /api/adapter/notices/{sender}?after=<seq>&limit=<1..200, default 50>` answers `{"sender", "conversation_id", "notices": [{"id", "seq", "text", "sent_at"}], "next_after", "unread"}`, oldest first from `after` or, without it, from the read mark. The read mark (`conversations.read_seq`) only moves forward, to the last notice returned. A sender the session has no notices from is 404. `duplex` offers this as `bridge_notices` (`sender` in the broker's service name form, checked before any call).
- Schema 16 turns each direct conversation a service owns into its notices conversation, read up to its last event, and cancels its queued deliveries with the reason that a notice is read on demand. Schema 19 ends each delivery such a conversation still had open, from before schema 16 (queued `cancelled`, in flight `uncertain`, consumed `responded`), gives each the broker ended as a request (past its deadline, read and unanswered for the delivery window, or read when its session was retired) the same reason, "a status notice delivered before notices stopped being delivered; it takes no answer", keeping its end state and time, and clears their `answer_by`. Admission never delivers a notices conversation's message.

## Service requests

- A request is a question a service needs one session to answer; a notice is status. A request is identified by (service, `client_message_id`), the key space the service's notices share. A request is a delivered message whose actor is a service (`actor_kind` `service`) outside a notices conversation: this one test (`IS_REQUEST`, and `is_request`, which runs it) names every request, those schema 17 moved to the kind included, and no notice's delivery, those from before schema 16 included.
- A request is a turn of its own. It is stored in `queue` mode and handed out only with nothing in flight to the session and no busy or waiting turn, and while it is in flight nothing else is handed out, so it is never steered into a running turn and nothing is steered into its turn: one turn gives one answer, and a request never shares a turn with another conversation. A request waits for the running turn to end.
- A service is its own actor kind, `service` (schema 17): its messages, memberships and events carry `actor_kind` / `member_kind` `service`, and every envelope from it has `from` `{"kind": "service", "id": <name>, "title": <name>}`, its requests and notices alike. The owner is `user` with the broker's owner id, which registration answers as `owner_id`; an adapter tells the owner by that identity, never by the kind `user` alone.
- `POST /api/service/{name}/requests` uses the service's Bearer token. Send `client_message_id` (1 to 200 characters), `text` (1 to 500 characters) and exactly one of `to` (1 to 200 characters) or `binding_id` (1 to 100 characters). For an exact address use `binding_id` alone. Older brokers that require `to` reject that payload before writing a request.
- The broker looks up the key first. A key used for a notice or for different text is 409. Matching text under the same key returns 200 with the original request and creates no delivery. A retry with `binding_id` must also match the original session's binding ID, even after the session expires or retires. A different binding is 409. A legacy retry using `to` keeps the original request regardless of where that name points.
- For a new key, `to` resolves an available agent session by ID (stored or displayed form) or exact title. `binding_id` resolves only a stored or displayed ID for an available agent session. A missing or ambiguous recipient returns 422 `no_recipient` with `GET /api/service/{name}/sessions` in the detail. A new request returns 201. The broker collapses whitespace and stores `[<name> request] <text>` in the service's direct conversation with the session.
- Every adapter takes requests. `duplex mcp` (the bridge tool path: a Claude session or a Codex task) wakes with its fixed line and hands the request over through `bridge_receive` with `from.kind` `service`. The Codex app-server adapter `duplex_codex.py` and `duplex opencode` put message text into turns, so a service's request, and a peer session's message, goes in after a first line naming the sender as not the owner, `[from "<name>" (<agent>), not <owner>]`: the service's name and `service`, or the peer's title and provider, and the owner's display name from registration (`owner_name`), so `not Pat` when the owner is Pat. The name is quoted, and in every part a backslash, quote or bracket is escaped with a backslash and a control or a separator other than the space is written `\u{<hex>}`, so no title ends the line or the bracket or writes a second header. `duplex_proto::contract::framed_turn` and `duplex_codex.framed_turn` write the line, from the same test vectors. Both refuse a user other than the owner, known by `owner_id`. The Codex app-server answers from a turn the request had alone. A proxy endpoint answers from the process created for that delivery. Both set `parent_id` to the request.
- Version floor: registration answers `broker_version`. An adapter takes a service's request only from a broker at `SERVICE_FLOOR` (0.15.6, `duplex_proto::contract::SERVICE_FLOOR`, `duplex_codex.SERVICE_FLOOR`) or newer that names its owner (`owner_id`); from any other it refuses the request `failed`, naming the floor. A broker that names no owner stored a service's request as a user's, so from one the adapter takes a user's message only in a conversation whose detail says `service` null. The broker is upgraded first, then the adapters. The Codex app-server uses workspace-write and no approvals. Proxy executables use their native noninteractive permissions.
- A stopped conversation (below) refuses a new request 409 `stopped`, naming the owner and how it resumes.
- Rate: a request is one wake. The broker wakes the session for it once, and the ladder asks no re-wake for a request: a request left unread is closed `uncertain` when the ladder's close is due, and its record reads `failed`. A service may send one session at most 20 requests in any 3600 seconds, counted from the requests stored, whatever became of them, so the broker asks at most 20 wakes an hour for one service and session. The next is 429 `too_many_requests` with `Retry-After` (seconds until the oldest leaves the window). A repeat is never counted. The count is of the broker's wakes: the `duplex` adapter for a Codex task keeps at most one wake line in the task's queue for all its unread deliveries and may send that line again (Runtime contract, `codex-notice`); such a line names no request and is not counted.
- The request's lifecycle is the broker's, read from its delivery: `queued` (queued), `delivered` (accepted or consumed: with the session, unanswered, exactly the states an answer is taken in), `queued` again while dispatching (handed to the adapter, not yet with the session, so it takes no answer), `answered` (responded), `cancelled`, `failed` (failed or uncertain; an ended request is never queued again, so a re-registration's `uncertain`, which returns any other message to the queue, is final for a request), `expired` (past its answer deadline unanswered, whether or not a sweep has ended its delivery yet; it takes no answer). Only the broker moves a request's delivery to `responded`, when it stores an answer. An adapter's `responded` report on a request with no answer records it `consumed`, delivered and unanswered; on one already answered it answers the delivery unchanged. Every request ends, at the latest at its answer deadline: `answer_by`, set once when the request is admitted, to 24 hours after that (`REQUEST_ANSWER_HOURS`), and moved by no change of state, so a requeue, a re-registration or a held queue never keeps it open. The deadline is the broker's delivery window, fixed rather than `delivery_gone_hours`: the longest a turn holds a delivery anywhere in the broker is the ladder's 12-hour grace for a Codex task whose wake line is in a turn, a Codex app-server turn ends at 30 minutes and the ladder closes an unread delivery at 20 minutes, and a request may first wait behind one of the session's turns, so 24 hours allows one longest turn ahead of it and one for it, and a hung request holds the session's requests behind it for a day at most. The broker's sweep, and a claim before it hands anything out, end every request past its deadline that has not ended, in any state and whether or not its session is live: queued and consumed `failed`, dispatching and accepted `uncertain`, with the reason "no answer by its deadline (<time>): it was <where it was stuck>"; its record reads `expired`, and the session's next queued delivery goes out at its next claim. A request's turn ends with it for the queue. A request goes out only to a session that reads neither busy nor waiting, so its hand-over starts its turn: the claim that hands it out records it (`session_bindings.turn_request`) as not yet seen running; the first busy or waiting reading after that marks it seen running (`turn_request_began_at`), and the first idle reading once it has run, the turn's end, clears it, whatever came between, so a registration or an `unknown` reading between busy and idle never makes the session's next turn the request's. An idle read before the turn ran (the session not yet woken) and an `unknown` reading keep it, a busy reading never names a request, and a registration of the same session keeps it. The turn holds the session's queue until it reads idle or unknown or the request's deadline passes (`request_deadline`, the one its record shows: the ladder's close for a request the ladder closed unread), whichever comes first, however the request ended. An answer does not release it sooner, so the next request never goes into the turn still finishing an answer, and a turn still running at the deadline has outlived the longest turn the deadline allows, so the requests behind it go out instead of expiring queued. The sweep tells the session's adapter once per such turn, with a `delivery.released` event naming the request (`turn_request`) on the queue's head. A turn the session starts after reading idle is its own, and a request waits for it however long it runs. Residual: a session whose request's turn never read busy keeps that request as its turn until it next reads idle after a turn, so its next turn of its own stops holding every queue-mode delivery, a request or not, at that request's deadline; so does a session that reads busy, then `unknown`, then busy with no idle between, since the readings cannot tell one turn from two. An answer after the deadline is refused 422: "request <id> is expired, so it takes no answer (its deadline was <time>)". A turn still working on a request it was handed (accepted or consumed) moves that request's deadline to 24 hours from then with `POST /api/adapter/deliveries/{id}/extend` (binding token), answered `{"delivery_id", "answer_by"}` with the deadline that then holds, but never past 72 hours from when the request was sent (`REQUEST_MAX_OPEN_HOURS`, three answer windows: a turn still extending after three days is a loop, not work); it moves no other request's, and a request queued, ended, already expired or at that last deadline is 409, and so is one handed to a session that declares `rewake` and not yet read, which the ladder closes first; a delivery that is not a request 422. A request's deadline is one function of the clocks that end it (`request_deadline`): its answer deadline, and while it is in flight to a session that declares `rewake`, the ladder's close (hand-over plus the ladder's window, plus the 12-hour grace while a Codex wake line is outstanding). Extend answers it, the record's `answer_by` shows it, and the deadline sweep and the ladder end the request by those same clocks; how long ago the session read it ends nothing. No adapter calls it today, since none holds a turn near 24 hours. Before the deadline these end a request sooner: answered (`responded`); the owner stopping its service's requests (queued `cancelled`, the rest `failed`); its session retired (queued `cancelled`, in flight `uncertain`, read and unanswered `failed`, reason "the owner retired the session"); and a queued or in-flight one when its session has been gone the delivery window (`delivery_gone_hours`), so the deadline extend answers holds while the session stays in contact.
- The record, the answer to both a post and `GET /api/service/{name}/requests/{client_message_id}` (404 for a key the service has no request under): `{"client_message_id", "conversation_id", "message_id", "kind": "direct", "binding_id", "state", "delivery": {"id", "state", "reason"}, "answer": null | {"message_id", "text", "sent_at"}}`, `state` the lifecycle state above.

### Orchestrator role

- `GET /api/service/{name}/roles/ha-management-orchestrator` resolves the current live assignment for an authenticated service. An inactive or unassigned role returns its state and a null binding ID. A service waits for the role to become active before sending.
- `POST /api/adapter/roles/ha-management-orchestrator/transfer` takes `{"binding_id": "<session id>"}` and returns the new assignment. The authenticated current live holder alone can transfer the role, and the successor must be a live Claude or Codex binding. The owner can always assign or clear through the owner API.
- The answer: a session's post in a service's direct conversation answers one request that was delivered to it and is not answered, cancelled or failed (open). With `parent_id` (`reply_to`) it answers that request; a `parent_id` that names no request from that service to the session is 422, and one naming a request that is not open is 422 with its state (an answered one: "the first answer stands"). Without `parent_id` it answers the one open request; with several open it is refused 422 naming each one's id, so the session answers each with `reply_to`; with none open it is 422 `no_recipient`, naming how to reach the owner. A second answer never replaces the first. An answer creates no delivery and wakes nobody; its envelope `to` names the service. A `to` there is refused (a direct conversation's recipient is fixed).
- The owner: `GET /api/conversations` lists every service's direct conversation for the broker's owner, who reads it (detail, events, messages) without being a member; the owner's post there is 403. `POST /api/conversations/{id}/control` `stop` stops the service's requests there: it records `requests.stopped`, cancels the queued ones and fails the ones in flight (a delivery leaves `accepted` only to an end), each with the reason `<owner> stopped <service>'s requests`; while stopped a request is refused 409 `stopped` and an answer is refused 409. `resume` records `requests.resumed`, and the next request is taken. The conversation detail carries `service` (the service's name, else null), from which `duplex` gives the session its rules.
- A service gets no receipt or failure notice (Messages); the record is what it reads.

## Sends that reach nobody

A session's post without `to` goes to the conversation's owner. In a group no session receives it, and the post's answer carries `reaches`, a sentence saying the owner alone reads it in the panel and how to reach a session. Where nobody would read it, the broker refuses it with 422 `no_recipient` and a detail that names the sessions the caller can address there (`Title (id)`) and how to reach the owner: in a service's notices conversation, and in a task's conversation, where the detail also names the task tools. A notices conversation takes no `to` at all. A group or the owner's direct conversation is unchanged: a post without `to` reaches the owner.

## Lost token

- One `duplex mcp` serves a session on a machine. Before it registers, it takes an exclusive lock on `<provider>-<key>.lock` beside its token file. It records its process ID in `<provider>-<key>.holder`, which remains readable on Windows while the lock is held, and removes it before releasing the lock. A second adapter for the same session that its client has not called (a shell in the session that starts `duplex mcp`, say) is refused with an error naming the lock and the holder and never registers, so it never rotates the token under the adapter that serves the session.
- The process the session's client calls serves it. A host can start a new adapter for a session and keep the old one alive without calling it (the Codex app-server did on 2026-12-04, and does not close the old one's stdin), so a tool call (`bridge_register` included) in a process that does not hold the lock writes its process id to `<provider>-<key>.takeover` and waits up to 10 s; the holder looks for a request at each watch (every 2 s), removes it and lets go, and the caller takes the lock and registers with the stored token. The holder's lease ends with that registration, and it registers again only once it is called or the lock is free. A holder that does not let go in time leaves the caller refused, the request withdrawn. What the old lease had in flight and unread goes back to the queue for the new one (Delivery admission).
- The token file is written whole (a temporary file, mode 600, renamed over it). Registration presents the stored token first and the one in memory after it, so a token another process rotated and stored wins over a stale copy.
- When every token it holds is refused with 409, the adapter asks once per process at `POST /api/adapter/recover` (enrollment token) `{"provider", "native_id"}`. The broker posts one notice (idempotent per binding and lease) into the owner's `Duplex broker` conversation naming the session and how to release it, and answers `{"binding_id", "state": "requested" | "released", "notified", "holder_live", "owner_name"}`; it changes no token, lease or delivery, so the request can never take a binding. A session with no active binding is 404. Once the owner releases the session, the adapter's next registration takes it, and `bridge_status` shows the request (`recovery`) until then. A broker without the route (404 or 405) leaves the adapter refused as before.

## Codex app-server adapter

- Delivery classes: one classification at the claim (`_turn_text`): the owner's message (a user with the registration's `owner_id`) and a broker notice are put into a turn by their mode as sent; a service's request and a peer (binding) message are put in after the first line `[from "<name>" (<agent>), not <owner>]` (Service requests); a user other than the owner is refused `failed`, and so is a request from a broker below the floor. Task-kind notices never reach it (admission).
- One turn, one conversation: a delivery joins the running turn (`auto`, `steer`) only when every delivery on it is from its conversation and neither it nor they are a request (`joins`); otherwise `auto` waits for a turn of its own and `steer` is refused `failed` with the reason. At the turn's end, `one_conversation` keeps the answer to one conversation as a second guard: the first there that is not a request, or a request that had the turn alone; every other delivery on it fails with the reason.
- Replies reconcile: the waiter is attached before the broker is told `accepted`; a turn posts one reply, under the first delivery that rode it in the conversation it answers, and every delivery of that conversation that rode it becomes `responded` on that post; a reply's `client_message_id` is derived from that delivery's id (`reply-<delivery id>`), so a retry cannot duplicate it; state changes and the reply post retry with backoff until the broker acknowledges or answers a terminal error; on start, the adapter reconciles every delivery the broker lists as dispatching or accepted to it against the app-server's thread and turn state.
- Reply outcome: posting a reply has an explicit outcome; the delivery is marked responded only on a confirmed post; a refused reply fails the delivery with the broker's reason, and the sender gets the normal failure notice. The session adapter shows a refused reply to the replying session as a refusal.
- Turn-state ownership: the turn reading (`state`, `waiting_for`, `seq`) and the adapter state it is taken from, a thread's `active`, `idle`, `ended` and `seq`, are written by the one handler (`_on_event`); every other read, every reading taken and every `seq` reset happens under the thread's `handling` lock, after the handler has taken every input received, except the residual below. A test fails on any other touch not on its allowlist.
- Registration: the broker's reset and the adapter's are one step under the lock. Every reading taken before the registration was sent before it, and every input received is handled after the reset and counted from 1, so no reading taken before a registration is applied over one taken after it.
- A run's `status`, `timeout` from `_watch` included, decides a delivery's outcome and answer and never a reading.
- Residual: the adapter chooses a send mode's route from the turn its claim handled, so the turn can end between the read and the request reaching the app-server. The app-server's refusal is the authority: a refused `turn/interrupt` is suppressed and the wait for the turn's end goes on; a refused `turn/steer` becomes a new turn after the ended one for `auto` and fails the delivery with its reason for `steer`.

## Proxy endpoints

- A binding declaring `capabilities.proxy_only: true` accepts group posts and authenticated service requests. The owner cannot open a direct conversation with it or post in a previously opened one. A registration that changes an existing binding to proxy-only fails any incompatible deliveries still queued. The broker returns `proxy_only_supported: true` in registration. The adapter requires that contract before claiming.
- Group posts use the broker's existing fan-out. A proxy reply names the input as `parent_id`, uses `reply-<delivery id>` as `client_message_id` and has no binding recipients. The broker validates that the parent was accepted by the proxy, writes one reply and moves the delivery to `responded` in the same transaction. The same key returns the original reply. A second key for the answered input is refused. Service replies use the existing service request contract.
- The worker keeps the delivery and its outcome until the broker acknowledges a reply or records failure. It starts the backend after confirming `accepted`, once per delivery. A lost reply acknowledgement is retried with the same key and text. On restart the broker closes the previous lease's in-flight deliveries without replaying a backend call.
- `duplex opencode` runs the configured OpenCode CLI with a fresh in-memory session and JSON output, or a configured one-shot command that reads one prompt and writes one answer. Each process sees only its delivery's input and has a 120-second deadline. The child environment is allowlisted. The real broker fixture runs both backends, with fake executables and no model calls. See [proxy configuration](opencode.md).

## Runtime contract

A new Claude Code or Codex release is used as it is. The adapter rests on a fixed list of named clauses in each runtime, and each clause has a check; only a clause that fails on a release is a breach, which the broker logs and flags to a session that can fix the adapter. A newer release whose clauses hold shows as "unreviewed, contract passing", with no warning.

| clause | what the adapter rests on | checked |
|---|---|---|
| `codex.queue.flags` | `codex queue --help` lists `--thread`, `--message` and `--resume`, and a wake is not refused as an unknown argument | at start (the help text), and on every wake |
| `codex.queue.stderr` | a failed `codex queue` that is not an argument refusal is reported as a fault | on every wake |
| `codex.queue.drains` | the notice a wake sends is taken by a turn: the thread's next `task_complete` is followed by a queue turn within 120 s | at run time only: a notice Codex's queue still holds after the thread sat idle for 120 s is a breach, its evidence the notice time, the turn end and the thread; only samples that read the line in Codex's queue count, sample by sample, so a sleeping machine adds none, and where the queue cannot be read the clause is not judged |
| `codex.rollout.turn_events` | a user line in the rollout (a `response_item` message with role `user`; 0.172.0 writes no `user_message` event) is followed by a turn event | at start (history), and at run time: a user line outside a turn with no turn event for 10 minutes is a breach |
| `codex.rollout.rate_limits` | the `token_count` `rate_limits` snapshot has the shape the usage-limit reset reads | by replay of its fixture only; no check runs in a session |
| `claude.inbox.accepts` | Claude Code gives its MCP server the session's inbox (`CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_MESSAGING_TOKEN`), and the pipe or socket exists | at start (the pipe is found by listing `\\.\pipe\`, never by connecting), and on every wake |
| `claude.record.status` | the session record's `status`, once written, is `busy`, `shell`, `idle`, `waiting` or `blocked` | at start (the session's registry record) and on every sample; the adapter leaves a missing record, and a record with no `status` yet, unchecked |
| `claude.transcript.turn_end` | a turn's end is marked in the transcript | at start: a history with two typed prompts needs the turn between them marked ended |
| `claude.transcript.limit` | a usage-limit failure is the line `limit-detection` reads | by replay of its fixture only; no check runs in a session |

A clause is judged by up to two checks, and the broker keeps what each saw apart. The start check is a probe or the history of the session at registration (`codex.queue.flags`, `codex.rollout.turn_events`, `claude.inbox.accepts`, `claude.record.status`, `claude.transcript.turn_end`); the run check is a wake or a sample (`codex.queue.flags`, `codex.queue.stderr`, `codex.queue.drains`, `codex.rollout.turn_events`, `claude.inbox.accepts`, `claude.record.status`). The adapter's own record of a clause is its latest verdict from either check; what it sends is by check: start results go in the registration, run results to `POST /api/adapter/runtime`, and a clause with no run check is never sent there.

The Codex reader reconstructs lifecycle state from the complete rollout in bounded batches before following new lines. A user line inside a long running turn is steering, even when the start is more than 4 MiB back. A newly discovered or replaced rollout begins a fresh reconstruction; rejected or oversized records leave the turn unknown until a later authoritative lifecycle boundary. Only complete evidence of an absent start can breach `codex.rollout.turn_events`. Historical state is folded independently of effects: old notices, answers and usage-limit failures do not replay.

The broker owns one more clause, `delivery.wake_to_read`: a woken session reads its delivery. `crates/duplex/duplex-compat.json` names, per runtime, the version each clause was last verified on (`clauses`), and `crates/duplex/tests/fixtures/replay` holds a fixture per clause.

- Host: `duplex mcp` knows its host only by the host's own mark. Claude Code sets `CLAUDECODE=1` in its MCP servers' environment. Codex gives them a fixed set of system variables and none of its own (measured on the Codex desktop app 26.1111), so a Codex host is a parent process named `codex`. Neither is inferred from the other's absence; an unidentified host reports nothing and `bridge_register` refuses it.
- Probes: a probe that runs a binary and did not end cleanly (it could not start, timed out, exited non-zero, or printed text that is not UTF-8) is a `fault`, never an observation. Only a clean exit-0 help text of a known version is cached, per binary path and version, in `~/.duplex-chat/probes.json`.
- Verdicts: `pass`, `breach` (the runtime no longer does what the clause says) or `fault` (it failed for another reason, such as a closed thread). Evidence is `observed` (a fixed description), `exit` and `text` (what the runtime printed, redacted, at most 300 characters).
- Registration carries `adapter.contract`: per clause of the session's runtime, `{"verdict": ..., "evidence"?: ...}` from the start check, or `"unchecked"` where it has none (`codex.queue.stderr`, `codex.queue.drains`, `codex.rollout.rate_limits`, `claude.transcript.limit`) or nothing was judged. The history a reader began with is given once, to the registration; it is never repeated as a run-time report, and a first run-time pass is sent even when the start check passed, since a pass counts only toward a breach of its own check.
- A Claude adapter includes `adapter.claude_frontend` when its own session record identifies Desktop (`claude-desktop` with a Desktop host session ID) or the standalone CLI (`cli` without a Desktop host session ID). The Sessions panel labels the connection, and `bridge_status` shows the field alongside the runtime version. Older adapters and unrecognized launchers keep the generic Claude label. Both connections still use the Claude provider and its inbox.
- `POST /api/adapter/runtime` (binding token) `{"clause", "verdict", "evidence"?, "delivery_id"?}` reports a run-check verdict, only for a clause with a run check; the answer is `{"breach": <the live run-check breach of that clause as the broker shows it, or null>, "requeued": bool}`. A wake that breaches a clause sends its `delivery_id`, and the broker puts the delivery back in the queue (`requeued: true`) instead of failing it when the report leaves the session held; the adapter trusts `requeued` only on a report that carried a delivery id. A fault is reported, the wake is tried again, and the delivery then ends `failed` as before. A pass is sent only when the clause's last report was not a pass; the record resets at each registration. A 404 or 405 (an older broker) stops reports for 10 minutes and the delivery fails as before.
- A wake reports every clause it exercises. A Codex wake exercises `codex.queue.flags` and `codex.queue.stderr`: a clean exit passes both (the stderr fault check still applies), an argument refusal is a flags breach and a stderr pass, and any other failure is a stderr fault and says nothing of the flags.
- Outbox: a run-time verdict stays in the adapter until the broker accepts it with a 2xx. A failed post, the retry window after a 404 or 405, and a session not yet bound keep it, one verdict per clause (the newest), and every watch sample sends what is still waiting. A verdict the broker refuses for good (409 or 422) is dropped and logged once, and the verdicts after it are still sent. A pass that repeats the clause's last verdict is not sent. `bridge_status.runtime_unsent` counts what waits.
- A Codex client can call `bridge_listen` every six seconds with its native `thread_id` and current `binding_id` during a busy turn. The local result gives the pending count and change sequence. It contains no body or sender. The adapter checks that this process already serves that exact thread and binding. Listening never takes the binding over or marks mail read. With an active listener, an automatic delivery stays `dispatching` until `bridge_receive` confirms receipt or a queue wake succeeds. The adapter falls back on its next watch sample if the turn stops, the listener has been silent for 15 seconds or the delivery has waited 25 seconds. Polls never extend the read deadline. Explicit queue mode, idle sessions, older clients and other hosts retain their original wake behavior.
- A Codex task has at most one wake line in its queue. The notice names no message and tells the agent to read its inbox before deciding whether a reply is needed. The watcher recognizes both the current and previous notice text. The adapter models the line apart from the session's unread deliveries: the line is queued from a successful `codex queue` until a turn takes it (a rollout user line matching either notice text, or a `task_started` with `turn_trigger` `queue` after it), then taken until that turn ends. Each sample reads Codex's own queue store (`~/.codex/queue_1.sqlite`, table `queued_items`, read only) for a row of the thread whose text matches either notice: Codex can drop a queued line with no turn taking it (the desktop deletes or edits queued lines; on 2026-12-02 one went mid-turn), and a line the store has not held for 30 s with no turn shown taking it is lost: it ends, with the reason in `last_error`, so the next sample sends a new one for the unread deliveries. The 30 s cover a turn that starts, and the row that goes, before the rollout shows its line. A store that cannot be opened, lacks the table or holds a row of an unknown shape says nothing, and the line stays outstanding as before. A read leaves the queue intact. When the client retires a matching reminder after a confirmed read and no pending deliveries remain, the watcher drops its record without reporting a lost wake. While one is queued or running no other wake line goes out: a delivery claimed meanwhile is `accepted` with the reason `queued` and nothing is sent, and a re-wake the ladder asks for is declined (`ok: false`). The wake is derived from both: when a session has unread deliveries and no line is queued or running, a line goes out. A sample sends it when a taken line's turn ended, or a send failed (tried again after 30 s), at most twice between the session's reads; a delivery just claimed and a ladder re-wake send one whatever the count, so a failed send is retried and the ladder bounds it. The adapter reports each delivery behind a taken notice to `POST /api/adapter/deliveries/{id}/taken` (a `delivery.taken` event, once; 409 for a delivery not `accepted`). A `bridge_receive` reads the delivery it was woken for and then claims and reads each delivery the broker hands out behind it, up to 200, so one read drains the queue; deliveries still waiting after it (put back for a full reply) get a line when none is queued. `codex.queue.drains` is the run check on it: a line Codex's queue still holds after the thread sat idle for 120 s is a breach, reported once; a taken line passes it. The count adds the seconds between consecutive samples that read the line in the store, a gap longer than three sample periods adding only that, and restarts when a turn runs or a sample misses the line; with the store unreadable nothing is counted. The breach is an inference from absence, so the broker takes it as a guess (see Inferred clauses).
- `POST /api/adapter/unbound` (enrollment token) `{"provider", "runtime_version", "adapter_version", "clause", "verdict": "breach", "evidence"}`: a host that cannot bind reports the start-check breach that stops it, once per process. Today that is a Claude host without a usable inbox (`claude.inbox.accepts`, the evidence naming the missing variables), its runtime version read from the session record of its parent process. A Grok host whose MCP server has no usable `GROK_SESSION_ID` reports `grok.mcp.session_env` (Agent runtimes by pull). A 404 or 405 drops the report.
- A delivery that ends `failed` on a wake carries only its reason text: the state route (`StateIn`: `state`, `native_turn_id`, `reason`) has no structured field for the failure's kind.
- `GET /api/adapter/binding` adds `runtime_breaches`, the live breaches (open or fixed) on the binding's runtime version, each as the broker shows it (`id`, `clause`, `check`, `source`, `state`, `transitions`, `adapter_version`, `fixed_in`, `reporters`, `closed_by`, ...), and `runtime_hold`: null, or what holds this session, `{"kind": "floor", "floor_id", "clause", "min_adapter"}` or `{"kind": "breach", "breach_id", "clause"}`. A broker before them omits the keys.
- `bridge_status.runtime_contract` shows per runtime its version, `built_against`, `standing`, each clause's last verdict, `open_breaches` and `fixed_breaches` (the broker's list split by this adapter's own version, or `unknown: the broker does not report them` from an older broker). A breach stands, in `open_breaches`, while it is open, or fixed in an adapter newer than this one; one fixed in this adapter's version or an older one is in `fixed_breaches` and is no breach for this session. A breach the adapter has not seen itself still sets `standing` to `contract breached` with a warning; a fixed one names the adapter that fixes it. `bridge_status.runtime_hold` is the binding's `runtime_hold` with a `reason` in words (`unknown: the broker does not report it` from a broker that omits it); the session's messages wait queued until the hold ends.

The broker's side, in `duplex_broker/src/duplex_broker/runtime.py`:

- A breach is one clause failing on one runtime version as one check saw it: `check` is `start` (registration probes and `/api/adapter/unbound`) or `run` (run-time reports, and the broker's own sweep). There is at most one live breach per runtime, version, clause and check (table `runtime_breaches`, with its `source`). Evidence opens it and a repeat counts on it. A pass counts toward, fixes or closes a breach only from the check that saw it.
- One transition function owns the lifecycle: `open`, `fixed` (in `fixed_in`) and `closed`, and `fixed` back to `open`. Each transition increments the breach's `transitions`, appends `runtime.breach_opened`, `_fixed`, `_reopened` or `_closed` and posts one line to the owner's `Duplex broker` conversation with client id `breach:<id>:t<n>`, so a retried transition posts once.
- Hold: only the adapter's own breach verdict holds sessions: a run-time report, a probe at registration, or an unbound report. A hold is computed, never stored (there is no holds table): a certain breach holds the session that reported it, and every session on that runtime version once a second session confirms the same clause from the same check; either way only an adapter no newer than the newest that showed it is held. A held session's messages wait queued: its claims hand nothing over.
- Advisory: faults on two sessions of one version, failed reads correlated by version, stale busy records and a `codex.queue.drains` breach are guesses. They are logged, posted and flagged, and hold nothing; an adapter's own verdict later makes such a breach certain.
- Fix: the first adapter newer than the newest that showed an open breach, passing the clause in the breach's own check, marks it `fixed` in its version (`fixed_in`) and sets the adapter floor for that runtime version and clause (table `adapter_floors`). A session on that version with an adapter below a floor is held at registration and at claim whatever the breach's state; one at or past it is released. An older adapter showing the clause counts on the breach without reopening or flagging it; an adapter at or past the fix showing it again reopens the breach. A fixed breach is flagged no more, and it closes once no live session (a stream open, or a claim within 90 seconds) runs an adapter below the floor. The floor stays until the owner drops it, so a later session on an old adapter is still held.
- Closing otherwise: a start-check pass of the same adapter closes a probe breach, 3 run-check passes from 2 sessions or 3 reads from 2 sessions (`delivery.wake_to_read`) close one, or the owner does (`POST /api/runtime/breaches/{id}/close`; `GET /api/runtime/breaches` lists the live ones, `all=1` every one). `GET /api/runtime/floors` lists the floors and `DELETE /api/runtime/floors/{id}` drops one.
- Dominance: one predicate, `dominates(sighting, breach)`, decides which sighting may move a live breach. It holds when the sighting is certain (the adapter's own verdict or its probe, never a guess), is of the breach's own check, and comes from an adapter at or past the breach's reach: the newest adapter that showed it, or, once fixed, the fix. A pass fixes or closes a breach only when it dominates, a sighting confirms it (becomes a reporter) and raises the newest adapter that showed it only when it dominates, and a fixed breach reopens only to a dominating sighting. A guess never sets or raises a floor or that adapter; a pass that dominates a breach opened by guesses closes it, with no floor. An older adapter's pass, start or run, changes nothing.
- Episodes: a breach that reopens after its fix is a new episode (`episode` on the row, in every transition's event payload): its reporters, sessions and evidence are those of the sighting that reopened it, so the sessions of the first episode confirm nothing for the second.
- Notice and the ladder: a session whose claim says its line is outstanding (queued, or in the turn that took it) is asked for no re-wake while it is, and its deliveries are not closed unread while it is, for up to 12 hours past their close time (a Codex turn can run for hours). A claim that says no line is outstanding lets the ladder ask and close as usual; the adapter answers a re-wake with a new line when none is queued. The adapter sends no new line for the delivery that follows, since its line is still outstanding.
- Inferred clauses: a breach of `codex.queue.drains` is an inference from absence (a turn that did not come), so the broker records it as a guess even when the adapter reports it: it is logged, posted and flagged, holds no session, confirms no reporter, and one pass from an adapter at or past the version that showed it closes it, with no floor.
- The registration's breach step runs inside the registration transaction under a savepoint: an error in it rolls back only that step, is logged, and the registration still succeeds.
- Faults, run-time passes and the unbound-report rate limit (one counted report per provider, version and clause a minute) live in the broker's memory; a restart forgets them.
- Flag: an open breach goes to one live session of the other provider (a Codex breach to a Claude session, and the other way), the configured orchestrator first, matched against any component of the session's workspace path, else the newest claim; a held session is not a candidate. With none, it goes to the owner. The flag's `client_message_id` is `breach:<id>:<binding>:<n>`. An unbound-only report is described as a startup warning. A failed delivery is retried. A timed reminder waits 6 hours and needs a newer observation or a session recorded on the breach that is still live on that runtime version. After 3 flags the next eligible reminder goes to the owner once (`breach:<id>:escalated`). The report stays available for triage.

Departures from the design, as built: the requeue rides on the run-time report's `delivery_id`; a Codex user line is the `response_item` with role `user`; the adapter leaves a missing Claude record unchecked; `claude.transcript.turn_end` is judged on a history of two prompts; a Codex host is known by its parent process, since Codex sets no variable of its own; the flag's client id names the recipient binding; the orchestrator is matched on any path component; correlated faults and sweep findings are advisory; a fix raises an adapter floor instead of narrowing a stored hold, and the check a result came from decides what it counts toward. Silence detection and the rejoin request were removed after review found their premise false.

## Schema and version

Schema 21 adds `session_bindings.turn_request_began_at`, null for every binding at the upgrade, so a session in a request's turn then has it marked running by its next busy or waiting reading, a claim's included (Service requests). Schema 20 adds `session_bindings.turn_request` and gives each session busy or waiting at the upgrade the last request handed to it (by its `dispatching` event) when that reading began after the hand-over, ended or not (Service requests). Schema 19 ends the open deliveries of notices from before schema 16 and clears their `answer_by` (Notices). Schema 17 adds the actor kind `service` (the `conversation_members.member_kind` and `messages.actor_kind` CHECKs rewritten in place) and moves each message, membership and event of a named service from `user` to it, envelope parties included. Schema 16 adds the conversation kind `notices` (its CHECK constraints rewritten in place), `conversations.read_seq` and the index `one_notices`, and moves service-owned direct conversations to it. Schema 15 adds `runtime_breaches`, `adapter_floors`, `deliveries.runtime_version` and the index `deliveries_by_end`. Schema 14 widened the binding provider CHECK to admit `opencode`. The broker, `duplex` and `duplex-waker` share one release number (`__init__`, `pyproject.toml`, `config.yaml`, `CHANGELOG.md` and the crates move together; `test_version.py` checks the broker's). The `duplex` adapter's own version and the Claude Code and Codex releases it was reviewed against are in `crates/duplex/duplex-compat.json`; registration carries them, and the broker reads an adapter older than the newest active one as behind. Registration answers the broker's own release as `broker_version`, from which the adapters keep the service floor (Service requests).

## Clause coverage

A change to this contract reaches every implementer, because each clause an implementer must meet is listed here with the implementers it binds, and each (clause, implementer) pair names the test that proves it. A clause that does not bind an implementer says why (`n/a: <reason>`). Rules that only the broker enforces are not clauses here; the broker's own tests hold them.

`tools/contract_coverage.py` checks this section: it exits 1, naming the pair, when a clause has an implementer with no row, when a bound pair names no test, when a named test function is not in its file, when a named test is marked `xfail`, when a named Python test's own body calls `pytest.skip`, `pytest.xfail` or `pytest.importorskip` and its row does not give the reason as `` `<test>` (runtime skip: <reason>) ``, or when no test a bound pair names runs unconditionally. A test that may not run (a pytest `xfail`, `skip` or `skipif` mark on it, its class or a `pytestmark` that covers it; one of those calls in its own body; a Rust `#[ignore]`) can be named beside one that always runs, never alone.

```
python tools/contract_coverage.py
```

The check reads source; it neither collects nor runs tests. These are its limits, and a test that may not run for one of them passes it: `pytest.skip()` or `pytest.xfail()` called in a fixture the test uses (only the test's own body is read); marks added by conftest hooks; Rust `#[cfg]` gating that compiles a test out (a test of the Windows named pipe is compiled only on Windows, and of the Unix socket only elsewhere).

The broker's pytest (`duplex_broker/tests/test_contract_coverage.py`) runs the check on this tree. A test is `<path>::<function>` from the repository root. A new clause gets its id and its rows here in the change that adds it; a new implementer gets a row in every clause.

### Implementers

| implementer | what it is |
|---|---|
| `duplex-claude` | `crates/duplex`, `duplex mcp` in a Claude Code session: the inbox wake |
| `duplex-codex` | `crates/duplex`, `duplex mcp` in a Codex desktop task: the `codex queue` wake |
| `codex-app-server` | `adapters/codex/duplex_codex.py`, on its own `codex app-server` |
| `opencode` | `crates/duplex`, `duplex opencode` (or `duplex-opencode.exe`): one-shot proxy endpoints |
| `waker` | `crates/duplex-waker`, the Windows service that starts closed sessions |
| `flow-runner` | `crates/duplex`, `duplex flow runner`: runs the checks of owner-approved flows on its host (Flows) |

### Clauses

| clause | binds | rule |
|---|---|---|
| `send-modes-declared` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | Registration declares `capabilities.send_modes`: Claude session `auto, queue, steer`; Codex desktop task and proxy endpoints `auto, queue`; `duplex_codex.py` all four (Send modes). |
| `mode-routes` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | Each declared mode takes its route: the inbox for the Claude session; `codex queue --resume` for the desktop task; `turn/start`, `turn/steer` with `expectedTurnId`, or `turn/interrupt` then `turn/start` for `duplex_codex.py`; one fresh process per proxy delivery (Send modes). |
| `mode-at-delivery` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | A mode the adapter cannot do now (never declared, or steer while idle) ends the delivery `failed` with a reason naming the modes it supports (Send modes). |
| `tasks-capability` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | An adapter declares `capabilities.tasks: true` exactly when it acts on task notices: `duplex` does, `duplex_codex.py` and `duplex opencode` do not (Delegated tasks). |
| `task-notice-policy` | `duplex-claude`, `duplex-codex` | A task notice's `policy.rules`, and a flow notice's (`task_rework`, `flow_notify`, `flow_ended`), says its text is a peer's and grants nothing beyond the owner's grant, and names the tools to use (Delegated tasks, Notice tool names, Flows). |
| `task-tools` | `duplex-claude`, `duplex-codex` | The adapter offers `bridge_task_*` and `bridge_send` with `mode`, checks every argument against the adapter API's bounds before it acts, and calls the broker's task routes (Adapter API, Notice tool names). |
| `turn-state-source` | `duplex-claude`, `duplex-codex`, `codex-app-server` | Turn state comes from the runtime's own record: the Claude session record (`blocked` is `waiting`), the Codex rollout (`task_started` busy; `task_complete` and `turn_aborted` idle), the app-server's `turn/start` answer and turn notifications for `duplex_codex.py`. Codex never reports `waiting` (Turn state). |
| `wait-kind-closed-set` | `duplex-claude`, `duplex-codex`, `codex-app-server` | `waiting_for` is null or a kind from a closed set matching `^[a-z][a-z0-9_]{0,39}$`, never prompt text or tool input (Turn state). |
| `turn-reading-seq` | `duplex-claude`, `duplex-codex`, `codex-app-server` | Every reading carries `seq`, raised with every reading in the order the readings are taken, and from 1 again after each registration; a reading taken before a registration is never applied over one taken after it (Turn state, Codex app-server adapter). |
| `turn-no-cache-claim-carries-reading` | `duplex-claude`, `duplex-codex`, `codex-app-server` | The adapter keeps no copy of what it last reported: it sends every observed change, reports again after registration, and every claim carries the current reading. The turn state is touched only by the adapter's one handler or under the lock its readings are taken under (Turn state, Codex app-server adapter). |
| `delivery-classes` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | Text from anyone but the owner never enters a turn as the owner's. `duplex` hands over text through `bridge_receive`. `duplex_codex.py` and the proxy worker prepend the escaped sender line to service and peer text and refuse users other than the owner. Proxy admission allows group posts and authenticated service requests (Service requests, Codex app-server adapter, Proxy endpoints). |
| `reply-outcome` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | A delivery is marked `responded` only once the broker confirmed the reply post; a refused reply never marks it, and its reason reaches whoever can act on it: the sender through the failure notice for `duplex_codex.py` and `duplex opencode`, the replying session as a refusal for `duplex` (Codex app-server adapter). |
| `reply-reconcile` | `codex-app-server`, `opencode` | A Codex turn answers one conversation and a service request has a turn of its own. A proxy delivery has its own call and one parented answer. Reply posts retry under the original delivery ID (Codex app-server adapter, Proxy endpoints). |
| `proxy-call` | `opencode` | A proxy endpoint runs each delivery in a new process and reads only its answer. Broker admission refuses owner directs (Proxy endpoints). |
| `child-env-allowlist` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `waker`, `opencode` | Every process an adapter or the waker starts gets an environment built from an allowlist of named non-credential variables (Child environments). |
| `limit-detection` | `duplex-claude`, `duplex-codex` | A usage-limit failure is a Claude transcript line with `isApiErrorMessage: true` and `error: "rate_limit"` (run id its `uuid`, failed at its `timestamp`), or a rollout `task_complete` with `error.codex_error_info == "usage_limit_exceeded"` (run id its `turn_id`); a line written before the adapter started is history (Usage-limit resume). |
| `limit-report` | `duplex-claude`, `duplex-codex` | A failure is posted once per run to `POST /api/adapter/limits` with `run_id`, `source`, `matched` (at most 300 characters), `failed_at` and `reset_at` (Usage-limit resume). |
| `limit-answered-skip` | `duplex-claude`, `duplex-codex` | A later Claude `user` line that is neither a tool result nor `isMeta`, or a later Codex `task_started`, skips the resume ("answered") (Usage-limit resume). |
| `reset-civil-time` | `duplex-claude`, `duplex-codex` | A reset text's civil time is checked part by part (a date that exists, hour 1 to 12 with AM or PM, minute 0 to 59) and refused when out of range; the reset is the first such instant after the failure, in the text's zone or, with none (Codex always), the machine's local time (Usage-limit resume). |
| `reset-folds` | `duplex-claude`, `duplex-codex` | A repeated hour names both of its instants and the first after the failure is taken; a time a clock change skips is refused, never moved (Usage-limit resume). |
| `reset-codex-snapshot` | `duplex-codex` | A Codex reset is read first from the latest `token_count` `rate_limits` snapshot whose `limit_id` is `codex` (another bucket never replaces it) with a window at `used_percent >= 100` and a `resets_at`, else from the message (Usage-limit resume). |
| `waker-acts-on-listed` | `waker` | The waker holds only its own token and never shows it, acts only on a listed request, and does nothing while the broker is unreachable (Waker). |
| `waker-liveness` | `waker` | A Claude session counts as closed only when its records folder was read cleanly, no live record holds it and no running `claude.exe` names it; any read error skips the start with `ok: false`; the check runs again just before the launch (Waker). |
| `waker-run-exclusion` | `waker` | While its child runs, the waker watches for another `claude.exe` naming the session, kills its child at once on one, and reports `ok: false` (Waker). |
| `waker-reports` | `waker` | Every start report carries `report_id` `<request id>:<waker start ms>:<n>`; a request's reports go in order from a queue never replaced; a 4xx drops only that report (Waker). |
| `runtime-breach-report` | `duplex-claude`, `duplex-codex` | The adapter checks its runtime's clauses at start and carries the verdicts in registration (`adapter.contract`); at run time it judges every wake and reports a breach or fault to `POST /api/adapter/runtime`; a breached wake sends its `delivery_id` and is requeued, never failed, and a broker without the route gets the delivery failed as before (Runtime contract). |
| `runtime-unbound-report` | `duplex-claude` | `duplex mcp` knows its host only by the host's own mark (`CLAUDECODE=1` for Claude Code, a parent process named `codex` for Codex); a Claude host without a usable inbox reports its `claude.inbox.accepts` breach to `POST /api/adapter/unbound` once, tolerating 404 and 405, and an unidentified host reports nothing (Runtime contract). |
| `runtime-outbox` | `duplex-claude`, `duplex-codex` | A run-time verdict stays queued in the adapter until the broker answers 2xx; a failed post, a retry window or an unbound session keeps it, and the next watch sample sends the newest one per clause; a verdict the broker refuses for good is dropped and logged once, and the clauses after it are still sent (Runtime contract). |
| `title-follows-rename` | `duplex-claude` | A session renamed in its runtime is renamed at the broker through `POST /api/adapter/title`, never by registering again; the name comes only from the session's own record, is compared with the title last sent and not with the broker's answer, and is read on the monotonic clock; a failed call keeps the binding and is tried again, a broker without the route (404 or 405) is asked again after 10 minutes, and a runtime name registration refuses leaves the session registered by its fallback title, renames still followed (Session titles). |
| `title-form` | `duplex-claude`, `duplex-codex`, `codex-app-server`, `opencode` | Every title the adapter sends is in the one title form: `title_form` for `duplex`; a file's title out of the form is refused at load with the entry and the rule, never rewritten, by `duplex opencode` and `duplex_codex.py`, whose rule is the broker's; a blank `bridge_register` title takes the default (Session titles). |
| `title-refused` | `duplex-claude`, `codex-app-server` | A title the broker refuses has a defined, logged outcome: `duplex mcp` registers with its fallback title and keeps following renames; `duplex_codex.py` logs a final 4xx with the broker's detail and stops serving that thread, and logs and retries 408, 429 and 5xx (Session titles). |
| `name-case-fold` | `duplex-claude`, `duplex-codex` | A recipient name is compared with the conversation's active members' titles by Unicode full case folding, the broker's `str.casefold` (Session titles). |
| `one-adapter-per-session` | `duplex-claude`, `duplex-codex` | One adapter process serves a session on a machine: a second its client has not called is refused by the session's lock before it registers; the one its client calls takes the lock over, and the holder lets go at its next watch; registration presents the stored token before the one in memory; a session whose every token is refused asks the owner through `POST /api/adapter/recover` and registers again only once released (Lost token). |
| `notices-on-demand` | `duplex-claude`, `duplex-codex` | Notices are read only when the session asks (`bridge_notices`), never woken for; a sender's name outside the broker's service name form is refused before any call (Notices). |
| `codex-notice` | `duplex-codex` | A Codex task has at most one wake line in its queue, naming no message; the line is modelled apart from the unread deliveries (queued, taken by a turn, gone when that turn ends) and a read does not clear it; while one is queued or running deliveries wait `accepted` as `queued` and no line goes out, a ladder re-wake is declined, a `bridge_receive` drains the queue the broker hands out behind it, a line that ended with its turn, or failed to send, is sent again for unread deliveries (a sample at most twice between reads; a claim or a ladder re-wake whatever the count), and one still queued after the thread sat idle for 120 s of counted samples breaches `codex.queue.drains` (Runtime contract). |
| `flow-tools` | `duplex-claude`, `duplex-codex` | The adapter offers `bridge_flow_propose`, `bridge_flow_start` and `bridge_flow_status`, checks their arguments before it acts, and offers no tool that approves a flow, decides a gate or runs a check (Flows). |
| `flow-check-approved` | `flow-runner` | The runner runs a check only from a claim whose definition is approved (or retired), whose canonical text hashes to the digest the owner approved, and whose step is a check for the runner's own host, reading the command from that text alone; any other claim is refused to the broker and nothing runs (Flows). |
| `flow-check-exec` | `flow-runner` | A check runs as its argv without a shell, in its cwd, with only the variables its definition names (never the runner token), and is killed with what it started at its timeout; its exit code and the redacted end of its output, at most 64 KiB, go back (Flows). |
| `flow-runner-token` | `flow-runner` | The runner reads its token from `DUPLEX_FLOW_RUNNER_TOKEN` or a file, never from its arguments (Flows). |

### Coverage

| clause | implementer | test |
|---|---|---|
| `send-modes-declared` | `duplex-claude` | `crates/duplex/src/identity.rs::the_modes_a_participant_takes_and_whether_its_wake_confirms` |
| `send-modes-declared` | `duplex-claude` | `crates/duplex-proto/src/contract.rs::registration_declares_the_modes_and_what_the_adapter_reports_and_acts_on` |
| `send-modes-declared` | `duplex-codex` | `crates/duplex/src/identity.rs::the_modes_a_participant_takes_and_whether_its_wake_confirms` |
| `send-modes-declared` | `duplex-codex` | `crates/duplex-proto/src/contract.rs::registration_declares_the_modes_and_what_the_adapter_reports_and_acts_on` |
| `send-modes-declared` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_registration_declares_the_send_modes_and_reports_idle` |
| `send-modes-declared` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `send-modes-declared` | `opencode` | `crates/duplex/src/opencode/session.rs::proxy_modes_and_sender_classes_are_checked_before_a_call` |
| `mode-routes` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_mode_it_takes_wakes_the_session_with_the_fixed_line_and_never_the_text` |
| `mode-routes` | `duplex-claude` | `crates/duplex/src/identity.rs::a_wake_through_a_named_pipe_writes_the_auth_line_then_the_message` |
| `mode-routes` | `duplex-claude` | `crates/duplex/src/identity.rs::a_wake_through_a_unix_socket_writes_the_auth_line_then_the_message` |
| `mode-routes` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_codex_task_is_woken_with_codex_queue_resume_for_its_thread` |
| `mode-routes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_auto_and_steer_join_the_running_turn` |
| `mode-routes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_queue_waits_for_the_running_turn_and_never_steers` |
| `mode-routes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_restart_interrupts_the_running_turn_before_it_starts_another` |
| `mode-routes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_an_interrupt_and_a_steer_aimed_at_a_turn_that_just_ended_leave_the_turn_and_delivery_correct` |
| `mode-routes` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `mode-routes` | `opencode` | `crates/duplex/src/opencode/session.rs::proxy_modes_and_sender_classes_are_checked_before_a_call` |
| `mode-at-delivery` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_mode_the_session_never_declared_fails_the_delivery_naming_what_it_supports` |
| `mode-at-delivery` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_steer_into_a_session_with_no_running_turn_fails_the_delivery` |
| `mode-at-delivery` | `duplex-codex` | `crates/duplex/src/policy.rs::a_send_mode_the_session_never_declared_is_refused` |
| `mode-at-delivery` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_steer_to_an_idle_thread_fails_and_starts_no_turn` |
| `mode-at-delivery` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_an_unknown_mode_fails_naming_the_supported_ones` |
| `mode-at-delivery` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `mode-at-delivery` | `opencode` | `crates/duplex/src/opencode/session.rs::proxy_modes_and_sender_classes_are_checked_before_a_call` |
| `tasks-capability` | `duplex-claude` | `crates/duplex-proto/src/contract.rs::registration_declares_the_modes_and_what_the_adapter_reports_and_acts_on` |
| `tasks-capability` | `duplex-codex` | `crates/duplex-proto/src/contract.rs::registration_declares_the_modes_and_what_the_adapter_reports_and_acts_on` |
| `tasks-capability` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_the_adapter_does_not_declare_task_support` |
| `tasks-capability` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `tasks-capability` | `opencode` | `crates/duplex/src/opencode/session.rs::proxy_modes_and_sender_classes_are_checked_before_a_call` |
| `task-notice-policy` | `duplex-claude` | `crates/duplex/src/policy.rs::a_task_notice_says_whose_text_it_is_and_what_it_grants` |
| `task-notice-policy` | `duplex-codex` | `crates/duplex/src/policy.rs::a_task_notice_says_whose_text_it_is_and_what_it_grants` |
| `task-notice-policy` | `codex-app-server` | n/a: declares no `tasks`; admission keeps task notices from it |
| `task-notice-policy` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `task-notice-policy` | `opencode` | n/a: declares no `tasks`; admission keeps task notices from it |
| `task-tools` | `duplex-claude` | `crates/duplex/src/mcp/tools.rs::there_are_twenty_three_bridge_tools_with_distinct_names` |
| `task-tools` | `duplex-claude` | `crates/duplex/src/mcp/args.rs::each_check_names_the_argument_it_refuses` |
| `task-tools` | `duplex-claude` | `crates/duplex/src/mcp/args.rs::the_schema_lists_what_is_required` |
| `task-tools` | `duplex-codex` | `crates/duplex/src/mcp/tools.rs::there_are_twenty_three_bridge_tools_with_distinct_names` |
| `task-tools` | `duplex-codex` | `crates/duplex/src/mcp/args.rs::each_check_names_the_argument_it_refuses` |
| `task-tools` | `codex-app-server` | n/a: declares no `tasks`; admission keeps task notices from it; it offers no tools |
| `task-tools` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `task-tools` | `opencode` | n/a: declares no `tasks`; admission keeps task notices from it; it offers no tools |
| `turn-state-source` | `duplex-claude` | `crates/duplex/src/watch/mod.rs::a_session_record_reads_as_its_turn` |
| `turn-state-source` | `duplex-claude` | `crates/duplex/tests/replay.rs::session_records_read_as_their_turn_state` |
| `turn-state-source` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_codex_turn_is_busy_until_its_task_completes` |
| `turn-state-source` | `duplex-codex` | `crates/duplex/tests/replay.rs::an_aborted_codex_turn_is_idle` |
| `turn-state-source` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_each_turn_reports_busy_then_idle` |
| `turn-state-source` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_turn_reads_busy_once_then_idle_in_every_order_its_inputs_arrive` |
| `turn-state-source` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `turn-state-source` | `opencode` | n/a: one in-flight proxy delivery owns the call |
| `wait-kind-closed-set` | `duplex-claude` | `crates/duplex/src/watch/mod.rs::a_wait_names_a_kind_never_its_own_words` |
| `wait-kind-closed-set` | `duplex-claude` | `crates/duplex-proto/src/contract.rs::a_turn_outside_the_closed_sets_is_cleaned_at_the_boundary` |
| `wait-kind-closed-set` | `duplex-codex` | `crates/duplex-proto/src/contract.rs::a_turn_outside_the_closed_sets_is_cleaned_at_the_boundary` |
| `wait-kind-closed-set` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_every_claim_carries_the_current_turn_state` |
| `wait-kind-closed-set` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `wait-kind-closed-set` | `opencode` | n/a: one in-flight proxy delivery owns the call |
| `turn-reading-seq` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::every_claim_carries_the_turn_read_just_before_it_numbered_in_order_and_from_one_after_a_registration` |
| `turn-reading-seq` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::every_claim_carries_the_turn_read_just_before_it_numbered_in_order_and_from_one_after_a_registration` |
| `turn-reading-seq` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_turn_readings_are_numbered_in_order_and_restart_with_a_registration` |
| `turn-reading-seq` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_the_newest_reading_reaches_the_broker_though_an_older_one_arrives_late` |
| `turn-reading-seq` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_registration_reset_and_its_first_reading_are_one_step` |
| `turn-reading-seq` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `turn-reading-seq` | `opencode` | n/a: one in-flight proxy delivery owns the call |
| `turn-no-cache-claim-carries-reading` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::every_claim_carries_the_turn_read_just_before_it_numbered_in_order_and_from_one_after_a_registration` |
| `turn-no-cache-claim-carries-reading` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::every_claim_carries_the_turn_read_just_before_it_numbered_in_order_and_from_one_after_a_registration` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_claim_carries_a_turn_change_the_app_server_sent_before_it` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_every_claim_carries_the_current_turn_state` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_each_turn_reports_busy_then_idle` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_turn_reads_busy_once_then_idle_in_every_order_its_inputs_arrive` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_start_answer_handled_while_an_older_turn_s_end_is_reported_reads_busy` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_failed_turn_start_queues_nothing_and_changes_no_turn_state` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_socket_frame_named_like_the_start_answer_changes_nothing` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_only_the_handler_writes_the_turn_state` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_turn_state_is_touched_only_under_the_lock_or_in_the_handler` |
| `turn-no-cache-claim-carries-reading` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_registration_reset_and_its_first_reading_are_one_step` |
| `turn-no-cache-claim-carries-reading` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `turn-no-cache-claim-carries-reading` | `opencode` | n/a: one in-flight proxy delivery owns the call |
| `delivery-classes` | `duplex-claude` | `crates/duplex-proto/src/wake.rs::the_line_carries_only_ids_and_the_kind` |
| `delivery-classes` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_mode_it_takes_wakes_the_session_with_the_fixed_line_and_never_the_text` |
| `delivery-classes` | `duplex-codex` | `crates/duplex-proto/src/wake.rs::the_line_carries_only_ids_and_the_kind` |
| `delivery-classes` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_codex_task_is_woken_with_codex_queue_resume_for_its_thread` |
| `delivery-classes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_broker_notice_goes_in_as_sent_and_a_peer_message_names_the_peer` |
| `delivery-classes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_peer_message_becomes_a_turn_that_names_the_peer_as_not_the_owner` |
| `delivery-classes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_service_request_becomes_a_turn_that_names_the_service_as_not_the_owner` |
| `delivery-classes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_no_title_writes_a_second_header_or_a_new_line` |
| `delivery-classes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_request_is_taken_only_from_a_broker_at_the_floor_that_names_its_owner` |
| `delivery-classes` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_broker_that_names_no_owner_has_only_its_owner_conversations_taken` |
| `delivery-classes` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `delivery-classes` | `opencode` | `crates/duplex/src/opencode/session.rs::proxy_modes_and_sender_classes_are_checked_before_a_call` |
| `reply-outcome` | `duplex-claude` | `crates/duplex/src/mcp/tools.rs::broker_refusals_become_refusals_and_other_failures_stay_failures` |
| `reply-outcome` | `duplex-codex` | `crates/duplex/src/mcp/tools.rs::broker_refusals_become_refusals_and_other_failures_stay_failures` |
| `reply-outcome` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_reply_the_broker_refuses_fails_the_delivery_and_tells_the_sender` |
| `reply-outcome` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `reply-outcome` | `opencode` | `duplex_broker/tests/test_service_requests.py::test_proxy_group_answer_and_delivery_commit_once` |
| `reply-reconcile` | `duplex-claude` | n/a: a reply is the session's own `bridge_send`, retried by the session; the adapter holds no turn to square, and an unread delivery stays under the broker's wake ladder |
| `reply-reconcile` | `duplex-codex` | n/a: a reply is the task's own `bridge_send`, retried by the task; the adapter holds no turn to square, and an unread delivery stays under the broker's wake ladder |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_reply_and_its_state_are_retried_under_one_stable_id` |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_two_requests_while_the_owner_is_mid_turn_each_get_a_turn_and_an_answer_of_their_own` |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_message_from_another_conversation_never_joins_the_running_turn` |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_turn_that_held_several_conversations_answers_one_and_no_request` |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_lost_accepted_answer_cannot_orphan_the_turn` |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_reconcile_fails_what_no_run_holds_and_reacknowledges_what_one_does` |
| `reply-reconcile` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_delivery_left_accepted_with_no_live_run_is_failed_once_serving_resumes` |
| `reply-reconcile` | `waker` | n/a: the waker is not a binding: it registers nothing and takes no delivery |
| `reply-reconcile` | `opencode` | `duplex_broker/tests/test_service_requests.py::test_proxy_group_answer_and_delivery_commit_once` |
| `child-env-allowlist` | `duplex-claude` | `crates/duplex/src/identity.rs::a_child_gets_only_the_names_on_the_list_in_any_case` |
| `child-env-allowlist` | `duplex-codex` | `crates/duplex/src/identity.rs::a_child_gets_only_the_names_on_the_list_in_any_case` |
| `child-env-allowlist` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_no_credential_variable_reaches_the_app_server` |
| `child-env-allowlist` | `waker` | `crates/duplex-waker/tests/env_test.rs::only_allowlisted_variables_reach_the_child_on_every_route` |
| `child-env-allowlist` | `waker` | `crates/duplex-waker/tests/env_test.rs::the_allowlist_matches_names_in_any_case_and_holds_no_credential` |
| `child-env-allowlist` | `opencode` | `crates/duplex/src/identity.rs::a_child_gets_only_the_names_on_the_list_in_any_case` |
| `limit-detection` | `duplex-claude` | `crates/duplex/tests/replay.rs::the_limit_line_is_found_with_its_reset` |
| `limit-detection` | `duplex-claude` | `crates/duplex/tests/replay.rs::the_claude_source_reads_the_transcript_as_a_limit_then_an_answer` |
| `limit-detection` | `duplex-claude` | `crates/duplex/tests/replay.rs::a_failure_before_the_adapter_started_is_not_reported` |
| `limit-detection` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_usage_limit_resets_when_its_full_window_does` |
| `limit-detection` | `duplex-codex` | `crates/duplex/src/watch/reset.rs::a_reset_beyond_the_window_is_not_a_usage_limit` |
| `limit-detection` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_failure_the_rollout_held_before_the_adapter_started_is_history` |
| `limit-detection` | `codex-app-server` | n/a: declares no `limits`; usage limits are read through the `duplex` transcript and rollout readers |
| `limit-detection` | `waker` | n/a: the waker reads no transcript or rollout |
| `limit-detection` | `opencode` | n/a: declares no `limits`; OpenCode writes no usage-limit record the adapter reads |
| `limit-report` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_limit_failure_is_reported_once_per_run_and_skipped_when_the_session_answers` |
| `limit-report` | `duplex-claude` | `crates/duplex/tests/broker_it.rs::the_watch_reports_the_turn_and_a_limit_failure` |
| `limit-report` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_limit_failure_is_reported_once_per_run_and_skipped_when_the_session_answers` |
| `limit-report` | `codex-app-server` | n/a: declares no `limits`; usage limits are read through the `duplex` transcript and rollout readers |
| `limit-report` | `waker` | n/a: the waker reads no transcript or rollout |
| `limit-report` | `opencode` | n/a: declares no `limits`; OpenCode writes no usage-limit record the adapter reads |
| `limit-answered-skip` | `duplex-claude` | `crates/duplex/tests/replay.rs::a_tool_result_is_not_a_new_turn_and_a_typed_line_is` |
| `limit-answered-skip` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_limit_failure_is_reported_once_per_run_and_skipped_when_the_session_answers` |
| `limit-answered-skip` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_codex_turn_is_busy_until_its_task_completes` |
| `limit-answered-skip` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_limit_failure_is_reported_once_per_run_and_skipped_when_the_session_answers` |
| `limit-answered-skip` | `codex-app-server` | n/a: declares no `limits`; usage limits are read through the `duplex` transcript and rollout readers |
| `limit-answered-skip` | `waker` | n/a: the waker reads no transcript or rollout |
| `limit-answered-skip` | `opencode` | n/a: declares no `limits`; OpenCode writes no usage-limit record the adapter reads |
| `reset-civil-time` | `duplex-claude` | `crates/duplex/src/watch/reset.rs::every_golden_case_reads_as_recorded` |
| `reset-civil-time` | `duplex-codex` | `crates/duplex/src/watch/reset.rs::every_golden_case_reads_as_recorded` |
| `reset-civil-time` | `duplex-codex` | `crates/duplex/tests/replay.rs::without_a_snapshot_the_message_time_is_read_in_the_local_zone` |
| `reset-civil-time` | `codex-app-server` | n/a: declares no `limits`; usage limits are read through the `duplex` transcript and rollout readers |
| `reset-civil-time` | `waker` | n/a: the waker reads no transcript or rollout |
| `reset-civil-time` | `opencode` | n/a: declares no `limits`; OpenCode writes no usage-limit record the adapter reads |
| `reset-folds` | `duplex-claude` | `crates/duplex/src/watch/reset.rs::every_golden_case_reads_as_recorded` |
| `reset-folds` | `duplex-codex` | `crates/duplex/src/watch/reset.rs::every_golden_case_reads_as_recorded` |
| `reset-folds` | `codex-app-server` | n/a: declares no `limits`; usage limits are read through the `duplex` transcript and rollout readers |
| `reset-folds` | `waker` | n/a: the waker reads no transcript or rollout |
| `reset-folds` | `opencode` | n/a: declares no `limits`; OpenCode writes no usage-limit record the adapter reads |
| `reset-codex-snapshot` | `duplex-claude` | n/a: a Claude limit carries no rate-limit snapshot |
| `reset-codex-snapshot` | `duplex-codex` | `crates/duplex/src/watch/reset.rs::a_rate_limit_snapshot_with_a_full_window_wins_over_the_message` |
| `reset-codex-snapshot` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_usage_limit_resets_when_its_full_window_does` |
| `reset-codex-snapshot` | `codex-app-server` | n/a: declares no `limits`; usage limits are read through the `duplex` transcript and rollout readers |
| `reset-codex-snapshot` | `waker` | n/a: the waker reads no transcript or rollout |
| `reset-codex-snapshot` | `opencode` | n/a: declares no `limits`; OpenCode writes no usage-limit record the adapter reads |
| `waker-acts-on-listed` | `duplex-claude` | n/a: only the waker starts closed sessions |
| `waker-acts-on-listed` | `duplex-codex` | n/a: only the waker starts closed sessions |
| `waker-acts-on-listed` | `codex-app-server` | n/a: only the waker starts closed sessions |
| `waker-acts-on-listed` | `waker` | `crates/duplex-waker/tests/waker_test.rs::a_request_no_longer_listed_is_never_started` |
| `waker-acts-on-listed` | `waker` | `crates/duplex-waker/tests/waker_test.rs::an_unreachable_broker_starts_nothing_and_logs_once` |
| `waker-acts-on-listed` | `waker` | `crates/duplex-waker/tests/waker_test.rs::the_token_is_sent_but_never_logged` |
| `waker-acts-on-listed` | `opencode` | n/a: only the waker starts closed sessions |
| `waker-liveness` | `duplex-claude` | n/a: only the waker starts closed sessions |
| `waker-liveness` | `duplex-codex` | n/a: only the waker starts closed sessions |
| `waker-liveness` | `codex-app-server` | n/a: only the waker starts closed sessions |
| `waker-liveness` | `waker` | `crates/duplex-waker/tests/registry_test.rs::absence_of_evidence_is_never_closed` |
| `waker-liveness` | `waker` | `crates/duplex-waker/tests/registry_test.rs::closed_needs_a_clean_folder_and_clean_command_lines` |
| `waker-liveness` | `waker` | `crates/duplex-waker/tests/waker_test.rs::liveness_is_checked_again_just_before_the_launch` |
| `waker-liveness` | `waker` | `crates/duplex-waker/tests/waker_test.rs::an_unestablished_session_is_skipped_and_reported` |
| `waker-liveness` | `opencode` | n/a: only the waker starts closed sessions |
| `waker-run-exclusion` | `duplex-claude` | n/a: only the waker starts closed sessions |
| `waker-run-exclusion` | `duplex-codex` | n/a: only the waker starts closed sessions |
| `waker-run-exclusion` | `codex-app-server` | n/a: only the waker starts closed sessions |
| `waker-run-exclusion` | `waker` | `crates/duplex-waker/tests/launch_test.rs::a_run_is_killed_within_two_seconds_of_its_session_opening_elsewhere` |
| `waker-run-exclusion` | `waker` | `crates/duplex-waker/tests/waker_test.rs::a_run_ended_because_its_session_was_opened_is_reported_failed` |
| `waker-run-exclusion` | `opencode` | n/a: only the waker starts closed sessions |
| `waker-reports` | `duplex-claude` | n/a: only the waker starts closed sessions |
| `waker-reports` | `duplex-codex` | n/a: only the waker starts closed sessions |
| `waker-reports` | `codex-app-server` | n/a: only the waker starts closed sessions |
| `waker-reports` | `waker` | `crates/duplex-waker/tests/waker_test.rs::a_run_s_reports_reach_the_broker_in_order_when_the_start_report_was_lost` |
| `waker-reports` | `waker` | `crates/duplex-waker/tests/waker_test.rs::a_refused_report_drops_only_itself` |
| `waker-reports` | `waker` | `crates/duplex-waker/tests/waker_test.rs::a_report_whose_answer_was_lost_is_resent_under_its_id_and_kept_once` |
| `waker-reports` | `waker` | `crates/duplex-waker/tests/waker_test.rs::a_restarted_waker_s_reports_never_reuse_an_earlier_process_s_ids` |
| `waker-reports` | `opencode` | n/a: only the waker starts closed sessions |
| `proxy-call` | `duplex-claude` | n/a: only the proxy worker handles proxy deliveries |
| `proxy-call` | `duplex-codex` | n/a: only the proxy worker handles proxy deliveries |
| `proxy-call` | `codex-app-server` | n/a: only the proxy worker handles proxy deliveries |
| `proxy-call` | `waker` | n/a: only the proxy worker handles proxy deliveries |
| `proxy-call` | `opencode` | `crates/duplex/src/opencode/replies.rs::a_single_open_code_call_reads_only_assistant_text` |
| `proxy-call` | `opencode` | `duplex_broker/tests/test_service_requests.py::test_proxy_endpoints_refuse_owner_direct_conversations` |
| `runtime-breach-report` | `duplex-claude` | `crates/duplex/src/runtime/contract.rs::an_unknown_record_status_breaches_claude_record_status` |
| `runtime-breach-report` | `duplex-claude` | `crates/duplex/src/runtime/contract.rs::a_registration_names_every_clause_of_its_runtime` |
| `runtime-breach-report` | `duplex-claude` | `crates/duplex/tests/replay.rs::every_clause_names_a_check_and_a_replay_fixture` |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_breached_wake_requeues_instead_of_failing` |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_fault_is_reported_tried_again_and_ends_the_delivery_failed` |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_broker_without_the_runtime_route_gets_the_delivery_failed_as_before` |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/src/runtime/contract.rs::an_unknown_flag_exit_breaches_while_a_closed_thread_is_a_fault` |
| `runtime-breach-report` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and wakes no session through `codex queue` or an inbox |
| `runtime-breach-report` | `opencode` | n/a: `duplex opencode` talks to the OpenCode server, which no runtime clause covers |
| `runtime-breach-report` | `waker` | n/a: the waker reports starts, not runtime clauses |
| `runtime-unbound-report` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_claude_host_without_its_inbox_reports_an_unbound_breach` |
| `runtime-unbound-report` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::an_unidentified_host_reports_nothing` |
| `runtime-unbound-report` | `duplex-codex` | n/a: a Codex host can always register, so its start-time breaches go in the registration |
| `runtime-unbound-report` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and is no MCP server in a host |
| `runtime-unbound-report` | `opencode` | n/a: `duplex opencode` is started by its owner, not by a runtime host |
| `runtime-unbound-report` | `waker` | n/a: the waker reports starts, not runtime clauses |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_successful_codex_wake_passes_both_queue_clauses_and_a_repeat_says_nothing` |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_wake_the_codex_queue_fails_another_way_is_a_stderr_fault_and_no_flags_report` |
| `runtime-breach-report` | `duplex-codex` | `crates/duplex/src/runtime/contract.rs::a_codex_wake_exercises_both_queue_clauses` |
| `runtime-outbox` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_verdict_the_broker_did_not_accept_stays_queued_and_goes_with_the_next_sample` |
| `runtime-outbox` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_broker_without_the_route_keeps_the_verdict_queued` |
| `runtime-outbox` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_verdict_made_before_the_session_is_bound_is_sent_once_it_is` |
| `runtime-outbox` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_verdict_the_broker_did_not_accept_stays_queued_and_goes_with_the_next_sample` |
| `runtime-outbox` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_verdict_the_broker_refuses_for_good_is_dropped_and_blocks_no_other_clause` |
| `runtime-outbox` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and sends no run-time contract verdicts |
| `runtime-outbox` | `opencode` | n/a: `duplex opencode` talks to the OpenCode server, which no runtime clause covers |
| `runtime-outbox` | `waker` | n/a: the waker reports starts, not runtime clauses |
| `codex-notice` | `duplex-claude` | n/a: Claude Code queues its inbox itself, so a wake line per message stacks nothing |
| `codex-notice` | `duplex-codex` | `crates/duplex-proto/src/wake.rs::the_notice_names_no_message` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::twenty_messages_while_a_notice_is_pending_make_one_codex_queue_call` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_read_consumes_every_message_it_returns_and_leaves_the_queued_line_where_it_is` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::deliveries_a_read_leaves_unread_wait_behind_the_line_still_queued` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_read_while_the_line_is_queued_leaves_it_and_later_messages_add_no_line` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_ladder_rewake_adds_no_line_for_a_codex_session` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::unread_mail_gets_a_new_line_when_the_turn_that_took_the_last_one_ends_and_two_at_most` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::new_mail_after_two_lines_ended_unread_still_gets_a_line` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_ladder_rewake_sends_a_line_when_none_is_in_the_queue` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_read_gives_the_session_a_fresh_allowance_of_lines` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_line_that_failed_to_send_is_tried_again_by_a_sample_and_not_in_between` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_notice_no_turn_takes_within_120_idle_seconds_breaches_the_drains` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::time_the_machine_slept_does_not_count_toward_the_drains_wait` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_turn_that_runs_restarts_the_drains_wait` |
| `codex-notice` | `duplex-codex` | `duplex_broker/tests/test_codex_notice.py::test_no_rewake_is_asked_and_nothing_expires_while_the_notice_is_outstanding` |
| `codex-notice` | `duplex-codex` | `duplex_broker/tests/test_codex_notice.py::test_a_notice_older_than_the_grace_no_longer_defers_the_close` |
| `codex-notice` | `duplex-codex` | `duplex_broker/tests/test_runtime_breaches.py::test_an_inferred_clauses_breach_is_a_guess_that_one_pass_closes` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_notice_line_in_the_rollout_is_a_turn_taking_it` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_queue_turn_starting_is_a_notice_taken_and_the_thread_is_busy_until_it_ends` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/replay.rs::a_user_line_that_is_not_the_notice_takes_nothing` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/broker_it.rs::twenty_messages_to_a_codex_session_are_one_notice_and_one_read` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::live_mail_is_consumed_in_the_busy_turn_without_a_queue_turn` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::a_lost_listener_or_an_unread_signal_always_reaches_the_queue_once` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/adapter_fake.rs::live_delivery_respects_idle_queued_stale_and_wrong_bindings` |
| `codex-notice` | `duplex-codex` | `crates/duplex/tests/broker_it.rs::a_live_codex_listener_can_read_and_reply_without_a_desktop_queue_turn` |
| `codex-notice` | `duplex-codex` | `duplex_broker/tests/test_codex_notice.py::test_a_hand_over_waiting_behind_the_notice_is_accepted_as_queued_and_taken_once` |
| `codex-notice` | `codex-app-server` | n/a: `duplex_codex.py` wakes no session through `codex queue`; it puts input into its own turns |
| `codex-notice` | `opencode` | n/a: `duplex opencode` prompts the OpenCode server, which has no wake line |
| `codex-notice` | `waker` | n/a: the waker starts closed sessions and sends no wake line |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_rename_in_the_session_record_retitles_the_binding_without_registering_again` |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_record_of_another_session_or_with_no_name_retitles_nothing` |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_failed_retitle_keeps_the_binding_and_is_tried_at_the_next_check` |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_name_the_broker_answers_in_another_form_is_not_sent_again` |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::the_title_check_keeps_its_cadence_when_the_wall_clock_steps_back` |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_broker_without_the_title_route_is_asked_again_after_ten_minutes` |
| `title-follows-rename` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_broker_that_takes_no_post_at_the_title_route_is_asked_again_after_ten_minutes` |
| `title-follows-rename` | `duplex-codex` | n/a: a Codex task names itself once, in `bridge_register`; `Participant::current_title` has no Codex source yet |
| `title-follows-rename` | `codex-app-server` | n/a: a `duplex_codex.py` thread's title is its `codex.json` entry, the key its thread id is kept under; it is not renamed |
| `title-follows-rename` | `opencode` | n/a: an OpenCode session's title is its `opencode.json` entry, the key its session id is kept under; it is not renamed |
| `title-follows-rename` | `waker` | n/a: the waker is not a binding: it registers nothing and has no title |
| `title-form` | `duplex-claude` | `crates/duplex/src/identity.rs::a_title_takes_its_one_normal_form` |
| `title-form` | `duplex-claude` | `crates/duplex/src/identity.rs::whitespace_outside_the_control_characters_is_the_set_the_broker_uses` |
| `title-form` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_rename_in_the_session_record_retitles_the_binding_without_registering_again` |
| `title-form` | `duplex-codex` | `crates/duplex/src/identity.rs::a_runtime_name_is_trimmed_and_cut_to_the_broker_s_bound_and_a_codex_task_has_none` |
| `title-form` | `duplex-codex` | `crates/duplex/src/mcp/tools.rs::a_blank_codex_title_is_no_title_and_any_other_takes_the_title_form` |
| `title-form` | `opencode` | `crates/duplex/src/opencode/config.rs::a_model_line_names_its_provider_and_model` |
| `title-form` | `opencode` | `crates/duplex/src/identity.rs::a_title_has_no_problem_exactly_when_the_form_leaves_it_alone` |
| `title-form` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_codex_json_title_out_of_form_is_refused_at_load_naming_the_thread_and_rule` |
| `title-form` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_the_adapter_s_title_rule_is_the_broker_s` |
| `title-form` | `waker` | n/a: the waker is not a binding: it registers nothing and has no title |
| `title-refused` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_runtime_name_registration_refuses_registers_the_fallback_and_renames_still_follow` |
| `title-refused` | `duplex-claude` | `crates/duplex/tests/adapter_fake.rs::a_refused_title_is_not_sent_again_until_the_session_is_renamed` |
| `title-refused` | `duplex-codex` | n/a: a Codex task's title comes from its `bridge_register` call, and a refusal goes back to that call as the tool's error |
| `title-refused` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_refusal_no_repeat_changes_is_logged_with_its_reason_and_ends_the_thread` |
| `title-refused` | `codex-app-server` | `adapters/codex/test_duplex_codex.py::test_a_transient_error_is_logged_with_its_reason_and_retried` |
| `title-refused` | `opencode` | n/a: every `opencode.json` title is checked with the broker's rule at load (title-form), so the broker has no form to refuse |
| `title-refused` | `waker` | n/a: the waker is not a binding: it registers nothing and has no title |
| `name-case-fold` | `duplex-claude` | `crates/duplex/src/policy.rs::a_recipient_name_is_compared_with_its_case_folded` |
| `name-case-fold` | `duplex-codex` | `crates/duplex/src/policy.rs::a_recipient_name_is_compared_with_its_case_folded` |
| `name-case-fold` | `codex-app-server` | n/a: `duplex_codex.py` addresses no one by name; it replies in the delivery's conversation |
| `name-case-fold` | `opencode` | n/a: `duplex opencode` addresses no one by name; it replies in the delivery's conversation |
| `name-case-fold` | `waker` | n/a: the waker is not a binding and addresses no one |
| `one-adapter-per-session` | `duplex-claude` | `crates/duplex/tests/binding_reset.rs::a_second_adapter_for_the_same_session_never_takes_its_binding` |
| `one-adapter-per-session` | `duplex-claude` | `crates/duplex/tests/binding_reset.rs::a_stored_token_newer_than_the_one_in_memory_wins_the_registration_after_a_403` |
| `one-adapter-per-session` | `duplex-claude` | `crates/duplex/tests/binding_reset.rs::a_restart_after_a_context_reset_takes_the_binding_back_with_the_stored_token` |
| `one-adapter-per-session` | `duplex-claude` | `crates/duplex/tests/binding_reset.rs::a_session_that_lost_its_token_asks_the_owner_and_registers_only_after_release` |
| `one-adapter-per-session` | `duplex-claude` | `crates/duplex/tests/broker_it.rs::a_session_keeps_its_binding_from_a_second_adapter_and_recovers_a_lost_token_by_release` |
| `one-adapter-per-session` | `duplex-codex` | `crates/duplex/tests/binding_reset.rs::a_second_adapter_for_the_same_session_never_takes_its_binding` |
| `one-adapter-per-session` | `duplex-codex` | `crates/duplex/tests/binding_reset.rs::a_stored_token_newer_than_the_one_in_memory_wins_the_registration_after_a_403` |
| `one-adapter-per-session` | `duplex-codex` | `crates/duplex/tests/binding_reset.rs::the_process_the_client_calls_takes_the_session_over_from_one_nobody_calls` |
| `one-adapter-per-session` | `duplex-claude` | `crates/duplex/tests/binding_reset.rs::a_holder_that_never_watches_leaves_the_caller_refused_after_the_wait` |
| `one-adapter-per-session` | `codex-app-server` | n/a: `duplex_codex.py` is one process for its threads, started by the owner, and keeps each thread's token in `codex-tokens.json` |
| `one-adapter-per-session` | `opencode` | n/a: `duplex opencode` is one process for its sessions, started by the owner, and no session's shell starts it |
| `one-adapter-per-session` | `waker` | n/a: the waker is not a binding: it registers nothing |
| `notices-on-demand` | `duplex-claude` | `crates/duplex/tests/binding_reset.rs::notices_are_read_by_asking_and_a_name_outside_the_service_rule_is_never_sent` |
| `notices-on-demand` | `duplex-claude` | `crates/duplex/tests/broker_it.rs::a_service_notice_never_wakes_the_session_and_is_read_on_demand` |
| `notices-on-demand` | `duplex-codex` | `crates/duplex/tests/binding_reset.rs::notices_are_read_by_asking_and_a_name_outside_the_service_rule_is_never_sent` |
| `notices-on-demand` | `codex-app-server` | n/a: `duplex_codex.py` offers no tools; a notice creates no delivery, so it never reaches its threads |
| `notices-on-demand` | `opencode` | n/a: `duplex opencode` offers no tools; a notice creates no delivery, so it never reaches its sessions |
| `notices-on-demand` | `waker` | n/a: the waker starts sessions only for listed scheduled sends; a notice is never one |
| `send-modes-declared` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `mode-routes` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `mode-at-delivery` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `tasks-capability` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `task-notice-policy` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `task-tools` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `turn-state-source` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `wait-kind-closed-set` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `turn-reading-seq` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `turn-no-cache-claim-carries-reading` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `delivery-classes` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `reply-outcome` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `reply-reconcile` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `proxy-call` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `child-env-allowlist` | `flow-runner` | n/a: a check's environment is the names its owner-approved definition lists, under `flow-check-exec` |
| `limit-detection` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `limit-report` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `limit-answered-skip` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `reset-civil-time` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `reset-folds` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `reset-codex-snapshot` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `waker-acts-on-listed` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `waker-liveness` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `waker-run-exclusion` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `waker-reports` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `runtime-breach-report` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `runtime-unbound-report` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `runtime-outbox` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `title-follows-rename` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `title-form` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `title-refused` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `name-case-fold` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `one-adapter-per-session` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `notices-on-demand` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `codex-notice` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `flow-tools` | `duplex-claude` | `crates/duplex/src/mcp/tools.rs::the_flow_tools_propose_start_and_read_and_none_approves_decides_or_runs` |
| `flow-tools` | `duplex-claude` | `crates/duplex/src/mcp/tools.rs::there_are_twenty_three_bridge_tools_with_distinct_names` |
| `flow-tools` | `duplex-claude` | `crates/duplex/src/mcp/args.rs::a_string_map_takes_an_object_of_strings_or_its_json_text` |
| `flow-tools` | `duplex-codex` | `crates/duplex/src/mcp/tools.rs::the_flow_tools_propose_start_and_read_and_none_approves_decides_or_runs` |
| `flow-tools` | `duplex-codex` | `crates/duplex/src/mcp/args.rs::a_string_map_takes_an_object_of_strings_or_its_json_text` |
| `flow-tools` | `codex-app-server` | n/a: `duplex_codex.py` offers no tools |
| `flow-tools` | `opencode` | n/a: `duplex opencode` offers no tools |
| `flow-tools` | `waker` | n/a: the waker is not a binding and offers no tools |
| `flow-tools` | `flow-runner` | n/a: the runner is not a session and offers no tools |
| `flow-check-approved` | `duplex-claude` | n/a: checks run only in `duplex flow runner` |
| `flow-check-approved` | `duplex-codex` | n/a: checks run only in `duplex flow runner` |
| `flow-check-approved` | `codex-app-server` | n/a: checks run only in `duplex flow runner` |
| `flow-check-approved` | `opencode` | n/a: checks run only in `duplex flow runner` |
| `flow-check-approved` | `waker` | n/a: checks run only in `duplex flow runner` |
| `flow-check-exec` | `duplex-claude` | n/a: checks run only in `duplex flow runner` |
| `flow-check-exec` | `duplex-codex` | n/a: checks run only in `duplex flow runner` |
| `flow-check-exec` | `codex-app-server` | n/a: checks run only in `duplex flow runner` |
| `flow-check-exec` | `opencode` | n/a: checks run only in `duplex flow runner` |
| `flow-check-exec` | `waker` | n/a: checks run only in `duplex flow runner` |
| `flow-runner-token` | `duplex-claude` | n/a: checks run only in `duplex flow runner` |
| `flow-runner-token` | `duplex-codex` | n/a: checks run only in `duplex flow runner` |
| `flow-runner-token` | `codex-app-server` | n/a: checks run only in `duplex flow runner` |
| `flow-runner-token` | `opencode` | n/a: checks run only in `duplex flow runner` |
| `flow-runner-token` | `waker` | n/a: checks run only in `duplex flow runner` |
| `flow-check-approved` | `flow-runner` | `crates/duplex/src/flow.rs::a_check_runs_only_from_the_text_the_owner_approved_for_this_host` |
| `flow-check-approved` | `flow-runner` | `crates/duplex/src/flow.rs::a_changed_definition_is_refused_to_the_broker_and_nothing_runs` |
| `flow-check-exec` | `flow-runner` | `crates/duplex/src/flow.rs::a_check_gets_only_its_named_variables_and_its_exit_code_and_output_go_back` |
| `flow-check-exec` | `flow-runner` | `crates/duplex/src/flow.rs::a_check_past_its_timeout_is_stopped_with_what_it_started` |
| `flow-check-exec` | `flow-runner` | `crates/duplex/src/flow.rs::the_output_kept_is_its_end` |
| `flow-check-exec` | `flow-runner` | `crates/duplex/src/flow.rs::a_process_the_check_leaves_holding_its_output_does_not_hold_the_report` |
| `flow-runner-token` | `flow-runner` | `crates/duplex/src/flow.rs::the_runner_takes_its_token_from_the_environment_or_a_file_never_an_argument` |

## Flows

A flow's steps are enforced by the broker (docs/flows.md); an adapter only proposes, starts and reads them, and a host process, `duplex flow runner`, runs their checks.

- Adapter routes (binding token): `POST /api/adapter/flows/definitions` `{"source"}` proposes a TOML definition (201, or 200 for the same text); `POST /api/adapter/flows/start` `{"name", "inputs"?}` starts an approved one (201; 403 while it awaits approval, 404 when no flow has the name, 422 for its inputs); `GET /api/adapter/flows` lists the flows the session may start, its proposals and the runs it started; `GET /api/adapter/flows/runs/{id}` reads a run the session started or has a task in. No adapter route approves a definition, decides a gate, cancels a run or runs a check.
- Tools: `bridge_flow_propose` (`source`), `bridge_flow_start` (`name`, `inputs` as an object of strings, or its JSON text from a client with an older schema), `bridge_flow_status` (`run_id`?, `field`?, `offset`?). Results are redacted; a digest shows as `sha256:<hex>`.
- A flow's task step reaches its session as an ordinary delegated task whose requester is the broker, so the task notices, tools and policy of Delegated tasks apply. A failed check sends the task back with a `task_rework` notice (client id `task:<id>:rework:<attempt>`) carrying the check, its exit and the end of its output, and the session reports again with `bridge_task_report`. A notice step reaches a session as a broker message of kind `flow_notify`, and the starter of a run hears its end as `flow_ended`.
- Runner routes (runner token, `dfr_`, one host): `GET /api/flow-runner/whoami` names the host; `POST /api/flow-runner/claim` hands out the host's next queued check with its definition's canonical text, digest, approved digest and state (204 when none); `POST /api/flow-runner/checks/{id}/result` `{"exit_code", "output", "timed_out"}`; `POST /api/flow-runner/checks/{id}/refuse` `{"reason"}` fails the run with the runner's reason. A timed-out claim that goes back into the queue gets a fresh check ID. The run, step and attempt stay the same. The `flow.check_requeued` event links `check_id` to `replacement_check_id`. A late result or refusal for the old ID gets 404, even on the same runner. This prevents stale reports from moving the flow forward. It cannot undo an external action already made by the old process.

## Spawned workers

A session or the owner asks a machine's waker for a new headless Claude Code or Codex worker; the machine's own policy file decides what runs (`docs/spawn.md`).

- Broker: a spawn carries `host`, `runtime` (`claude` or `codex`), `workspace`, `task`, `done_when`, `model` and `title`, and moves through `awaiting_approval` (with `spawn_requires_owner`), `requested`, `claimed`, `starting`, `registered`, and one of `released`, `failed` or `expired` (schema 28, tables `spawns` and `spawn_hosts`). A host is accepted only when its waker polled within 120 s; a spawned worker cannot ask for workers.
- Waker routes (waker token, each naming the calling `host`; another host's spawn is 403): `POST /api/waker/spawns/poll`, `/{id}/claim`, `/{id}/failed`, `/{id}/started`, `/{id}/ended`.
- Registration: the claim mints a one-time token `dsp_...`, kept only as its hash. `POST /api/adapter/register` takes it as the bearer in place of the enrollment token, for the spawn's runtime and one native session only, while the spawn is `claimed` or `starting` (and again for that same session while `registered`). The broker links the spawn to the binding and assigns the task: a delegated task from a requesting session, or a direct message from the owner. When the spawn ends the token stops working, the binding is retired and an unreported task ends failed.
- Adapter routes (binding token): `POST /api/adapter/spawns`, `GET /api/adapter/spawns`, `GET /api/adapter/spawns/{id}`, `POST /api/adapter/spawns/{id}/release`; a session reads and releases only its own spawns.

### Clauses

| clause | binds | rule |
|---|---|---|
| `spawn-own-host` | `waker` | The waker takes spawn requests only while its `spawn.json` exists, and polls, claims and reports only under its own host name; it holds no credential but its own token and each worker's one-time spawn token, which it writes only into that worker's folder (Spawned workers). |
| `spawn-policy-first` | `waker` | A request is judged against the policy before it is claimed: an allowed runtime, a workspace that resolves (symlinks and `..` followed) to an existing folder at or below a root, under `max_concurrent` and `max_per_day`, and an executable to run; one outside it is reported failed with the reason and nothing starts (Spawned workers). |
| `spawn-clean-worker` | `waker` | A worker starts headless in the resolved workspace with the launch allowlist's environment (no inherited `DUPLEX_ADAPTER_CONFIG`, credentials or `CLAUDE*`, `ANTHROPIC*`, `MCP_*` variables) and only its own Duplex MCP server, pointed at the issuing broker through its own adapter config, mode 0600 in a folder of mode 0700 (Spawned workers). |
| `spawn-stop` | `waker` | The waker stops a worker (stdin closed, then its process group signalled, then killed) when the broker marks it released, after `idle_minutes` idle between turns or after `lifetime_minutes`, removes its folder and reports the end; it reports a worker that exited by itself as `exited` and one the broker lists that it does not hold as `lost`, and stops one the broker no longer lists (Spawned workers). |
| `spawn-tools` | `duplex-claude`, `duplex-codex` | `duplex mcp` offers `bridge_spawn`, `bridge_spawn_status` and `bridge_spawn_release`, backed by the `/api/adapter/spawns` routes (Spawned workers). |

### Coverage

| clause | implementer | test |
|---|---|---|
| `spawn-own-host` | `duplex-claude` | n/a: only the waker starts workers; a Claude session asks for one through its tools (spawn-tools) |
| `spawn-own-host` | `duplex-codex` | n/a: only the waker starts workers; a Codex task asks for one through its tools (spawn-tools) |
| `spawn-own-host` | `codex-app-server` | n/a: `duplex_codex.py` starts no workers and offers no tools |
| `spawn-own-host` | `opencode` | n/a: `duplex opencode` starts no workers and offers no tools |
| `spawn-own-host` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::requests_outside_the_policy_fail_before_any_claim_or_start_and_the_allowed_one_starts` |
| `spawn-policy-first` | `duplex-claude` | n/a: only the waker starts workers; a Claude session asks for one through its tools (spawn-tools) |
| `spawn-policy-first` | `duplex-codex` | n/a: only the waker starts workers; a Codex task asks for one through its tools (spawn-tools) |
| `spawn-policy-first` | `codex-app-server` | n/a: `duplex_codex.py` starts no workers and offers no tools |
| `spawn-policy-first` | `opencode` | n/a: `duplex opencode` starts no workers and offers no tools |
| `spawn-policy-first` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::requests_outside_the_policy_fail_before_any_claim_or_start_and_the_allowed_one_starts` |
| `spawn-policy-first` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::a_worker_that_exits_by_itself_is_reported_exited` |
| `spawn-policy-first` | `waker` | `crates/duplex-waker/src/spawn/policy.rs::a_workspace_outside_the_roots_by_dotdot_or_symlink_is_refused` |
| `spawn-policy-first` | `waker` | `crates/duplex-waker/src/spawn/policy.rs::a_policy_reads_its_defaults_and_refuses_what_it_cannot_honour` |
| `spawn-clean-worker` | `duplex-claude` | n/a: only the waker starts workers; a Claude session asks for one through its tools (spawn-tools) |
| `spawn-clean-worker` | `duplex-codex` | n/a: only the waker starts workers; a Codex task asks for one through its tools (spawn-tools) |
| `spawn-clean-worker` | `codex-app-server` | n/a: `duplex_codex.py` starts no workers and offers no tools |
| `spawn-clean-worker` | `opencode` | n/a: `duplex opencode` starts no workers and offers no tools |
| `spawn-clean-worker` | `waker` | `crates/duplex-waker/src/spawn/worker.rs::the_worker_environment_is_the_allowlist_without_the_wakers_adapter_config` |
| `spawn-clean-worker` | `waker` | `crates/duplex-waker/src/spawn/worker.rs::a_claude_worker_runs_headless_with_only_the_duplex_server` |
| `spawn-clean-worker` | `waker` | `crates/duplex-waker/src/spawn/worker.rs::a_codex_worker_is_one_exec_turn_with_its_duplex_server_configured` |
| `spawn-clean-worker` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::requests_outside_the_policy_fail_before_any_claim_or_start_and_the_allowed_one_starts` |
| `spawn-stop` | `duplex-claude` | n/a: only the waker starts workers; a Claude session asks for one through its tools (spawn-tools) |
| `spawn-stop` | `duplex-codex` | n/a: only the waker starts workers; a Codex task asks for one through its tools (spawn-tools) |
| `spawn-stop` | `codex-app-server` | n/a: `duplex_codex.py` starts no workers and offers no tools |
| `spawn-stop` | `opencode` | n/a: `duplex opencode` starts no workers and offers no tools |
| `spawn-stop` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::a_released_worker_is_stopped_and_reported_and_its_files_removed` |
| `spawn-stop` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::a_worker_that_exits_by_itself_is_reported_exited` |
| `spawn-stop` | `waker` | `crates/duplex-waker/tests/spawn_test.rs::the_idle_and_lifetime_limits` |
| `spawn-stop` | `waker` | `crates/duplex-waker/src/spawn/worker.rs::turns_are_read_from_the_stream` |
| `spawn-tools` | `duplex-claude` | `crates/duplex/src/mcp/tools.rs::there_are_twenty_three_bridge_tools_with_distinct_names` |
| `spawn-tools` | `duplex-claude` | `crates/duplex/src/mcp/mod.rs::the_handshake_lists_the_tools_and_ignores_notifications` |
| `spawn-tools` | `duplex-codex` | `crates/duplex/src/mcp/tools.rs::there_are_twenty_three_bridge_tools_with_distinct_names` |
| `spawn-tools` | `duplex-codex` | `crates/duplex/src/mcp/mod.rs::the_handshake_lists_the_tools_and_ignores_notifications` |
| `spawn-tools` | `codex-app-server` | n/a: `duplex_codex.py` starts no workers and offers no tools |
| `spawn-tools` | `opencode` | n/a: `duplex opencode` starts no workers and offers no tools |
| `spawn-tools` | `waker` | n/a: the waker offers no tools; it serves the requests the tools make |
| `spawn-own-host` | `flow-runner` | n/a: `duplex flow runner` is not a binding and starts no workers; only the waker does |
| `spawn-policy-first` | `flow-runner` | n/a: `duplex flow runner` is not a binding and starts no workers; only the waker does |
| `spawn-clean-worker` | `flow-runner` | n/a: `duplex flow runner` is not a binding and starts no workers; only the waker does |
| `spawn-stop` | `flow-runner` | n/a: `duplex flow runner` is not a binding and starts no workers; only the waker does |
| `spawn-tools` | `flow-runner` | n/a: the runner is not a session and offers no tools |

## Integration files

`duplex files` (`crates/duplex-files`, guide `docs/files.md`) mirrors forge and GitHub issues and pull requests as Markdown files. It is not an adapter: it registers no binding, claims nothing and is woken by nothing. Toward the broker it is a named service in the `services` option and uses only the service routes (Services, Notices): `GET /api/service/{name}/sessions` to resolve a session title to a binding id among live sessions, and `POST /api/service/{name}/notices` with `{"binding_id", "client_message_id", "text"}`, the text at most 500 characters and the key a hash of the item's path, its `updated_at` and the session, so a notice posted again after a lost answer is recorded once. It adds no route, no option and no schema change, and changes nothing an adapter does, so it adds no clause to Clause coverage: the notice reaches a session as any service notice does, which `notices-on-demand` covers. Its own rules are proved in its crate: `crates/duplex-files/tests/broker_notice.rs::a_changed_item_reaches_a_subscribed_session_as_a_notice_it_reads_on_demand` against the real broker app, and `crates/duplex-files/tests/fake_forge_sync.rs` for the tree, write-back and rate limits against a fake forge.

## Agent runtimes by pull

`duplex mcp` also serves sessions of Grok, Gemini CLI, Cursor (`cursor-agent`) and Devin; Pi has no MCP client and joins only as a proxy endpoint. The guide is runtimes.md and the measurements are in feasibility.md. A pull session registers as its runtime's own provider (`grok`, `gemini`, `cursor`, `devin`; `pi` for a proxy endpoint, schema 29) with `capabilities.delivery: "on_demand"` and send mode `auto` alone, and reads its mail only by `bridge_receive`: none of these runtimes offers a supported route into a running session, and the adapter never types message text into one.

- Grok gives its MCP server `GROK_SESSION_ID`, so a Grok session registers by itself at start, its native id that session id, and its turn state comes from `$GROK_HOME/sessions/<folder>/<id>/events.jsonl`. A Gemini CLI, Cursor or Devin session registers by calling `bridge_register`, with `session_id` when it knows its own id; with none, the id is its runtime process and that process's start time, `<runtime>-proc-<pid>-<start>`. These report no turn state.
- `bridge_register` takes `thread_id` from a Codex task only; for a pull host it takes `session_id`, `title` and `workspace`. The title is the one given, else the runtime's name, the folder and the end of the id.
- `POST /api/adapter/unbound` also takes `provider: "grok"`: a Grok host whose MCP server has no usable `GROK_SESSION_ID` reports `grok.mcp.session_env`, its runtime version from `grok --version`.
- `duplex compat check` reads Grok's latest release from `https://x.ai/cli/stable` and names `https://x.ai/cli` for its notes, which a person reads.

Grok's runtime clauses, beside those of Runtime contract:

| clause | what the adapter rests on | checked |
|---|---|---|
| `grok.mcp.session_env` | Grok gives its MCP server `GROK_SESSION_ID`, a non-blank id with no path separator, at most 128 characters | at start only; a Grok host without one is unbound |
| `grok.events.turn_events` | a session's `events.jsonl` that holds model rounds (`loop_started`) marks their turn with `turn_started` | at start (history), and at run time |

Both have replay fixtures under `crates/duplex/tests/fixtures/replay/grok-1.0.112/`, and `duplex-compat.json` names Grok 1.0.112 as the version reviewed.

### Implementers

| implementer | what it is |
|---|---|
| `duplex-pull` | `crates/duplex`, `duplex mcp` in a Grok, Gemini CLI, Cursor or Devin session: no wake, read by pull. Only how it joins, is woken and is watched differs from `duplex-claude`; the rest is the same code, proved there |

### Clauses

| clause | binds | rule |
|---|---|---|
| `pull-host` | `duplex-pull` | `duplex mcp` knows a Grok, Gemini CLI, Cursor or Devin host by its parent process (a process named `grok` or `grok-*`; a command line naming the `cursor-agent` install; node running the `gemini` script with `GEMINI_CLI=1`; a process named `devin`), checked ahead of an inherited `CLAUDECODE=1`, and Codex's mark ahead of all (Agent runtimes by pull). |
| `pull-registration` | `duplex-pull` | A pull session registers as its runtime's provider with `capabilities.delivery: "on_demand"` and send mode `auto` alone; Grok's by itself at start with native id `GROK_SESSION_ID`, the others by `bridge_register` with the `session_id` given (letters, digits, `.`, `_`, `:`, `-`, at most 128) or else their process and its start time; the poll never claims for it and nothing wakes it; it reads by `bridge_receive` (Agent runtimes by pull). |
| `grok-turn-state` | `duplex-pull` | A Grok session's turn state comes from its `events.jsonl`: busy from `turn_started` to `turn_ended`, idle otherwise; the log is found under any folder of `$GROK_HOME/sessions`, by an id with no path separator (Agent runtimes by pull). |
| `grok-runtime-clauses` | `duplex-pull` | A Grok session checks `grok.mcp.session_env` and `grok.events.turn_events` at start and carries them in registration, and judges `grok.events.turn_events` at run time; a Grok host with no usable `GROK_SESSION_ID` reports its `grok.mcp.session_env` breach to `POST /api/adapter/unbound` and serves no session (Agent runtimes by pull, Runtime contract). |
| `proxy-runtime` | `opencode` | A `runtime` endpoint runs its runtime's own headless mode once per delivery with the prompt on stdin, registers as that runtime's provider, reads its answer from the runtime's output (Grok `text`, Gemini `response`, else the printed text) and passes on only the allowlisted environment plus the runtime's named sign-in variables (Proxy endpoints, docs/opencode.md). |

### Coverage

| clause | implementer | test |
|---|---|---|
| `pull-host` | `duplex-claude` | n/a: a Claude Code session joins by its inbox, not by pull |
| `pull-host` | `duplex-codex` | n/a: a Codex task joins by `codex queue`, not by pull |
| `pull-host` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and is no MCP server in a host |
| `pull-host` | `opencode` | n/a: `duplex opencode` is started by its owner, not by a runtime host; its runtime endpoints are `proxy-runtime` |
| `pull-host` | `waker` | n/a: the waker starts no pull session |
| `pull-host` | `duplex-pull` | `crates/duplex/src/identity.rs::each_pull_runtime_is_known_by_its_parent_ahead_of_a_claude_mark_it_inherited` |
| `pull-host` | `duplex-pull` | `crates/duplex/tests/replay.rs::a_grok_mcp_server_knows_its_host_and_session_by_its_parent_and_grok_session_id` |
| `pull-registration` | `duplex-claude` | n/a: a Claude Code session joins by its inbox, not by pull |
| `pull-registration` | `duplex-codex` | n/a: a Codex task joins by `codex queue`, not by pull |
| `pull-registration` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and is no MCP server in a host |
| `pull-registration` | `opencode` | n/a: `duplex opencode` is started by its owner, not by a runtime host; its runtime endpoints are `proxy-runtime` |
| `pull-registration` | `waker` | n/a: the waker starts no pull session |
| `pull-registration` | `duplex-pull` | `crates/duplex/tests/adapter_fake.rs::a_pull_session_registers_as_its_runtime_and_is_never_claimed_for_or_woken_by_the_poll` |
| `pull-registration` | `duplex-pull` | `crates/duplex/src/identity.rs::a_pull_session_reads_on_demand_and_has_no_wake` |
| `pull-registration` | `duplex-pull` | `crates/duplex/src/mcp/tools.rs::a_pull_session_takes_the_id_it_gave_else_its_process_and_refuses_an_id_that_is_no_id` |
| `pull-registration` | `duplex-pull` | `crates/duplex/tests/broker_it.rs::a_pull_session_registers_as_its_runtime_and_reads_its_mail_only_when_it_asks` |
| `grok-turn-state` | `duplex-claude` | n/a: a Claude Code session joins by its inbox, not by pull |
| `grok-turn-state` | `duplex-codex` | n/a: a Codex task joins by `codex queue`, not by pull |
| `grok-turn-state` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and is no MCP server in a host |
| `grok-turn-state` | `opencode` | n/a: `duplex opencode` is started by its owner, not by a runtime host; its runtime endpoints are `proxy-runtime` |
| `grok-turn-state` | `waker` | n/a: the waker starts no pull session |
| `grok-turn-state` | `duplex-pull` | `crates/duplex/src/watch/grok.rs::a_grok_turn_is_busy_from_its_start_to_its_end_and_found_under_any_folder` |
| `grok-turn-state` | `duplex-pull` | `crates/duplex/tests/replay.rs::a_grok_event_log_replays_as_one_turn_marked_from_start_to_end` |
| `grok-runtime-clauses` | `duplex-claude` | n/a: a Claude Code session joins by its inbox, not by pull |
| `grok-runtime-clauses` | `duplex-codex` | n/a: a Codex task joins by `codex queue`, not by pull |
| `grok-runtime-clauses` | `codex-app-server` | n/a: `duplex_codex.py` runs its own app-server and is no MCP server in a host |
| `grok-runtime-clauses` | `opencode` | n/a: `duplex opencode` is started by its owner, not by a runtime host; its runtime endpoints are `proxy-runtime` |
| `grok-runtime-clauses` | `waker` | n/a: the waker starts no pull session |
| `grok-runtime-clauses` | `duplex-pull` | `crates/duplex/src/runtime/probe.rs::a_grok_server_passes_with_a_session_id_and_breaches_without_one` |
| `grok-runtime-clauses` | `duplex-pull` | `crates/duplex/src/watch/grok.rs::a_grok_log_with_rounds_and_no_turn_start_breaches_its_clause_at_start` |
| `grok-runtime-clauses` | `duplex-pull` | `crates/duplex/src/runtime/mod.rs::a_grok_host_that_names_no_session_is_unbound_and_one_that_names_it_is_not` |
| `grok-runtime-clauses` | `duplex-pull` | `duplex_broker/tests/test_runtime_breaches.py::test_a_grok_server_with_no_session_id_reports_its_unbound_breach` |
| `proxy-runtime` | `duplex-claude` | n/a: only `duplex opencode` runs proxy endpoints |
| `proxy-runtime` | `duplex-codex` | n/a: only `duplex opencode` runs proxy endpoints |
| `proxy-runtime` | `codex-app-server` | n/a: only `duplex opencode` runs proxy endpoints |
| `proxy-runtime` | `opencode` | `crates/duplex/src/opencode/config.rs::a_runtime_line_names_a_known_runtime_and_runs_its_headless_mode` |
| `proxy-runtime` | `opencode` | `crates/duplex/src/opencode/replies.rs::a_runtime_answer_is_its_json_answer_field_or_its_printed_text` |
| `proxy-runtime` | `opencode` | `crates/duplex/tests/opencode_fake.rs::a_runtime_endpoint_runs_its_headless_mode_once_per_delivery_and_registers_as_its_runtime` |
| `proxy-runtime` | `waker` | n/a: only `duplex opencode` runs proxy endpoints |
| `proxy-runtime` | `duplex-pull` | n/a: a pull session is a live session, not a proxy endpoint |
| `send-modes-declared` | `duplex-pull` | n/a: a pull session declares `auto` alone, under `pull-registration` |
| `mode-routes` | `duplex-pull` | n/a: a pull session has no route of its own; every mode waits for its `bridge_receive` (`pull-registration`) |
| `mode-at-delivery` | `duplex-pull` | n/a: nothing dispatches a delivery to a pull session; it takes its mail in `bridge_receive` (`pull-registration`) |
| `tasks-capability` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `task-notice-policy` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `task-tools` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `turn-state-source` | `duplex-pull` | n/a: Grok's turn state is `grok-turn-state`; Gemini CLI, Cursor and Devin record none the adapter can read |
| `wait-kind-closed-set` | `duplex-pull` | n/a: no pull runtime records what a turn waits for, so a pull session reports no `waiting_for` |
| `turn-reading-seq` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `turn-no-cache-claim-carries-reading` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `delivery-classes` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `reply-outcome` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `reply-reconcile` | `duplex-pull` | n/a: a pull session is a live session, not a proxy endpoint |
| `proxy-call` | `duplex-pull` | n/a: a pull session is a live session, not a proxy endpoint |
| `child-env-allowlist` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `limit-detection` | `duplex-pull` | n/a: the adapter reads no usage-limit record of a pull runtime, so it resumes none |
| `limit-report` | `duplex-pull` | n/a: the adapter reads no usage-limit record of a pull runtime, so it resumes none |
| `limit-answered-skip` | `duplex-pull` | n/a: the adapter reads no usage-limit record of a pull runtime, so it resumes none |
| `reset-civil-time` | `duplex-pull` | n/a: the adapter reads no usage-limit record of a pull runtime, so it resumes none |
| `reset-folds` | `duplex-pull` | n/a: the adapter reads no usage-limit record of a pull runtime, so it resumes none |
| `reset-codex-snapshot` | `duplex-pull` | n/a: a Codex rollout only |
| `waker-acts-on-listed` | `duplex-pull` | n/a: the waker starts no pull session |
| `waker-liveness` | `duplex-pull` | n/a: the waker starts no pull session |
| `waker-run-exclusion` | `duplex-pull` | n/a: the waker starts no pull session |
| `waker-reports` | `duplex-pull` | n/a: the waker starts no pull session |
| `runtime-breach-report` | `duplex-pull` | n/a: a Grok session's runtime clauses are `grok-runtime-clauses`; the other pull runtimes have none |
| `runtime-unbound-report` | `duplex-pull` | n/a: a Grok host's unbound report is `grok-runtime-clauses`; the other pull hosts always bind |
| `runtime-outbox` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `title-follows-rename` | `duplex-pull` | n/a: no pull runtime's session record names a title to follow |
| `title-form` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `title-refused` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `name-case-fold` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `one-adapter-per-session` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `notices-on-demand` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `codex-notice` | `duplex-pull` | n/a: a Codex task only |
| `flow-tools` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `flow-check-approved` | `duplex-pull` | n/a: checks run only in `duplex flow runner` |
| `flow-check-exec` | `duplex-pull` | n/a: checks run only in `duplex flow runner` |
| `flow-runner-token` | `duplex-pull` | n/a: checks run only in `duplex flow runner` |
| `spawn-own-host` | `duplex-pull` | n/a: only the waker starts workers; a pull session asks for one through its tools (spawn-tools) |
| `spawn-policy-first` | `duplex-pull` | n/a: only the waker starts workers; a pull session asks for one through its tools (spawn-tools) |
| `spawn-clean-worker` | `duplex-pull` | n/a: only the waker starts workers; a pull session asks for one through its tools (spawn-tools) |
| `spawn-stop` | `duplex-pull` | n/a: only the waker starts workers; a pull session asks for one through its tools (spawn-tools) |
| `spawn-tools` | `duplex-pull` | n/a: the code is `duplex mcp`'s own, shared with `duplex-claude` and proved there; a pull host changes only how its session joins, is woken and is watched (the pull clauses) |
| `pull-host` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `pull-registration` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `grok-turn-state` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `grok-runtime-clauses` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
| `proxy-runtime` | `flow-runner` | n/a: `duplex flow runner` is not a binding: it registers nothing, takes no delivery and offers no tools |
