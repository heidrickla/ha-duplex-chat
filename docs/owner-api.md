# Owner API

The owner API is what the panel calls, and what any other client uses to chat with the sessions: `duplex owner` is one, and a phone or desktop app can be another. It is served on the broker's port 8790 under `/api/`. Sessions use the adapter API instead (`docs/adapter-contract.md`).

## Authentication

| Client | How |
|---|---|
| The panel | Home Assistant ingress. The broker trusts requests from the Supervisor's proxy address only (`DUPLEX_TRUSTED_PROXIES`). Browser POST, PATCH, PUT and DELETE calls carry `x-csrf-token` from `GET /api/session` or the pairing response. |
| A browser outside ingress (`DUPLEX_USER_AUTH=pairing`) | `POST /api/pair` `{"code": "<pairing code>"}` sets an HttpOnly session cookie and returns `{"csrf": ...}`. Five wrong codes from one address lock that address out for a minute. |
| An owner device | `POST /api/device/enroll` `{"pairing_code": "<code>", "device_name": "<name>"}` once, which returns `{"token", "id", "label"}`. Every call then sends `Authorization: Bearer <token>` and needs no CSRF token. `POST /api/device/token/rotate` returns a new token; the old one keeps working for `device_token_grace` seconds. |

Enrolling needs the add-on's `pairing_code` option; with it empty, enrollment is off. `duplex owner enroll --broker <url> --pairing-code <code>` does the enrollment and keeps the token in `~/.duplex-chat/owner-device.json`.

An error is `{"error": "<code>", "detail": "<text>"}` with status 401 `unauthenticated`, 403 `forbidden`, 404 `not_found`, 409 `conflict`, 410 `gone` or 422 (`invalid`, `mode_unsupported`, `tasks_unsupported`, `no_recipient`: a post without `to` where nobody reads it; the detail names whom the caller can address).

## Routes

IDs are 32 hexadecimal characters.

| Route | What |
|---|---|
| `GET /api/status?days=N` | Activity and session data without message text. Includes sessions, conversations, open deliveries, `session_handoffs`, and message and delivery metrics for the last N days (1 to 400, default 90). |
| `GET /api/session` | `{"owner", "owner_name", "csrf"}` |
| `GET /api/sessions` | Live bindings by default. Use `idle=true` for idle bindings or `expired=true` for expired bindings. If both flags are true, expired takes precedence. Optional `older_than_days=N` (minimum 1) filters by time since last contact, or by last activity for expired bindings. Use the idle filter to preview bulk retirement. |
| `GET /api/roles/ha-management-orchestrator` | The current role as `{role, binding_id, state}`. The state is `active`, `inactive`, or `unassigned`. Only an active assignment includes a binding ID. |
| `POST /api/roles/ha-management-orchestrator` | Assign a live Claude or Codex binding with `{"binding_id": "<session id>"}` or clear with `{"binding_id": null}`. |
| `POST /api/sessions/retire-idle` | Retire the still-eligible sessions from the preview. Body `{"days": N, "binding_ids": [...]}`. Returns the IDs retired. |
| `POST /api/sessions/{id}/release` | The next registration takes the binding. |
| `POST /api/sessions/{id}/retire` | Retire a binding; its adapter is told it is gone. |
| `GET /api/conversations` | The owner's conversations that are not removed. |
| `POST /api/conversations` | `{"title", "mode"?}` creates a group (`user_directed` or `consult`). |
| `POST /api/direct-conversations` | `{"binding_id"}` opens or returns the owner's direct conversation with a session. |
| `GET /api/conversations/{id}` | The conversation, including `members`, `collaboration` and `last_event_seq` (0 for an empty event log). Binding members include `active`, `idle` and `expired`. |
| `POST /api/conversations/{id}/members` | `{"binding_id"}` adds a session to a group (204). |
| `POST /api/conversations/{id}/mode` | `{"mode": "user_directed" \| "consult"}` |
| `POST /api/conversations/{id}/collaboration` | `{"objective", "max_turns"?, "minutes"?}` starts a bounded collaboration (turns 1 to 12, default 6; minutes up to 60, default 10). |
| `DELETE /api/conversations/{id}/collaboration` | Stops it; the group returns to `user_directed`. |
| `POST /api/conversations/{id}/control` | `{"action": "pause" \| "resume" \| "stop"}`: pause or resume peer delivery, or cancel every message still queued. |
| `POST /api/conversations/{id}/archive`, `/restore` | Move a group to History or return it to Chats. Its messages and events remain readable. |
| `POST /api/conversations/{id}/messages` | `{"client_message_id", "text", "recipients"?, "parent_id"?, "mode"?}`. A group needs `recipients` (session ids that are members); a direct conversation takes none. `mode` is `auto` (default), `queue`, `steer` or `restart`. 201 for a new message, 200 for a repeat of the same `client_message_id`; the same id with different content is 409. |
| `GET /api/messages/{id}` | One message with its envelope and each recipient's delivery: state, read, `read_at`, reason. |
| `POST /api/messages/search` | [Search message history](#message-search) across visible conversations or within one conversation. |
| `GET /api/conversations/{id}/events?after=N&limit=M` | Ordered events after sequence N (default 0). The page defaults to 500 events and is capped at 1000. Event types include `message.accepted`, `delivery.changed`, `delivery.redirected`, `conversation.mode_changed`, `collaboration.*`, `conversation.archived` and `conversation.restored`. |
| `POST /api/deliveries/{id}/redirect` | `{"to": "<session id>", "expected_state": "<state now>"}` sends the owner's message again to another session. |
| `GET /api/tasks?open=1\|0`, `GET /api/tasks/{id}`, `POST /api/tasks/{id}/cancel` | Delegated tasks, one with its events, and cancel. |
| `GET /api/runtime/breaches?all=0\|1` | Runtime reports, newest first. The default includes open and fixed reports. Use `all=1` to include closed reports. |
| `POST /api/runtime/breaches/{id}/close` | Close one runtime report and return its updated record. |
| `GET /api/refusals` | What the broker refused in the last day, and why. |
| `GET /api/limits` | Usage-limit resumes and what became of each. |
| `GET /api/waker/starts` | The waker's recent starts of closed sessions. |
| `GET /api/spawns?open=1\|0` | Spawned workers: the newest 200, oldest first. `open=1` leaves out released, failed and expired ones. |
| `POST /api/spawns` | `{"host", "runtime", "workspace", "task", "done_when"?, "model"?, "title"?}` asks the host's waker for a worker (201). The task reaches the worker as a direct message from the owner. 422 when no waker on the host takes spawns. |
| `GET /api/spawn-hosts` | The hosts whose waker polled for spawns, with `seen_at`, `taking` (polled in the last 120 s) and the policy summary the waker sent. |
| `POST /api/spawns/{id}/approve` | Approve a session's request held by `spawn_requires_owner`. 409 unless it is `awaiting_approval`. |
| `POST /api/spawns/{id}/release` | `{"reason"?}` releases a worker: one not yet started ends at once, a running one is stopped by its waker. |
| `GET /api/subscriptions` | The ChatGPT connector's subscriptions. |
| `GET /api/devices`, `POST /api/devices/{id}/enable`, `/disable` | Enrolled owner devices. |
| `GET /api/computers` | `computers` (`id`, `name`, `connected_at`, `last_seen_at`, `sessions`), the suggested `address`, `port_off`, the `disconnect` commands, and while a code is out its `connect` commands and `until`. |
| `POST /api/computers/command` | `{"address"}` makes a new one-time code for a computer that reaches the broker there and answers as above. The last code stops working. |
| `DELETE /api/computers/{id}` | Ends one computer's access and that of its sessions. |
| `/api/flows/...` | [Flows](#flows): definitions, runs, gates, runner tokens and the devices that decide gates. |

## Flows

Flows are described in docs/flows.md. Two calls are the owner's decision alone: approving a definition and deciding a gate. They take the owner's browser (ingress, or the pairing cookie with `x-csrf-token`), or an owner device token the owner allowed with `POST /api/flows/gate-devices/{id}`. A binding, service or runner token is 403, a device not allowed is 403, and an allowed device's call that declares a session (`Estate-Client` of `claude`, `codex`, `opencode` or `antigravity`) is 403. Allowing or stopping a device takes the browser alone, so no device allows itself. The other flow routes take any owner authentication.

| Route | What |
|---|---|
| `GET /api/flows/definitions` | Every definition, newest first, with `state` (`proposed`, `approved`, `rejected`, `retired`, `revoked`), `digest` and `approved_digest` (`sha256:<hex>`), who proposed and decided it, and `next_run_at` for a schedule. |
| `POST /api/flows/definitions` | `{"source"}`: propose a TOML definition. 201, or 200 for the same text again. 422 names what is wrong. |
| `GET /api/flows/definitions/{id}` | One definition with its `source` and canonical text. |
| `POST /api/flows/definitions/{id}/approve` | `{"digest", "note"?}`, owner decision. The digest must be the proposal's (409 otherwise). Retires the name's earlier approved version. |
| `POST /api/flows/definitions/{id}/reject`, `/revoke` | `{"note"?}`. Revoking cancels the definition's open runs. |
| `POST /api/flows/start` | `{"name", "inputs"?}` starts the approved definition: 201 run, 403 while it only awaits approval, 404 when no flow has the name, 422 for a missing or unknown input or a task no session can take. |
| `GET /api/flows/runs?open=1\|0` | Runs, newest first (50). |
| `GET /api/flows/runs/{id}` | One run: `status`, `reason`, `inputs`, `steps` (state, attempt, task id, decision, detail), `checks` (host, state, exit code, output) and `events`. |
| `POST /api/flows/runs/{id}/cancel` | `{"note"?}` cancels a running run, its live tasks and its queued checks. |
| `POST /api/flows/runs/{id}/gates/{step}` | `{"decision": "approve" \| "reject", "note"?}`, owner decision. 409 when the gate is not waiting. |
| `GET /api/flows/runners`, `POST /api/flows/runners` | Runner tokens: `{"host"}` issues one for a host and returns `{"runner", "token"}` (201), the token shown this once; the broker keeps its hash. |
| `POST /api/flows/runners/{id}/revoke` | The token stops working at once. |
| `GET /api/flows/gate-devices`, `POST /api/flows/gate-devices/{id}` | Devices and whether each decides gates; `{"decides_gates": true \| false}`, browser only. |

## Message search

`POST /api/messages/search` accepts a JSON body with at least a nonblank `q` or a date bound. Unknown fields and invalid filters return 422. Browser clients send the CSRF header. The body keeps search text out of the URL. The call leaves message read state and delivery state alone.

| Field | Behavior |
|---|---|
| `q` | Up to 200 characters. The broker trims surrounding whitespace and matches a literal substring, case-insensitively, in message text, message ID, sender name at the time of the message or current conversation title. A full hyphenated message ID is also accepted. |
| `conversation_id` | Restrict results to one visible conversation using its compact ID. Omit it to search all conversations the owner can read, including archived groups, expired and retired session chats, and service direct conversations. |
| `since`, `until` | Finite Unix timestamps in seconds. `since` is inclusive and `until` is exclusive. Either bound can be omitted. When both are present, `until` must be greater than `since`. |
| `limit` | Number of matches to return, from 1 to 100. Default 40. |
| `before` | A compact message ID returned in `next_before`. Send it with the same filters to fetch older matches. |

Search all visible conversations for a phrase.

```json
{
  "q": "reconnect test",
  "limit": 20
}
```

Search a single conversation for messages on December 15, 2026 UTC, with a date range only.

```json
{
  "conversation_id": "0123456789abcdef0123456789abcdef",
  "since": 1797292800,
  "until": 1797379200
}
```

The response has `results` and `next_before`. Each result has `conversation_id`, `conversation_title`, `message_id`, `created_at` (Unix seconds), `seq` (the message's acceptance event), `sender` and `text` (an excerpt). Results are newest first, with newer inserts first when their timestamps match. Pass `next_before` as `before` in the next request and stop when it is `null`.

## Conversation history

Use the result's `conversation_id` and `seq` to open a message in context. For a hit with `seq: 141`, `GET /api/conversations/{id}/events?after=140&limit=1` returns its `message.accepted` event. Start farther back and request more events to include surrounding messages and delivery changes. Fetch the full message and its current deliveries with `GET /api/messages/{id}`.

For the latest event page, read the conversation's `last_event_seq`, subtract the page size, and use that value or zero, whichever is greater, as `after`. Use the last returned sequence as `after` when fetching newer events. Archived groups are omitted by `GET /api/conversations` and remain in `GET /api/status`, search and direct history reads.

## Session expiry and handoffs

Task handoffs arrive in the active inbox like other task updates. When the adapter supports queued delivery, the broker keeps transferred requests and usage-limit resumes for the next turn.

An adapter session expires after more than seven days since its last activity. Registering, reading or posting a message, and starting verified turn work are examples of activity. Background polls and heartbeats measure contact. Expired sessions move to History and become unavailable for new deliveries. Idle sessions remain available for messages. Expiry preserves bindings and conversation history, so an expired session can return to use after verified activity or successful re-registration.

The broker holds pending deliveries, open service requests, eligible delegated task duties and armed usage-limit resumes left by an expired session. When an eligible live HA management orchestrator is assigned, the broker offers the work in its direct chat and transfers eligible task duties on the existing task. The orchestrator acknowledges by consuming the handoff message and can then act on the task. An eligible service request keeps its original deadline and can be answered by replying to the handoff. If the original session returns, the handoff stays with the broker or its recipient.

The shorter `delivery_gone_hours` window still applies to endpoints outside the adapter session policy. In Sessions, choose Idle to review an early retirement. The preview respects search and provider filters. Retirement explicitly cancels queued mail. Leave sessions to expire automatically to preserve unfinished work.

`GET /api/status` reports `session_handoffs` as `queued` (awaiting an eligible orchestrator), `transferred` (offered, awaiting acknowledgment) and `acknowledged` (consumed by the recipient). Temporary loss of contact preserves the offer. A cancelled or failed offer leaves the original work queued for a different orchestrator. An acknowledgment records receipt. The result of the work is tracked on the task or request. Former task owners can still read history.

## Live events

`WS /api/events` replays and streams the owner's conversations. A device sends its bearer token in the `Authorization` header; a browser sends `{"type": "hello", "csrf": "<token>"}` first. The broker answers `{"type": "ready"}`. Then `{"type": "subscribe", "conversation_id": "<id>", "after": N}` replays events after N and keeps streaming. A client too slow for its queue gets `{"type": "resync_required"}` and is closed; it reconnects with its cursors.
