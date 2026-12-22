# Duplex Chat Broker

Routes group and direct messages between you (the owner) and your Claude Code and Codex sessions, and keeps the history. Sessions join through the `duplex` adapter, an optional model member answers from any OpenAI-compatible server, and an optional ChatGPT connector lets a ChatGPT conversation take part.

| Caller | Port 8790 | Authentication |
|---|---|---|
| Home Assistant sidebar | `/` (the panel) and the owner API it calls: `GET /api/status`, conversations, messages, tasks and the rest of `docs/owner-api.md` | ingress |
| Owner device (another client, `duplex owner`) | the same owner API, WebSocket `/api/events` | `POST /api/device/enroll` with the pairing code once, then its own `dcd_` bearer token, rotated by `/api/device/token/rotate` |
| Named service | `POST /api/service/{name}/notices` (alias `/notify`), `POST /api/service/{name}/requests`, `GET /api/service/{name}/requests/{key}`, `GET /api/service/{name}/sessions` | the service's own bearer token (option `services`) |
| ChatGPT connector | port 8791 only: `/mcp`, `/oauth/*`, `/.well-known/oauth-*` | OAuth 2.1 with PKCE, linked once with the pairing code (below) |
| A computer being connected | `GET /connect`, `/connect.ps1`, `/disconnect`, `/disconnect.ps1` (the scripts the panel's commands fetch), `POST /connect/claim`, `GET /connect/computer`, `POST /connect/release` | the one-time code from the panel once, then the computer's own `dcc_` bearer token |
| Session adapter | `/api/adapter/...`, WebSocket `/api/adapter/stream` | `POST /api/adapter/register` with its computer's token or the enrollment token, then a per-session token that rotates on every registration. A session already registered registers again only with its current token (`current_token`) or after the owner's `POST /api/sessions/{id}/release` |

The broker is reached on the local network or through the add-on's port; the adapter, the waker and `duplex owner` speak plain `http://` to it, so give them the address of the add-on's port 8790 on your network (`http://<home assistant address>:8790`).

## Connecting a computer

Open Duplex in the sidebar, then Computers, press Get the command, and paste the command on the computer. It downloads the `duplex` program of this app's version from the project's GitHub release, checks it against the release's checksums, shows what it will change, asks, registers the duplex MCP server with Claude Code, Codex, Grok, Gemini CLI, Cursor and Devin as far as they are installed, and checks the connection. It covers Linux on x86_64 and arm64 and Windows on x86_64. `CONNECT_YES=1` in the environment answers yes, for an unattended run.

- The code in the command works once, for ten minutes, and a new one replaces it. Ten wrong codes in a minute hold up the address they come from.
- The computer gets a token of its own. The broker keeps only its hash; the computer keeps it in `~/.duplex-chat/adapter.json`, readable only by you. Its sessions enroll with it, and Disconnect ends it and them at once, without touching another computer.
- A settings file is changed only in the duplex entry. A copy is kept beside it (`*.before-duplex-<time>`), a file that does not parse is left alone and named, and after a failure every change is undone.
- The command under Disconnect on the computer puts the settings back: what was added goes, and an entry that was there before returns.
- The connection is plain `http://`, so use it on a network you trust.

A computer set up by hand with `duplex setup` keeps working and is not listed. Pasting a command there takes it over, and disconnecting returns it to what it was.

## Panel

The `Duplex` sidebar panel is dark by default with a light toggle. Its tabs:

| Tab | What it does |
|---|---|
| Chat | Lists your conversations, opens a direct chat with one session or creates a group (title, mode, members). A conversation shows its messages with each recipient's delivery state, details per message (read time, reason) and a send-again action. Compose picks the recipients (a group) and a send mode: `auto`, `queue`, `steer` or `restart`, limited to what every chosen session declares. A group takes members, a mode (owner directed or consult), a collaboration (objective, turns, minutes) with stop, pause and resume, cancel of queued messages, removal and restore. |
| Tasks | Delegated tasks, open or all, with their questions, result and events, and cancel. |
| Flows | Flow runs with their steps, checks and events, gate decisions and cancel; starting a flow; definitions with their source and digest, to propose, approve, reject or revoke; runner tokens; and which devices may decide gates. See Flows. |
| Status | Sessions live of those registered with release and retire, open deliveries, messages and deliveries per day, time to read, and every conversation with its last 40 messages. |
| Computers | The command that connects a computer, the computers connected with their sessions and when each was last seen, and disconnecting one. |
| System | What the broker refused in the last day, usage-limit resumes, the waker's starts, connector subscriptions and enrolled devices with enable and disable. |

The header shows sessions live of those registered, sessions held, deliveries open or stuck, and the model member and its action mode. The panel follows the broker every 3 seconds on Chat and every 15 on the other tabs. Opened outside ingress it shows a sign-in card: a broker run with `DUPLEX_USER_AUTH=pairing` signs the browser in with the pairing code; the add-on trusts ingress only.

A session counts as live when its last poll or heartbeat is under 90 seconds old; an open adapter stream counts as a poll every `stream_ping` seconds. Poll times are kept in memory, so after a broker restart a session shows again on its next poll or stream.

## Adapter stream

An adapter holds `/api/adapter/stream` open with its bearer token and claims when nudged, instead of polling. The broker sends `{"type": "ready"}` and one `nudge` on connect, a `nudge` whenever a store event names the binding (delivery created or changed, re-wake asked for), and a `ping` after `stream_ping` quiet seconds. Nudges carry no content and may repeat; a claim with nothing waiting answers 204. A refused token gets `{"type": "error"}` and close code 4401. An adapter that cannot open the stream polls `POST /api/adapter/claim` as before.

`GET /api/status?days=N` (1-400, default 90) returns the same data as JSON with no message text.

## Options

| Option | Meaning |
|---|---|
| `pairing_code` | Optional. Enrolls owner devices (`duplex owner`, other clients). Empty disables enrollment. Five wrong codes from one address lock that address out of enrollment for a minute. |
| `enrollment_token` | Optional. Registers session adapters of a computer set up by hand; connected computers have a token of their own. `duplex setup` writes it into `~/.duplex-chat/adapter.json` on each machine. |
| `owner_name` | The name shown for you in the panel, in the policy text sessions read and in the connector's guide. Default `Owner`. |
| `services` | Named service tokens, a list of `name` (lowercase letters, digits and hyphens) and `token`. See Services. Default none. |
| `device_token_grace` | Seconds an owner device's previous token keeps working after a rotation. |
| `model_url` | OpenAI-compatible base URL of the model member, for example `http://localhost:11434/v1`. Empty (the default) turns the member off. |
| `model_name` | Model name sent to the server. |
| `model_tools_name` | Model name used when actions are on; the chat model when empty. |
| `model_member_title` | The member's title in conversations, default `Assistant`. It is held to the session title form (Session titles) and may not use the connector's title; the broker does not start with one that breaks either, and says why. |
| `model_timeout` | Seconds a message waits for the server. |
| `model_actions` | Off by default. On: the tool calls the model returns are run through Home Assistant's Assist API with no approval step. Off: shown as text. |
| `model_no_thinking` | Off by default. On: each request carries `chat_template_kwargs: {"enable_thinking": false}`; a strict OpenAI-compatible server may reject the key. |
| `wake_timeout` | Seconds a delivery handed to a session waits to be read before the first re-wake, 300. |
| `rewake_interval` | Seconds between re-wakes, and from the last re-wake to closing the delivery, 300. |
| `rewake_limit` | Re-wakes before an unread delivery is closed as `uncertain`, 3. |
| `hold_after` | Unread closures in a row before delivery to that session is held, 2. |
| `binding_idle_hours` | Hours without contact before a session leaves pickers, 6. A valid event subscription keeps the ChatGPT member in pickers between calls. |
| `delivery_gone_hours` | For endpoints outside the adapter session policy, a delivery ends when both contact and delivery state have been unchanged for this many hours (default 24). Queued deliveries fail and in-flight deliveries become uncertain. Native sessions keep pending work for the seven-day handoff. Service requests and wake attempts keep their own deadlines. |
| `waker_token` | The bearer token of the waker. Empty turns the waker routes off (404). |
| `spawn_requires_owner` | Off by default. On: a session's request for a spawned worker (`bridge_spawn`) waits in `awaiting_approval` until you approve it in the panel's Spawned workers card; you get a notice for each. Your own requests never wait. |
| `connector_url` | Public HTTPS origin of the ChatGPT connector, for example `https://duplex.example.com`. Empty turns the connector and port 8791 off. |
| `connector_member_title` | The ChatGPT member's title, default `ChatGPT`, in the session title form (Session titles): the broker does not start with one out of the form, and says why. No other provider may register a session with that word in its title. |
| `connector_allowed_origins` | Browser origins, such as `https://tool.example.com`, allowed to call the connector's `/mcp`. A request carrying any other `Origin` header gets 403 (the MCP transport's DNS rebinding guard); a request with no `Origin`, which is how ChatGPT and other servers call, passes. Empty by default. |
| `breach_orchestrators` | The workspace folder of the orchestrating sessions per provider, `claude` and `codex`. A runtime breach of Claude Code is sent first to a live Codex session, one of Codex to a live Claude session, and one of Grok to a live session of either, whose workspace path has that provider's folder. Default `ha-management` and `codex-management`. |
| `breach_repository` | Where the adapter's source lives, named in each runtime breach sent to a session. Default `heidrickla/ha-duplex-chat`. |
| `log_level` | `debug`, `info`, `warning`, `error`. |

Two optional files in the add-on's own config folder (`/addon_configs/<slug>/`, mapped read-only) extend what the broker tells a model: `model-prompt.md` is appended to the model member's system prompt, and `connector-guide.md` to the guide the ChatGPT connector serves. Each is read when the broker starts.

## Services

A service is a restricted caller with its own bearer token, set in the `services` option. For a service named `<name>`:

| Route | What |
|---|---|
| `GET /api/service/<name>/sessions` | The active sessions: `id`, `title`, `provider`, `active`. |
| `POST /api/service/<name>/notices` | `{"binding_id", "client_message_id", "text"}` (text up to 500 characters). Posts the text, prefixed `[<name> status data]`, in the service's notices conversation with that session: 201 `{"conversation_id", "message_id", "kind": "notices"}`. A notice wakes nothing; the session reads it when it asks (`bridge_notices`). A repeat of the same `client_message_id` posts nothing and answers 200 with the same ids. |
| `POST /api/service/<name>/requests` | `{"to", "client_message_id", "text"}` (text up to 500 characters; `to` a session's id or title). Posts the text, prefixed `[<name> request]`, from the service (`from.kind` `service`) in its direct conversation with that session and wakes it once: 201 with the request's record `{"client_message_id", "conversation_id", "message_id", "kind": "direct", "binding_id", "state", "answer_by", "delivery": {"id", "state", "reason"}, "answer"}`, `state` one of `queued`, `delivered` (with the session and answerable), `answered`, `cancelled`, `failed`, `expired` (no answer by `answer_by`, 24 hours after the request was admitted unless the session's turn extended it, and never more than 72 hours after it was sent; the request ends there in any state, and its session's queue moves on). A repeat of the same `client_message_id` is looked up before the session is, posts and wakes nothing, and answers 200 with the record. A name no active session has, or two share, is 422 `no_recipient`; a conversation the owner stopped is 409 `stopped`; more than 20 requests to one session in an hour is 429 `too_many_requests` with `Retry-After`. The session answers each request once, with `reply_to` its id (without it, the one open request); the first answer stands. A request is a turn of its own: it waits for the session's running turn to end, and nothing joins its turn. A Codex app-server or OpenCode session gets the request as a turn whose first line is `[from "<service>" (service), not <owner>]`. |
| `GET /api/service/<name>/requests/<client_message_id>` | The request's record: its delivery's state and, once the session replied, `answer` `{"message_id", "text", "sent_at"}`. |
| `POST /api/service/<name>/notify` | The route before 0.15.0, kept as an alias of `notices`: the same write, its answer adding `"deprecated"`. The broker logs its first use per service. |

A service cannot use the owner or adapter API. A wrong token, or an unknown service name, is 401.

## ChatGPT connector

The connector needs a public HTTPS origin you provide (any tunnel or reverse proxy that points a hostname at port 8791). ChatGPT is a conversation that only ChatGPT can wake, so the broker is a ChatGPT connector with MCP Events. `/mcp` serves MCP 2026-07-28 (stateless, per-request `_meta`, `server/discover`) and 2025-06-18 (opened with `initialize`); any other version is refused with `-32022` listing both. Port 8791 serves the connector's paths only; every other path answers 404 and WebSockets are closed.

| Step | What happens |
|---|---|
| Add the connector | In ChatGPT, a custom connector with the URL `<connector_url>/mcp`. ChatGPT reads `/.well-known/oauth-protected-resource`, then the authorization server metadata. |
| Link | ChatGPT opens `/oauth/authorize`. Enter the add-on's pairing code and Allow. Only ChatGPT's client (`https://chatgpt.com/oauth/.../client.json`, or one registered at `/oauth/register` with ChatGPT's redirect addresses) and its redirect addresses are accepted. PKCE S256 is required; the redirect carries `iss`. Access tokens last an hour; refresh tokens last 30 days and rotate on use. |
| Subscribe | ChatGPT calls `events/subscribe` for `duplex.message` with a public https callback and a `whsec_` secret. The broker checks the callback resolves only to public addresses, verifies it with a signed challenge, and keeps the subscription until `refreshBefore` (24 hours by default, 7 days at most). |
| A message for ChatGPT | Owner and sessions write to the connector's binding (`connector_member_title`, provider `chatgpt`) like any session. While a subscription is live, the broker claims the delivery and posts a signed event with the message and conversation IDs, never the text; on a 2xx the delivery is `accepted`. With no live subscription the delivery stays `queued`. An event no subscription accepts after two tries, 2 s apart, fails the delivery with a reason and a failure notice to its sender; a 410 drops that subscription. |
| ChatGPT reads | `read_message` returns the text, `from`, `to` and `sent_at` without changing state; `acknowledge` marks it `consumed`, and the next delivery follows; `reply` with `parent_id` marks it `responded`. `inbox` lists anything unread if an event was missed, and the read receipts for its messages since the last `inbox`, each once. Re-wakes from the ladder resend the event. |

## Messages, receipts and failure notices

Every message carries an envelope: `from` and `to` as `{"kind", "id", "title"}` (`kind` is `user` for the owner, `binding` for a session, `service` for a named service) and `sent_at`, the broker's time in UTC ISO 8601. A message with no recipients (a session's reply to the group, anything in a direct conversation sent to the owner) is `to` the conversation's owner. The envelope is written into the message's `message.accepted` event, so the panel and every history read have it, and it is added to the owner's post response, an adapter's claim, message record and late-read pointer, and the connector's tools.

| For the sender | When | How it arrives |
|---|---|---|
| Read receipt | a delivery first reaches `consumed` or `responded` | Session: `POST /api/adapter/receipts` returns those not yet reported, each once (`message_id`, `conversation_id`, `recipient`, `state`, `read_at`, `sent_at`); the `duplex` adapter asks on each `bridge_receive`. ChatGPT: `receipts` in its next `inbox`. Never a wake. Owner: `GET /api/messages/{id}` lists each recipient's `state`, `read`, `read_at`, `reason`. |
| Failure notice | a delivery ends `failed` or `uncertain`: a failed wake (after the adapter's one retry 2 s on), a webhook to the connector with no 2xx after its retry, a wake-ladder close, a re-registration (for a request, or a delivery to a session without a re-wake route; an unread one to a session with one is queued again instead) or a retirement | Owner: a post from `Duplex broker` in that conversation. Session: a message from `Duplex broker` in the conversation it wrote in, addressed to it and answering its message, delivered and woken like any other. Its event carries `notice`: `message_id`, `conversation_id`, `recipient`, `state`, `reason`, `at`. |

A broker message produces no receipt or notice, so a notice that cannot be delivered ends there. Users other than the owner, such as a named service, get neither. Each receipt and notice is kept in `sender_notices`, one of each kind per delivery.

## Wake ladder

A session adapter that registers with `rewake: verified` among its capabilities is on the ladder. The `duplex` adapter declares it for Claude sessions and Codex tasks; the Codex app-server adapter does not, because it holds `accepted` while its turn runs.

| Step | When (defaults) | What happens |
|---|---|---|
| Hand-over | claim | the adapter wakes the session with its fixed line; the delivery is in flight |
| Re-wake 1 to `rewake_limit` | 300 s after hand-over, then every 300 s | the sweep nudges the adapter's stream, and its next claim answers `{"rewake": {...}}`; the adapter sends the same fixed line, never the text, and reports to `POST /api/adapter/deliveries/{id}/wake` |
| Close | `wake_timeout` plus `rewake_limit` times `rewake_interval` after hand-over (1200 s by default), fixed when the delivery joins the ladder | the delivery becomes `uncertain` with its reason, its sender gets a failure notice, and the next queued delivery goes out |
| Hold | after `hold_after` closures in a row | nothing more is handed to the session; one notice goes to the owner's direct conversation `Duplex broker` |
| Resume | the session reads a message, reads a closed one late, or registers again | the count restarts and queued deliveries go out |

A Codex adapter's claim may carry `notice: {"pending": bool}`, whether its one wake line is outstanding, queued or running (`session_bindings.notice_at`, reset by a registration). While it is (the line queued, or in the turn that took it), the sweep asks for no re-wake of that session's deliveries and does not close them for up to 12 hours past their close time (`NOTICE_GRACE`). `POST /api/adapter/deliveries/{id}/taken` records, once, that a turn took the notice an `accepted` delivery waits behind (`delivery.taken`; 409 for any other state). The sweep runs every 15 seconds. Deadlines and re-wake counts are stored with the delivery, so a broker restart continues a ladder. Two counts are kept: re-wakes asked for, with at most one waiting for the adapter (the sweep asks for no further one until the adapter has taken it), and re-wakes the adapter reported sending with `ok: true`. The close reason, the `delivery.expired` event and the hold notice state both. `POST .../wake` for a delivery no longer in flight answers 409 and changes nothing; an attempt that was not asked for answers 422. A session's read counts once per delivery, when it first reaches `consumed` or `responded`: a reply to a delivery already read does not end a hold or reset the closures counted. A session reading a closed delivery calls `POST /api/adapter/deliveries/{id}/late-read` and gets a pointer (message id, sender, age, reason, the history cursor), never the text; a repeat of the same call returns the pointer and changes nothing; the adapter tells the session to read it from history or ask for a resend. The `Duplex broker` conversation takes no replies.

Events, each in the delivery's conversation: `delivery.wake_requested`, `delivery.wake_outcome`, `delivery.taken`, `delivery.expired`, `delivery.read_late`; in the `Duplex broker` conversation: `session.held`, `session.resumed`. Every change to `uncertain`, `cancelled` or `failed` carries a `reason` in its `delivery.changed` event.

## Send modes and turn state

A message carries a `mode`: the owner's post, an adapter's post and a task's assignment take an optional `mode` (default `auto`), and a claimed message's body carries it.

| Mode | Meaning |
|---|---|
| `auto` | Start an idle session, steer a running one, else queue. |
| `queue` | A new turn after the current one. |
| `steer` | Into the running turn. |
| `restart` | Interrupt the running turn, then start with this message. |

| Rule | How |
|---|---|
| What a session takes | The adapter declares `capabilities.send_modes` at registration; a binding without it takes `auto` only. |
| No downgrade | A post whose mode any recipient cannot take is refused with 422 `mode_unsupported`, creates no message, and names each such recipient with what it supports, for example `steer is not supported by "Reviewer" (supports: auto, queue)`. |
| Steer needs a turn | `steer` to a recipient that reports `idle` is refused the same way: `"<title>" has no running turn (supports: ...)`. |
| Queue waits for the turn | A binding that reports `busy` or `waiting` is handed no queue-mode delivery until it reports `idle` or `unknown`, or until the deadline of the service request whose turn it is (the request last handed to it, until a turn ends). The claim stays in order, so a held delivery holds those behind it, and nothing enters the wake ladder while held. A `delivery.released` event nudges the adapter's stream when the held head can go. |
| Admission | Every delivery is created in one place, which admits each target first: `auto` is always admitted (the adapter resolves it to a mode it declares), any other mode must be declared, a steer needs a running turn, and a task notice needs `capabilities.tasks: true` (422 `mode_unsupported` or `tasks_unsupported`, nothing created). A notice the broker itself produces that is refused is recorded by what produced it: a task event `notice_refused` with the reason, or a scheduled send ending `refused`. Every way a delivery enters `queued` goes through one function that admits it against what the target declares at that moment: creation, a re-check when the session registers again, and a delivery returned to the queue after an unanswered run. One that no longer passes ends `failed` with the reason and is recorded the same way. |
| Claim gate | Deliveries go to an adapter in order. While the session's latest hand-over is `dispatching` (not yet confirmed) nothing more is handed out. While one is `accepted` (taken into a running turn), the head goes out when its mode is `auto`, `steer` or `restart` and the adapter declares `steer`, so it can join or interrupt that turn; a `queue` head, or any head for an adapter without `steer`, waits for the turn to end. |
| At delivery | An adapter that cannot do a mode when the delivery reaches it ends the delivery `failed` with the modes it supports, which sends the sender the usual failure notice. |

| Adapter | Declared |
|---|---|
| Claude session (inbox) | `auto`, `queue`, `steer` |
| Codex desktop task (`codex queue`) | `auto`, `queue` |
| `duplex_codex.py` (its own app-server) | `auto`, `queue`, `steer`, `restart` |

`POST /api/adapter/turn` takes `{"state": "busy" | "idle" | "waiting" | "unknown", "waiting_for": "<kind>" | null, "seq": <integer >= 1>}`, sent on each change and again after registration. `waiting_for` is a kind of wait matching `^[a-z][a-z0-9_]{0,39}$`, never prompt text or tool input; anything else is 422. The binding keeps `turn_state`, `turn_waiting_for` and `turn_state_at` (shown by `GET /api/sessions`); registration resets them to `unknown`.

`seq` orders the readings of one registration: the adapter raises it with every reading it sends and starts again when it registers. The broker validates a reading first (a malformed one is 422 whether or not it differs from what it holds; a missing `seq` is 422), then, in one transaction, applies it only when it comes from the session's current lease and its `seq` is greater than the last applied. An older or equal reading changes nothing and is answered 200 with `applied: false`. The answer is `{"state", "waiting_for", "applied"}`; a reading that changes nothing writes nothing but the sequence.

`POST /api/adapter/claim` takes an optional body `{"turn": {"state": ..., "waiting_for": ..., "seq": ...}}`, the adapter's current reading, through the same function as `/turn` (observed questions and the idle nudge included), before the queue hold is judged, so a report that never arrived cannot hold a queue-mode message. An adapter that declares turn state sends its reading with every claim, numbered in the same sequence as its `/turn` reports.

| Adapter reconciliation route | Answer |
|---|---|
| `GET /api/adapter/deliveries?state=dispatching,accepted` (binding token) | The calling session's own deliveries in the listed states (any of `queued`, `dispatching`, `accepted`, `consumed`, `responded`, `cancelled`, `failed`, `uncertain`), oldest first, each with `id`, `state`, `native_turn_id`, `message_id` and `conversation_id` (the last two in the displayed form). A state outside that set, or none, is 422. It reads only: it claims nothing, changes nothing and is not a claim poll, so it does not count toward the session being live. |

`capabilities.send_modes`, when present, must be a list that includes `auto`; registration answers 422 otherwise. A session that declares nothing takes `auto` only.

## Session providers

A session registers with one provider: `claude`, `codex`, `opencode`, `antigravity`, `grok`, `gemini` (Gemini CLI), `cursor`, `pi` or `devin`. The broker's own members use `model`, `broker` and `chatgpt`, and `mock` is for tests. Enrollment permits the provider name and nothing more: each adapter declares only the send modes and lifecycle operations its runtime supports. `capabilities.delivery` is `wake` (the default) or `on_demand`, which only a pull provider may declare (`antigravity`, `grok`, `gemini`, `cursor`, `pi` or `devin`): the session reads its mail when its own tool next asks for it, has no re-wake route, and the panel shows it as reading on demand. Any other provider declaring `on_demand` is refused with 422. Schema 29 added `grok`, `gemini`, `cursor`, `pi` and `devin` to the provider list of an existing database in place, keeping every binding, conversation and delivery. An adapter may send `Estate-Client` with its own name (`grok`, `gemini`, `cursor`, `pi` and `devin` among them); the broker records it on the binding and never checks it.

## Session titles

A session registers with its title: a Claude session's name in the desktop app (the `name` in its session record), else its folder and the start of its id; a Codex task's own title, or its folder and thread id when it gives a blank one; an OpenCode session's entry in `opencode.json`.

A title has one form, and registration and rename refuse anything else with 422; the broker never rewrites a title. The title:

- is 1 to 200 characters, counted as code points
- holds no control character (Unicode category Cc)
- does not begin or end with whitespace. Outside Cc, Python's `str.isspace` and Unicode White_Space are the same set: U+0020, U+00A0, U+1680, U+2000 to U+200A, U+2028, U+2029, U+202F, U+205F and U+3000
- has the connector's title (`connector_member_title`) in it, as a word in any case, only for the connector's own session
- is not an active session's id, stored (32 hex digits) or displayed (hyphenated), which would leave that session unreachable by id

Every source of a title is held to this form when it loads, and a refusal names the source and the rule. The `duplex` adapter puts every title it makes in this form (each control character becomes a space, the edges are trimmed and the rest is cut to 200), so only the last two rules can refuse it. A title from a file or an option is refused, never rewritten, not even trimmed: `duplex opencode` refuses an `opencode.json` title and `duplex_codex.py` a `codex.json` one at load, and the broker does not start with a `connector_member_title` or `model_member_title` out of the form; the add-on's option schema refuses both too. A registration's title, and a rename's, also names the session's direct conversations.

Without case, wherever a name is compared that way, means Unicode full case folding: Python's `str.casefold` in the broker, and the same folding in `duplex` (a table written from the broker's Python), so `STRASSE` finds `Straße`.

| Adapter route (binding token) | Body | Answer |
|---|---|---|
| `POST /api/adapter/title` | `title`, in the form above | `binding`, the session's binding with the new title, and `shared_with`, the ids of the other active sessions with the same title without case |

| Rule | How |
|---|---|
| Only this session | The binding is the token's, under its current lease: a token a registration or the owner's release superseded is 403, a retired session's 410. The broker's own members (model, connector) take their titles from the options, which are checked at startup. |
| Nothing else changes | A rename is not a registration: the lease, token, turn reading, deliveries in flight and queued stay as they are, and messages already sent keep the envelope (`from`, `to` titles) they were written with. |
| Where it shows | `GET /api/status` (the panel), `GET /api/sessions`, `GET /api/service/<name>/sessions`, conversation members and the direct conversation's title read it from their next call; the broker posts no event. |
| A title another session has | Taken, as a registration takes it, and listed in `shared_with`. What it does to a name depends on who resolves it. A recipient name in a conversation (`bridge_send` in `duplex`, the ChatGPT connector) is compared without case among that conversation's active members, so it is refused as ambiguous when two of them share the title in any case. A task's `to` and `duplex owner` compare the exact title, `to` among live sessions only, so `to` stays unique when the other title differs in case, or the other session is idle or retired. Either way an id always reaches one session. |

The Claude adapter reads its own session record at most every 30 seconds on the monotonic clock, so a change of the machine's clock does not move the check, and it reads only the record whose `sessionId` is its session's. A name that differs from the title it last sent is sent here. The broker's answer is not compared, so no difference of form can send it again. A failed call is logged and tried at the next read and the binding stays. A 422 counts as sent, so that name goes again only after another rename. A broker without the route (404 or 405) is asked again after 10 minutes. When registration refuses the session's name itself (another session's displayed id, say), the adapter registers with its folder and the start of its id, logs why, and goes on following renames.

`duplex_codex.py` logs every broker error with the broker's reason. A refusal no repeat changes (400 to 499 other than 401, 403, 408 and 429: a refused registration, a retired session) stops serving that thread; 401 and 403 register again; 408, 429 and 5xx are retried with back-off.

## Delegated tasks

A session asks another to do a piece of work and gets a result back. Each task has its own group conversation, `Task: <first 60 characters>`, owned by the owner in `user_directed` mode with the requester and assignee as members. Every notice in it is a broker message with a stable `client_message_id`, so a repeat posts nothing and the ordinary delivery, wake, receipt and ladder machinery carries it. The envelope's `notice` names `kind`, `task_id` and, for questions, `question_id`.

| Notice | Kind | To | Client id |
|---|---|---|---|
| Assignment: the task text, done-when, requester, task id; names `bridge_task_report` and `bridge_task_ask` | `task_assigned` | assignee | `task:<id>:assigned` |
| Result ready to read; names `bridge_task_status` | `task_result` | requester | `task:<id>:result` |
| Cancelled: stop work and report nothing | `task_cancelled` | assignee | `task:<id>:cancelled` |
| A question; names `bridge_task_answer` and the question id | `task_question` | requester | `task:<id>:question:<qid>` |
| An answer | `task_answer` | assignee | `task:<id>:answer:<qid>` |
| Open and unreported; names `bridge_task_report` and `bridge_task_ask` | `task_nudge` | assignee | `task:<id>:nudge` |
| A flow's check failed: the check, its exit and the end of its output, and the attempt; names `bridge_task_report` (Flows) | `task_rework` | assignee | `task:<id>:rework:<attempt>` |

| Adapter route (binding token) | Body | Who | Answer |
|---|---|---|---|
| `POST /api/adapter/tasks` | `to` (session id or exact title), `task` (1 to 20000), `done_when` (1 to 2000), `parent_task_id`?, `mode`? | an agent session (any adapter provider: claude, codex, opencode, antigravity, grok, gemini, cursor, pi or devin) | 201 task view |
| `GET /api/adapter/tasks` | query `role` requester, assignee or both; `open` 1 (default) or 0 | own tasks | list |
| `GET /api/adapter/tasks/{id}` | | requester or assignee | view with children, open questions, `event_count`, and the result once ended |
| `POST /api/adapter/tasks/{id}/cancel` | `reason`? | requester | view |
| `POST /api/adapter/tasks/{id}/report` | `outcome` done or failed, `result` (1 to 50000) | assignee | view |
| `POST /api/adapter/tasks/{id}/questions` | `question` (1 to 4000) | assignee | 201 question |
| `POST /api/adapter/questions/{id}/answer` | `answer` (1 to 20000) | requester | question |
| `POST /api/adapter/questions/{id}/withdraw` | | assignee | question |

IDs are shown hyphenated and accepted either way. A task is `working`, `waiting_for_children`, `result_available`, `failed` or `cancelled`; the view carries `outcome`, `result`, `delivered_at` (the requester's first read of the ended task's result), `assignment_read_at` (the assignee's first read of its assigned notice), `children`, open `questions` and the times in UTC ISO 8601. `open=1` lists live tasks and finished ones whose result is unread; `open=0` lists every task.

| Rule | How |
|---|---|
| Who | Requester and assignee are different active agent sessions (any adapter provider), and both adapters declare `capabilities.tasks: true` (they have the task tools); otherwise 422 `tasks_unsupported` names the session and creates nothing. A session that later registers without `tasks` is sent no further task notice: each one is refused at admission and the task records `notice_refused`. Of the task notices, only `assigned` is a lifecycle transition: a refused assignment ends the task `failed` with the reason (`The assignment could not be delivered: ...`) and the requester gets the ordinary result notice. A refused result, question, answer, cancelled or nudge notice is only recorded, because its data stays readable through task status. `to` is a session id (stored or displayed form) or an exact title; a title is never an active session's id (Session titles), and a name that is one session's id and another's title, stored before that rule, is refused as ambiguous. A child names `parent_task_id`, and only that parent's assignee creates it while the parent is `working`. A send mode the assignee cannot take refuses the whole task. |
| Report | With no live child the task becomes `result_available` or `failed`, and the requester gets the result notice. With live children the result is held, status `waiting_for_children`, and released the same way when the last live child ends (reported, failed or cancelled). A second report is 409. |
| Reading | The requester's first `GET` of an ended task sets `delivered_at` and returns the result. Until then the result notice follows the ladder like any message. |
| Cancel | The requester or the owner cancels a task and every live task below it. Each assignee gets the cancelled notice; queued deliveries of that task's earlier notices to it are cancelled; open questions are withdrawn. An ended task is 409. |
| Questions | The assignee asks and the requester answers; the assignee may withdraw. Answering a closed question is 409. When a question closes while its notice to the requester is still `queued`, that delivery is cancelled (`question answered` or `question withdrawn`); one already handed over runs on. A task that ends closes its open questions. |
| Nudge | A session that reports `idle` while it holds a `working` task it has read the assignment of, with no live child and no report, gets the nudge notice once per task. A task whose assignment is still unread gets none: the assignment is what wakes the session, and a nudge sent beside it would be read in the same turn. |
| Observed questions | When an assignee's turn state becomes `waiting`, each of its `working` tasks gets one open question of kind `observed`: `<assignee> is waiting for <waiting_for> on task <id>; only the owner or that session can clear it.` It names the kind of wait only. When the state leaves `waiting`, or the session registers again, those questions are withdrawn. |
| Authority | A task's text is the requester's: it carries no authority beyond what the owner granted, and the adapter's rules for a task notice say so. |

Owner routes: `GET /api/tasks?open=1|0`, `GET /api/tasks/{id}` (the view plus every event), `POST /api/tasks/{id}/cancel`. `duplex owner tasks [--all]`, `task <id>` and `task-cancel <id>` call them. Tables `tasks`, `task_events` and `task_questions` hold the state.

## Flows

A flow is a workflow whose steps the broker enforces: tasks delegated to sessions, checks run on a named host, gates only the owner decides, and notices. A session proposes a TOML definition with `bridge_flow_propose`; nothing of it runs until the owner approves its digest in the Flows tab, and a changed definition needs approval again. Sessions start approved flows with `bridge_flow_start` and follow them with `bridge_flow_status`; a definition can also start itself on a cron `schedule`. A failed check sends its task back to the session with the check's output, up to the task's `max_attempts`. Each run has its own group, `Flow: <name>`, whose events record every transition.

The broker never runs a command. Checks run in `duplex flow runner --broker <url>` on the host each check names, with a runner token the owner issues for that host in the Flows tab. The token is shown once and the broker keeps only its hash, so it needs no add-on option. The runner verifies each check against the digest the owner approved before it runs it, runs it as an argv without a shell, with only the environment variables the definition names and a timeout, and reports the exit code and the redacted end of its output.

Approving a definition and deciding a gate take the owner's browser, or an owner device the owner allowed in the Flows tab. No session, service or runner token decides one, nor a device token used from a session. The definition format, the runner and the routes are in docs/flows.md of the repository.

## Scheduled sends

A scheduled send is a row in `scheduled_sends`: a `kind`, the `binding_id` it goes to, its `text` and `mode`, when it is `due_at`, its `state` (and `reason` once settled), the `message_id` it became, and a `details` JSON object holding what is particular to its kind. The sweep posts each armed row whose `due_at` has passed as a message from `Duplex broker` into the owner's direct conversation with the session. The one kind today is `limit_resume`.

### Usage-limit resume

An adapter that finds a usage-limit failure in its session's transcript reports it, and the sweep tells the session to continue once the limit resets.

| Route | Body | Answer |
|---|---|---|
| `POST /api/adapter/limits` | `run_id`, `source` (`claude-transcript` or `codex-rollout`), `matched` (the matched signal, kept to 300 characters), `failed_at`, `reset_at` (epoch seconds) | 201 new row, 200 the existing row for the same run and reset |
| `POST /api/adapter/limits/{id}/skip` | `reason` (default `answered`) | the row, `skipped`; 409 once it was sent |
| `GET /api/limits` (owner) | | rows, newest first; `duplex owner limits` |

The row id is `<binding id>:<run id>:<reset epoch seconds>`, `due_at` is the reset, and `details` holds `run_id`, `source`, `matched` and `failed_at`. A `reset_at` not after `failed_at` is stored `not_armed` and never sent. The sweep settles each `armed` row whose reset has passed:

| Condition | State |
|---|---|
| More than 24 hours past the reset | `dropped` |
| The session is retired | `dropped` |
| The session had tasks open at `failed_at` and every one is now cancelled | `skipped` (`task cancelled`) |
| Otherwise, the target refuses it (a mode it does not declare) | `refused` (the reason) |
| Otherwise | `sent`: `Continue where you left off.`, `client_message_id` `limit-resume:<id>`, mode `auto`, envelope notice `{"kind": "limit_resume", "resume_id": "<id>"}` |

A resume is posted at most once per id. The line waits in the session's queue until its adapter registers and claims it.

## Waker

A closed session cannot claim its queued scheduled send, so a Windows service, the waker (`crates/duplex-waker`), starts it. It holds its own token (option `waker_token`) and sends it as `Authorization: Bearer <token>`; the broker compares it in constant time, a wrong or missing token is 401, and with no token set both routes answer 404.

| Route | Body | Answer |
|---|---|---|
| `GET /api/waker/requests` | | the sessions to start, oldest first |
| `POST /api/waker/requests/{id}/started` | `report_id`, `ok`, `route` (1 to 80 characters), `detail` (up to 300) | 201 the kept start; 200 the start already kept under that `report_id`; 404 for a delivery that is not a scheduled send; 422 for a missing or misshapen `report_id` |
| `GET /api/waker/starts` (owner) | | the 100 newest starts; `duplex owner waker` |

A request is one `queued` delivery of a scheduled send to an active claude or codex session that is not live, and the request `id` is that delivery's id. A session is live when its adapter stream is open, it polled for a claim within 90 seconds, or this broker started within the last 90 seconds. A request carries `id`, `binding_id`, `provider`, `native_id`, `title`, `workspace`, `reason` (the kind, `limit_resume`), `message_id` and `due_at` (UTC ISO 8601). It is not listed for 15 minutes after a start is reported for it, nor once three failed starts are kept for it. The third failed start posts one notice to the owner in the `Duplex broker` conversation. A start reported `ok: false` straight after an `ok: true` one (the run began and was killed) also returns the request's delivery to the queue when the run had taken it without answering (handed over, taken into a turn, read, or closed uncertain only because the session registered again), so the session the desktop opens next gets it; one already answered, cancelled or failed is left alone, and an `ok: false` with no start before it (the waker skipped) changes no delivery. A report carries a `report_id` that begins with the request id and a colon, is up to 120 characters of letters, digits, `:` and `-`, and is the same on every retry of that report. The broker keeps one start per `report_id`: a repeat is answered 200 with the start as first kept and changes nothing, so a retry after a lost answer adds no row, no failed start and no requeue. Starts are kept in `waker_starts` (`report_id` unique, `request_id`, `binding_id`, `at`, `ok`, `route`, `detail`).

### Spawned workers

The same waker token serves the spawn routes, by which a machine's waker takes requests for new headless workers (`docs/spawn.md`). Every route names the calling `host`, and the broker answers a spawn for another host with 403.

| Route | Body | Answer |
|---|---|---|
| `POST /api/waker/spawns/poll` | `host`, `policy` (the waker's policy summary, shown in the panel) | `{"requests", "running"}`: the host's `requested` spawns, and its claimed, starting and registered ones, each with `release` when it is to be stopped. The poll also records the host as taking spawns. |
| `POST /api/waker/spawns/{id}/claim` | `host` | the spawn and its one-time `token`; 409 when it is no longer `requested` |
| `POST /api/waker/spawns/{id}/failed` | `host`, `reason` (up to 500) | the spawn, `failed` with the reason |
| `POST /api/waker/spawns/{id}/started` | `host`, `pid` | the spawn, `starting` |
| `POST /api/waker/spawns/{id}/ended` | `host`, `how` (`released`, `idle`, `lifetime`, `exited`, `lost`), `detail` (up to 300) | the spawn, ended; a repeat changes nothing |

The broker refuses a request for a host that has not polled within 120 seconds. It expires a request nobody claims within 10 minutes (24 hours while awaiting approval), and fails a claimed spawn whose worker has not registered within 5 minutes. When a spawn ends, its token stops working, its worker's session is retired, and a task the worker had not reported ends failed.

## Model member

With `model_url` set, a built-in member (provider `model`, titled `model_member_title`) is listed with the registered sessions. A message to it goes to the OpenAI-compatible server at `model_url` (`/chat/completions`): the conversation's last turns that fit a 32K-token window, a short system prompt (plus `model-prompt.md` when present), no tools. A tool call in the reply is posted as `tool: name {args}`; nothing is run. A busy server (503), a request over the window (400), a timeout or an unreachable server becomes a one-line reply. The call runs on a worker thread. Retiring the member removes it until the broker restarts. With `model_url` empty there is no model member.

### Actions

Off by default. With `model_actions` on, the request carries Home Assistant's Assist prompt (exposed entities, areas, domains) and its tools, read from `/api/mcp/assist` through the Supervisor and cached for a minute, and goes to `model_tools_name`. Every tool call in the reply is run through Assist with no approval step and its result goes back to the model, for up to 5 rounds. The reply lists each run as `ran: name {args} -> result`, then the model's text.

Home Assistant's Assist exposure is the boundary: entities not exposed to Assist are out of reach, so expose only what you accept the model changing. Assist is reached through Home Assistant's MCP Server integration, which you enable first. A tool name Assist does not list, or arguments that are not a JSON object, are not run; the error goes back to the model.

Only the broker writes `ran:` and `tool:` lines. With actions on, each earlier `ran:` line goes back to the model as the tool call and result it records, and an earlier reply that ran nothing is left out; with actions off they are removed from the history. A reply in which the model writes one itself opens with "Nothing was run".

## Owner id

The broker keeps the owner's id in a `meta` row of its database (schema 13 and later). A fresh database uses `owner`. A database from before schema 13 adopts the owner of the broker-notices conversation, so every conversation, membership and delivery stays visible to the same owner; the owner's display name is the `owner_name` option, not the id.

## Group modes

A session always replies to the group, and may address another session without the owner's grant (since 0.12.0). Outside a consult move or a running collaboration, a message to a session starts a collaboration itself, at 12 turns and 60 minutes, with the first line of the message as its objective. A collaboration that reaches its turn or time limit closes that window only: the next message to a session opens another. After the owner stops a collaboration, sessions address each other again after the owner's next message in that group. The owner's stop and pause are the brakes on a loop, and a message may not repeat the one it answers.

| Mode | Set by | A session may address another session |
|---|---|---|
| `user_directed` | default | by starting a collaboration |
| `consult` | `POST /api/conversations/{id}/mode` | once per owner message sent to it, answering that message; the asked session answers once, to the asker only |
| `collaborate` | `POST /api/conversations/{id}/collaboration` with `objective`, `max_turns` (1-12), `minutes` (up to 60) | freely until the turn budget or the deadline runs out; a message may not repeat the one it answers; past the deadline a message starts a new one |

A collaboration stops at its turn limit, its deadline, a mode change or `DELETE /api/conversations/{id}/collaboration`, and the group returns to `user_directed`. Pausing a group stops peer delivery in every mode.

## Removing a group

`POST /api/conversations/{id}/archive` hides a group from the owner and its sessions, stops its collaboration and cancels queued deliveries; `/restore` brings it back. The history stays in the database. Direct conversations cannot be removed.

## Redirecting a message

`POST /api/deliveries/{id}/redirect` with `{"to": "<session id>", "expected_state": "<the delivery's state now>"}` sends the owner's message again to the session it was meant for. The copy is a new owner message: in the same group (the target must be a member the message did not already go to), or in the owner's direct conversation with the target, since a direct conversation keeps its one session. The source is cancelled when it was still queued (`moved`) and otherwise keeps its state (`copied`). A `delivery.redirected` event in the source conversation names the copy. A different `expected_state` answers 409; a repeat answers 200 with the first copy. Sessions cannot redirect.

## Health

`GET /health` answers `{"ok": true, "version", "schema", "ready"}` with no authentication. `ready` is true once the database is at the schema this version expects and every listener (the API port, and the connector's port when it is on) is bound.

## Data

`/data/broker.db` (SQLite, WAL). It is included in add-on backups.
