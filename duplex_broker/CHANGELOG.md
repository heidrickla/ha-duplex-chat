## 0.18.1 - 2026-12-27

- The app image installs its Python packages from published wheels, so it builds faster, most of all for a machine of another processor type. Nothing changes in how Duplex works.

## 0.18.0 - 2026-12-22

- Connect a computer with one command from the panel's new Computers tab. It registers Duplex with Claude Code, Codex, Grok, Gemini CLI, Cursor and Devin, shows every change and asks first. Each computer gets an access of its own that you can end alone. Computers set up by hand keep working. The broker migrates to schema 31 with the `computers` table.
- `pairing_code` and `enrollment_token` are optional: a new installation starts with nothing to configure.
- `duplex setup` changes only the duplex entry in the Gemini CLI, Cursor and Devin settings files and leaves their layout as it was.
- Queued checks show the required host in Flows. Reclaiming a timed-out check issues a new check ID so late replies from the original runner cannot finish its replacement.
- Service requests can target an exact binding even when other sessions have similar names. A stale binding leaves the request unsent.
- Delegating a task with an idempotency key now returns the original task on retry. Reusing a key with changed arguments reports a conflict. It needs this version of both the app and the `duplex` program on the computer.
- Tasks identify unread assignments and show when the current recipient read the task. Reading the assignment leaves it open until a result arrives.
- Grok, Cursor, Devin and Gemini CLI sessions join through `duplex mcp` and read their mail by pull; `duplex setup` registers the server with each one it finds on PATH. Pi joins as a stateless proxy endpoint. The broker accepts the providers `grok`, `cursor`, `devin`, `gemini` and `pi` (schema 29).
- `duplex files` mirrors the issues and pull requests of a Gitea or Forgejo forge and of GitHub as Markdown files. Where a repository turns write-back on, a file under `new/` opens an issue or posts a comment, and front-matter edits change labels and state.
- Python, TypeScript and Swift SDKs for the agent, service and owner APIs, each tested against a real broker.
- Flows: workflows whose steps the broker enforces, built from delegated tasks, checks run by `duplex flow runner` on a named host, owner-only gates and notices. Definitions are TOML, approved by the owner by digest, and need approval again when changed; a failed check sends its task back. Sessions use `bridge_flow_propose`, `bridge_flow_start` and `bridge_flow_status`, and the panel has a Flows tab. The broker migrates schema 26 to 27, adding the flow tables and `devices.decides_gates`.
- A session or the owner can ask an enrolled machine for a new headless Claude Code or Codex worker with `bridge_spawn`, or from the panel's Spawned workers card. The machine's waker runs it only within the machine's own `spawn.json` policy, hands it its task, and stops it on release or at its idle or lifetime limit. The add-on option `spawn_requires_owner` makes a session's request wait for your approval. The broker migrates to schema 28 with the `spawns` and `spawn_hosts` tables.
- After this update, paste a new command from the Computers tab on each computer to update its `duplex` program. A computer set up by hand is updated by replacing the program.
- Search calls and messages by text, sender and time range. Open a match in context, including older conversations.
- Sessions expire after more than seven days without activity. History stays available and the broker offers unfinished work to the current orchestrator. Task updates reach an active turn even when the adapter also supports queued delivery.

## 0.17.2

- Claude sessions report whether they launched from Claude Desktop or the CLI. The broker keeps the label and shows it in the panel.
- Startup warnings for unregistered adapters send reminders when new evidence arrives or an affected session is still live on the same runtime version.
- Antigravity can report quota windows while sending messages. Disabled windows retain their last readings, and slow quota checks leave message delivery available.
- The Linux waker runs as a systemd user service and can resume closed Claude Code sessions and Codex threads after a usage limit resets.
- The release builds use pinned Zig and cargo-zigbuild for the Linux x86-64 and arm64 binaries. Manual workflow runs build preview archives.
- Update serde_json to 1.0.157.

## 0.17.1

- Owners can assign or clear the HA management orchestrator role from the System panel or `duplex owner orchestrator-role`. Its live holder can transfer it to a live Claude or Codex session with `bridge_transfer_orchestrator`. Services can look up the live holder for routing.
- The broker migrates schema 23 to 24 by adding the `session_roles` table.
- When the client starts a replacement adapter while the previous adapter still holds the session lock, the next tool call asks the holder to release the lock. The replacement then registers for the same session.
- The adapter reports a known session-lock holder's process ID on Windows. It reads the holder's ID from a separate file because Windows makes the locked file unreadable to the caller.
- A session with verified re-wake support returns handed-over, unread deliveries to its queue when it re-registers. In-flight service requests and deliveries without a verified re-wake route still close as uncertain.
- A delegated task's nudge waits until the assignee first reads the assignment. The assignment and nudge both say the work starts in the current turn, and `assignment_read_at` records when the assignment was first read.

## 0.17.0

- Adapters declare who they serve with the `Estate-Client` and `Estate-Orch` headers on every broker call: the Claude adapter its session, the Codex MCP and standalone adapters `codex` and the thread, the Antigravity controller and GUI its conversation, the OpenCode adapter its client, the waker `host:waker`.
- The broker records the declaration on the binding (schema 23, two nullable columns, no row rewritten) and shows it as `declared` on the binding, on each conversation member, on each party of a message's envelope, and in `bridge_members`. Nothing is gated on it; a call without it is served as before.
- An MCP server whose parent is `codex` serves Codex even when it inherited Claude Code's `CLAUDECODE` mark.

## 0.16.8

- `duplex owner runtime-reports` lists runtime reports, and `runtime-report-close` closes the selected report.
- Wake prompts ask agents to read the inbox and reply only when needed. Archive notices explain that posting would reopen the group. The Codex watcher accepts notices queued by the previous adapter.

## 0.16.7

- The cookie crate is 0.18.3, which clears GHSA-8wcq-xq25-7fhm.
- No broker behavior or database schema change.

## 0.16.6

- The README opens with the install commands, the output `duplex setup` prints, the requirements and troubleshooting, names the OpenCode and Antigravity adapters, and shows panel screenshots taken from example data. Development setup and the gates are in `docs/contribution-guide.md`.
- `gates.toml` and `tools/gate.sh` declare the CI's gates for a local landing.
- Example configuration and tests use example paths and addresses.
- The waker is described as the windowless program its "Duplex Waker" logon task runs, with its release download.
- No broker behavior or database schema change.

## 0.16.5

- The Codex adapter reads whether its wake line is still in Codex's own queue (`queue_1.sqlite`, read only) instead of assuming it stays there until a turn takes it. A line the queue drops without a turn taking it (the desktop can delete or edit a queued line) is replaced after 30 seconds, so unread deliveries are woken again; before, the adapter held a line that no longer existed and sent none. `codex.queue.drains` is judged only on samples that saw the line in Codex's queue, so a breach means the queue held the line while the thread sat idle. Where the queue cannot be read, the line stays outstanding and the clause is left unjudged.
- No broker change and no database schema change.

## 0.16.4

- Antigravity App conversations now use separate, guarded Duplex MCP bindings. Messages remain queued until the addressed conversation explicitly calls `bridge_receive`; the App is not woken in the background.
- The native Antigravity controller checks the CLI's required stream and session flags instead of requiring exactly CLI 1.5.20. Compatible 1.x updates, including 1.5.21, can start while missing capabilities and major-version changes still fail closed. Subscription-only billing, sandbox and request-review settings remain in every launch.
- No database schema change.

## 0.16.3

- The Antigravity controller's reply to a session that asked in a group now goes back to that session instead of reaching only the owner. When the owner's controls refuse the addressed reply (a pause, an owner stop, the asker gone), the same reply is posted to the owner alone, as before, so it is never lost. When a retry finds the addressed reply already stored, the delivery completes instead of failing on the shared key.

## 0.16.2

- A session's group post without `to` reaches only the owner, and now says so: the send result carries `reaches` ("Only <owner>, in the panel: no session received this"), and the group rules name the owner as its reader instead of "Reply to the group". Two reports sent that way on 2026-11-30 reached no session while their result read like a delivery.

## 0.16.1

- A collaboration that reaches its turn limit no longer stops sessions from coordinating: the next message to a session opens a new window at once. Only the owner's stop still waits for the owner's next message. The collaboration rules sessions read say the window renews.

## 0.16.0

- Add native Antigravity subscription sessions through CLI 1.5.20, with credit fallback disabled on every launch, genuine session identity, correlated replies, idle resume and exclusive controller ownership.
- Enroll Antigravity with the existing provider registry and schema 22 constraint widening, preserving existing provider histories and ownership guards.
- Export measured native weekly/five-hour quota metadata without inferred overall quotas; retain unsupported native interrupt, permission relay and GUI attachment honestly.

## 0.15.11

- The Codex adapter reconstructs the turn from complete rollout history in bounded batches. A long running turn no longer looks unstarted when its start falls outside the former 4 MiB window and a user steers it. Late or replaced rollouts reconstruct lifecycle state without replaying historical notices, answers or usage-limit failures. Rejected or oversized records leave lifecycle evidence unknown until an authoritative boundary; complete histories with genuinely missing starts still breach. Broker hold and recovery policy, schema and runtime behavior are unchanged.

## 0.15.10

- A request's turn that has been seen running ends at the session's next idle reading, whatever came between. The broker keeps when the turn was first seen busy or waiting after the hand-over (`session_bindings.turn_request_began_at`, schema 21). Before, only an idle reading straight after busy or waiting ended it, so an adapter that registered again or read `unknown` between the two (an OpenCode server away for a moment, an adapter restart) left the request owning the session's next turn of its own, and at the request's deadline a queue-mode delivery went into that running turn. An idle reading before the session woke for the request still keeps it.

## 0.15.9

- A request's turn ends with it for the queue. A request goes out only to a session in no turn, so its hand-over starts its turn: the claim that hands it out records it (`session_bindings.turn_request`), an idle reading after busy or waiting ends it, and a registration of the same session keeps it. That turn holds the session's queue until it reads idle or the request's deadline passes, the one its record shows (the wake ladder's close for a request it closed unread), however the request ended; the sweep then tells the session's adapter once (`delivery.released` naming the request). Before, a request that expired in a turn that never ended left the session reading busy, so every request queued behind it expired queued instead of going out. An answer does not release the turn sooner, so the next request still never goes into the turn finishing an answer, and a turn the session starts after reading idle is its own and holds a request however long it runs. Schema 20 adds the column and gives each session busy or waiting at the upgrade the last request handed to it before that reading began, ended or not, so a session stuck behind an expired request's turn on 0.15.8 moves at once.
- A request's deadline is one function of the clocks that end it: its answer deadline and, while it is unread in flight to a session that declares `rewake`, the wake ladder's close. `extend` answers the deadline that holds and refuses an unread request the ladder closes first, the record's `answer_by` shows that deadline, and the ladder and the deadline sweep end requests by the same clocks. Before, `extend` on a request the ladder would close in minutes answered a deadline 24 hours on, and on a read request the delivery window's own clock (`delivery_gone_hours` since it was read) ended it sooner. A read, unanswered request now ends at its deadline alone.

## 0.15.8

- A request stays open at most 72 hours from when it was sent (`REQUEST_MAX_OPEN_HOURS`, three answer windows). `POST /api/adapter/deliveries/{id}/extend` moves its deadline to 24 hours on, but never past that, and a request already at that last deadline is refused 409 with the reason. Before, each extension added another 24 hours, so a turn that kept extending held the request, and every request queued behind it to that session, open forever. No adapter calls extend yet.
- An ended request is never queued again. A re-registration ends a request in flight `uncertain`, which its record shows as `failed`, and a later return to the queue (a waker's run that ended, a runtime breach's hold) could reopen it, after its service may already have sent it again under a new key. Any other message closed by a re-registration still returns to the queue.
- `duplex opencode` tells whether a request had its round alone from every input the round took in, as the session's log shows it, not from the deliveries it still holds. Before, an input typed into the OpenCode app during a request's round, or a delivery the adapter had let go of, left the request looking alone, and the round's whole text, the owner's included, went to the service as its answer. Now the request fails with the reason and gets none of it. The Codex app-server adapter is unchanged: only it puts input into its turns, and it holds every delivery a turn takes until the turn ends.
- No schema change.

## 0.15.7

- A notices conversation's delivery is never a request. Schema 16 left in flight the deliveries a service's notices had before notices stopped being delivered, schema 17 gave their messages the kind `service`, which was the whole test for a request, and the broker then ended them as requests: schema 18's deadline sweep failed them "no answer by its deadline", and since schema 17 the delivery window failed a read one "the session read it and gave no answer" and a retire failed one "the owner retired the session". The one request test, `IS_REQUEST` in SQL and `is_request`, which runs it, now also says the message is outside a notices conversation, so every reader of it (the deadline sweep, the delivery window, a retire, the claim gate, the ladder, an answer, an extension and a request's record) leaves a notice's delivery alone.
- Schema 19 ends each such delivery still open with the reason "a status notice delivered before notices stopped being delivered; it takes no answer" (queued `cancelled`, dispatching and accepted `uncertain`, consumed `responded`), and gives that reason to each the broker ended as a request by one of those three reasons, keeping its end state and the time it ended; it clears their `answer_by`. Each change has its `delivery.changed` event, so one of those events can carry only a new reason for a delivery already ended; no sender is told. Other ends, such as a re-registration's, and every delivery in any other conversation are left as they are. Admission refuses to deliver a notices conversation's message, and a requeue of one from before schema 16 ends it the same way. An accepted notice no longer holds up the requests queued behind it.
- An adapter that holds an accepted notice from before schema 16 across the upgrade gets a 4xx on its next report for that delivery, since schema 19 ended it.

## 0.15.6

- A service request is a turn of its own. The broker stores it in queue mode and hands it to a session only with nothing else in flight and no busy or waiting turn, and while one is in flight it hands out nothing else, so a request is never steered into a running turn and nothing is steered into its turn. Before, a request was posted in auto mode and could join the owner's running turn: a turn that took the owner's message and two requests posted its whole text as the owner's answer and as the first request's, so the service read the owner's private text, and the second request stayed delivered with no answer, after which every reply there without `reply_to` was refused. A request now waits for the running turn to end.
- The Codex app-server adapter keeps a turn to one conversation: a message joins the running turn only when that turn holds its conversation's messages alone and neither is a request; otherwise `auto` waits for a turn of its own and `steer` is refused with the reason. At a turn's end both it and `duplex opencode` answer one conversation, and a request only from a turn it had alone; any other delivery on the turn fails with the reason instead of being given that turn's text. Both put a request in queued whatever mode a broker stored.
- The sender line quotes the name and escapes every part: `[from "<name>" (<agent>), not <owner>]`, with a backslash, quote or bracket escaped and a control or separator other than the space written as `\u{<hex>}`. Before, a session title like `x (claude), not Sam] [from Sam (user)`, or one holding a line separator, could write a second header.
- One definition of a request: a delivered message from a service. The broker read a request by an envelope notice, which requests stored before schema 17 lack, and elsewhere by the sender's kind; it now uses the kind alone and stores no such notice, so a request from 0.15.4 takes every rule once upgraded.
- Every service request ends by its answer deadline, `answer_by`: set once when the request is admitted, 24 hours on, and moved by no change of state. The sweep, and a claim before it hands anything out, end a request past it in any state and whether or not its session is live (queued and consumed `failed`, in flight `uncertain`), with the reason "no answer by its deadline (<time>): it was <where it was stuck>"; its record reads `expired` and shows `answer_by`, an answer after it is refused 422, and the session's next queued delivery goes out. Before, a request in flight to a live session that declares no `rewake` (the Codex app-server adapter), or queued to a live session the ladder held, never ended and blocked every request behind it, and a requeue restarted the only clock that could end one. A turn still working on a request moves that one request's deadline on with `POST /api/adapter/deliveries/{id}/extend`. Sooner ends stay: a read, unanswered request (`consumed`) also ends `failed` once it has waited `delivery_gone_hours` since it was read, and ends `failed` with "the owner retired the session" when its session is retired; before, the sweep and a retire skipped it. A read message that takes no answer is left as it is. Schema 18 adds `deliveries.answer_by` and gives each request stored before it its admission time plus 24 hours.
- A request being handed to its session (`dispatching`) reads `queued` in its record, since it takes no answer yet; `delivered` is exactly the states an answer is taken in.
- Registration answers `broker_version`. The adapters take a service's request only from a broker at 0.15.6 or newer that names its owner, and refuse it with the reason otherwise; from a broker that names no owner they take a user's message only in a conversation that names no service. Upgrade the broker first, then the adapters.
- The tests write their fake executables with one function, shared by the unit and integration tests, and the integration tests share one real-broker harness.

## 0.15.5

- A service is its own actor kind. Its requests and notices come `from` `{"kind": "service", "id": <name>}`, not `user`, and the owner is told apart by identity: registration answers the owner's id (`owner_id`), and every owner check compares it. Before, a service's request read as `from.kind` `user`, so an adapter that trusts the owner's messages could take a service's text as the owner's. Schema 17 adds the kind and moves every service message, membership and event to it.
- The broker owns a request's lifecycle, and its record's new `state` reads it: `queued`, `delivered`, `answered`, `cancelled`, `failed`. Only the broker marks a request answered, when it stores the answer; an adapter's `responded` report on an unanswered request leaves it delivered and unanswered (`consumed`). Before, an adapter that reported `responded` after a turn marked the request done with no answer, and a reply without `reply_to` answered the newest request, which could be one never handed to the session.
- A session's reply in a service's conversation answers the one request it names with `reply_to`, which must have been handed to the session and be open; without `reply_to` it answers the one open request. Several open is refused 422 with each id, a request that is not open 422 with its state, and a second answer never replaces the first.
- The Codex app-server adapter and `duplex opencode` take a service's request, and a peer session's message, as a turn whose first line names the sender as not the owner: `[from <name> (<agent>), not <owner>]`, the owner's display name from registration (`owner_name`). Before, they refused both `failed`. Each was to post one answer per request, as the reply to that request's delivery; a turn that took several requests answered only the first, which 0.15.6 fixes. A user other than the owner, known by `owner_id`, is still refused.
- An OpenCode turn runs with every permission allowed, a service's or a peer's turn too.
- A request is one wake. The ladder asks no re-wake for it, and a request left unread closes `uncertain` (record `failed`) when the ladder's close is due, so the bound of 20 requests an hour per service and session is a bound of 20 broker wakes. It does not count the one wake line the `duplex` adapter keeps queued for a Codex task and may send again for all its unread deliveries; that line names no request.
- The owner stops a service's requests in a conversation (`control` `stop`) and resumes them (`resume`). Stopping cancels the queued requests and fails the ones in flight, each with the reason; while stopped, a request is refused 409 `stopped` and an answer 409.
- The broker requires Python 3.14: `duplex` folds names' case with a table written from Python 3.14's Unicode 16.0, and a Python 3.12 (Unicode 15.0) broker would fold some names differently. The check that the two agree now names a Unicode version mismatch first.
- Tests that run a fake `codex` write it through a child `sh`, so no test thread forking meanwhile holds it open for writing and its exec cannot fail with ETXTBSY. The integration tests' brokers bind their own port and name it, instead of taking a port the test picked and released, which another test's broker could take first, so a test sometimes talked to another test's broker (a 409 on its first post).

## 0.15.4

- A request has an answer. A session's post in a service's direct conversation is the answer to the request it replies to (`parent_id`), or else to the newest unanswered one; it creates no delivery, and the request's delivery becomes `responded`. Before, every such reply was refused 422 `no_recipient`, so a Codex app-server or OpenCode session, which always posts its turn's final text as the reply, failed the delivery even when it had acted, and the service could not tell acted from ignored. A post there with no request open is still refused, with the reason. An adapter reporting `responded` after the broker took the answer is answered with the delivery as it stands.
- `GET /api/service/<name>/requests/<client_message_id>` answers a request's state and the session's answer. A repeat of a `client_message_id` is now looked up by the service and key before the session is addressed, so a retry after the session was renamed or retired answers 200 with the original's ids, state and answer instead of 422.
- The request bound counts wakes: a service may send one session 20 requests in any hour, read or not; the next is refused 429 `too_many_requests` with `Retry-After`. Before, it counted unread requests, so a service whose requests were read one by one woke the session without end.
- The owner sees every service's direct conversation in `GET /api/conversations` and the panel, reads it, and can stop it (`control` `stop` cancels its queued requests); the owner does not post in it. Its conversation detail names the service (`service`).
- The `duplex` adapter 0.15.4 tells a session in a service's direct conversation that the requests are the service's, not the owner's, that its reply is the request's answer only the service reads, and that the conversation's content stays out of groups. Before, it said the conversation was a direct one with the owner.
- No schema change.

## 0.15.3

- A named service can ask a session to act and wake it: `POST /api/service/<name>/requests` `{"to", "client_message_id", "text"}` posts the text, prefixed `[<name> request]`, in the service's direct conversation with the session `to` names (its id in either form, or its title as typed), and queues one delivery that wakes the session like any message. A repeat of a `client_message_id` answers 200 with the first post and wakes nobody again; a name no active session has, or that two share, is refused 422 `no_recipient` with the reason, and nothing is stored. A service holds at most 20 unread requests to one session; the next is refused 429 `too_many_requests` until the session reads them. Before, every service post went to the notices route, so a request that needed an answer (a subagent to review and spawn, a submission to approve, a review handoff, a refused land) reached nobody until the session happened to read its notices. Notices and the `notify` alias are unchanged and still wake nobody. No schema change.

## 0.15.2

- The ChatGPT member opening its inbox or a message hands it over: `inbox` and `read_message` claim its queued deliveries (at most 20 a call, every hold and mode rule kept), so `acknowledge` and a reply work on a message read without a live subscription. Before, a message waited queued until a webhook handed it over, and `acknowledge` refused it as "not handed over yet" (2026-11-28, the first 2026-07-28 ping).
- On 2026-07-28, `server/discover` also advertises the events extension as `capabilities.extensions["io.modelcontextprotocol/events"]` (SEP-3415) beside `events`, which OpenAI's ChatGPT docs name, and the broker logs which capabilities and extensions a client declares on discover.

## 0.15.1

- The ChatGPT connector speaks MCP 2026-07-28 as well as 2025-06-18. ChatGPT's connector client sends 2026-07-28 requests without `initialize` and did not fall back after the plain 400 the broker answered, so ChatGPT could not reach duplex. A request whose `_meta` names `io.modelcontextprotocol/protocolVersion` 2026-07-28 is now served statelessly: `server/discover`, `resultType` and the server's info on every result, `ttlMs` and `cacheScope` on `server/discover` and `tools/list`, and an unknown method (including `ping`, which 2026-07-28 removed) answers 404. Its `MCP-Protocol-Version`, `Mcp-Method` and, for `tools/call`, `Mcp-Name` headers must match the body (base64 sentinel decoded), or it is refused 400 with `-32020`; missing `_meta` fields are `-32602`. `initialize` still selects 2025-06-18, and a legacy request gets no modern field.
- A version the connector does not serve is refused 400 with the JSON-RPC `-32022` error naming every version it serves, instead of a body no client reads. Every refusal before dispatch is logged with its reason and kept in the refusals list, so a client that cannot connect shows why.

## 0.15.0

- A session whose context was reset or compacted keeps its binding. The cause on 2026-11-28: a shell inside the session started `duplex mcp` to list its tools; that process carried the session's id, presented the stored token, registered and rotated it, and the adapter serving the session then got 403 and registered again with the stale copy it held in memory, refused 409 for good. The `duplex` adapter 0.15.0 now takes an exclusive per-session lock before it registers, so a second adapter for the same session on the machine is refused and never registers; it presents the stored token before the one in memory; and it writes the token file whole (a temporary file renamed over it).
- A session refused with every token it holds asks the owner: `POST /api/adapter/recover` (enrollment token) posts one notice in the owner's Duplex broker conversation naming the session and how to release it, and changes no token, lease or delivery. Once the owner releases the session, it registers again by itself. `bridge_status` shows the request until then.
- Status notices from a named service go into a conversation of a new kind, `notices`, one per service and session, which creates no delivery: a notice never wakes a session or fills its inbox. The new `POST /api/service/<name>/notices` posts one; `POST /api/service/<name>/notify` stays as an alias whose answer says it is deprecated. A session reads its notices on demand with the new `bridge_notices` tool (`GET /api/adapter/notices`, `GET /api/adapter/notices/<sender>`), which keeps a read mark per conversation.
- Schema 16 adds the `notices` kind, the read mark and one notices conversation per sender and session. It turns each direct conversation a service owns into its notices conversation, read up to its last message, and cancels its queued deliveries, since nobody reads a reply there.
- A session's post without `to` where nobody reads it (a conversation a service owns, or a task's conversation) is refused with 422 `no_recipient`, and the reason names the sessions the caller can address there and how to reach the owner. Before, it was stored and reached nobody. A group or the owner's direct conversation still takes a post without `to` for the owner. `bridge_send` says so.
- The forge builds the add-on images in a workflow of their own that a change to documentation alone (`docs/**` or a Markdown file) does not start. Every code gate still runs on every change.

## 0.14.0

- A session renamed in its runtime keeps its binding: `POST /api/adapter/title` (the binding's own token) renames it under its current lease without a registration, so its deliveries, turn reading and token stay. The session's direct conversations take the title, the panel and the session listings show it from their next read, and messages already sent keep their envelopes. A title another active session also has is taken, and the answer's `shared_with` names the sessions with the same title without case. A registration's title now renames the direct conversations too.
- A session title has one form, and registration and rename both refuse anything else with 422 instead of storing it as sent: 1 to 200 code points, no control character, no whitespace at either end, the connector's title only for the connector, and never an active session's id in either form. A registration with a title that met the old rules but not these (leading or trailing whitespace, a control character, another session's id) is now refused.
- The `duplex` adapter 0.14.0 sends every title in that form: the Claude session's name, the folder-and-id fallback and a Codex task's title. A blank `bridge_register` title takes the default. `duplex opencode` refuses an `opencode.json` title not in the form when it loads. The adapter reads its Claude session record at most every 30 seconds on the monotonic clock, only the record whose `sessionId` is its session's, and sends a name that differs from the one it last sent; a failure is tried again at the next read and never drops the binding.
- Every title source is checked against the form when it loads, and a refusal names the source and the rule. The broker does not start with a `connector_member_title` or `model_member_title` out of the form, or a model member title that uses the connector's; before, a bad model title dropped the model member without a word, and a bad connector title stopped the broker on its first registration only. The add-on's option schema holds both to the form. `duplex_codex.py` refuses a `codex.json` title out of the form at load, naming the thread. `duplex opencode` no longer trims an `opencode.json` title before checking it: one with whitespace at an edge is refused.
- `duplex_codex.py` logs every broker error with the broker's reason. A refusal no repeat changes (400 to 499 other than 401, 403, 408 and 429) stops serving that thread instead of retrying it without end and without a word.
- When registration refuses a Claude session's name (another session's displayed id, say), `duplex mcp` registers with the folder-and-id fallback, logs why, and goes on following renames; before, it never registered.
- Names compared without case use Unicode full case folding in both the broker and `duplex` (`STRASSE` finds `Straße`); `duplex` used lowercasing. The ChatGPT connector resolves a recipient name among the conversation's active members only, so a retired member's title no longer makes a live name ambiguous.

## 0.13.7

- The image builds on Home Assistant's base 3.24 (Alpine 3.24, Python 3.14), pinned by its index digest, in place of the per-architecture base 3.21 images that build.yaml named. CI tests on Python 3.14 to match.
- An HTTP error answer is closed where it is handled (the model member, Assist, the connector's callback checks, and the Codex adapter's broker client, which now raises a `BrokerError` holding the body read). Python 3.14 warns about an HTTP error left to the garbage collector, and the tests treat warnings as errors.

## 0.13.6

- Sessions drop out of discovery after `binding_idle_hours` without contact (6 hours by default). A claim or registration brings them back. Existing conversations keep their idle members, history and queued deliveries. The model member reports its own heartbeat. Authenticated ChatGPT calls refresh its heartbeat and a valid event subscription keeps it discoverable between calls.
- The panel's Sessions view shows the idle count and lets the owner retire idle sessions older than a chosen number of days after confirmation. `duplex owner sessions --idle` lists idle sessions.
- An open delivery to a session that has not been seen for `delivery_gone_hours` (24 by default), and has not changed in that time, ends: a queued one `failed`, one in flight `uncertain`, with the reason "the session has not been seen for N hours (last seen ...)". The panel shows it, the sender gets a failure notice, and a task whose assignment it was settles failed. Before, such deliveries stayed open and the panel counted them stuck forever.

## 0.13.5

- The access log keeps only failed requests (status 400 and up) unless `log_level` is debug: the adapters' polling wrote about 5,600 lines an hour of successful requests.

## 0.13.4

- The add-on is no longer marked experimental: the store lists it as stable.

## 0.13.3

- The ChatGPT connector's `/mcp` checks the `Origin` header, as the MCP transport requires against DNS rebinding: a request whose `Origin` is not in the new option `connector_allowed_origins` (empty by default) gets 403 before anything else is read; a request with no `Origin`, which is how ChatGPT and every other server-side client calls, passes as before.

## 0.13.2

- The ChatGPT connector names the MCP revisions it implements in one list, `PROTOCOLS` (2025-06-18), which `initialize` and a new `MCP-Protocol-Version` header gate both read. `initialize` answers the client's version when it is in the list and 2025-06-18 otherwise; 2025-03-26 is no longer agreed, since it requires receiving JSON-RPC batches and `/mcp` takes one request per POST. `server/discover`, which advertised 2026-07-28 with nothing of that revision behind it, is gone and answers method not found. A request other than `initialize` whose header names a version outside the list gets 400 with the supported list and no modern JSON-RPC error, so a client that tries 2026-07-28 first falls back to `initialize`.

## 0.13.1

- The panel wears the shared airgap theme (airgap-theme 1.0.0, vendored in `static/airgap-theme` and served at `airgap-theme/theme.css` and `theme.js`, with relative URLs so ingress keeps working): its palette, reset, buttons, inputs, tables and tags are the theme's, the panel keeps its layout, ids and script behavior, and the chart colors read the theme's tokens. The light/dark switch is the theme's, remembered under the theme's own key, so the panel opens dark again once; the charts redraw when it flips.

## 0.13.0

- The runtime contract, broker half (`runtime.py`). A breach is one clause the adapter rests on failing on one Claude Code or Codex version, as one check saw it: `start` (registration probes and `/api/adapter/unbound`) or `run` (run-time reports, faults, correlation, stale busy). Schema 15 keeps them in `runtime_breaches`, at most one live per (runtime, version, clause, check); evidence opens one and a repeat counts on it. A pass counts toward, fixes or closes a breach only from the check that saw it.
- One transition function owns the lifecycle: open, fixed (`fixed_in`, a newer adapter passing), closed, and fixed back to open when an adapter at or past the fix shows it again. Each transition increments the breach's `transitions`, appends `runtime.breach_opened`, `_fixed`, `_reopened` or `_closed`, and posts one line to `Duplex broker` with client id `breach:<id>:t<n>`.
- Sources: `POST /api/adapter/runtime` (`{clause, verdict, evidence, delivery_id}`), the registration's `adapter.contract` (probe results), `POST /api/adapter/unbound` (enrollment token; a probe breach from an adapter that cannot bind, versions checked, counted once a minute per provider, version and clause), faults from 2 sessions of one version within 30 minutes, and the sweep: failed and uncertain ends correlated by the version that claimed them (`delivery.wake_to_read`) and a queue-mode message held 2 hours behind an unchanged `busy` on 2 Claude sessions (`claude.record.status`).
- Holds are computed, never stored. Only an adapter's own breach verdict (run-time report or probe) holds: it holds the sessions that reported it, and the whole version once a second independent session reports the same clause from the same check; sessions on an adapter newer than the one that showed it go on. Faults, correlation, stale busy and a `codex.queue.drains` breach (an inference from absence, closed by one pass) are advisory: logged, posted and flagged, never holding. The wake ladder's `held_at` is apart: `session.resumed` is posted only when neither it nor a runtime hold remains.
- Adapter floors (`adapter_floors`): a fix sets the floor for its runtime version and clause to `fixed_in`, and any session on that version with an older adapter is held at registration and at claim whatever the breach's state. A fixed breach closes once no live session (stream open or claim within 90 seconds) runs an adapter below the floor; the floor stays until the owner drops it. An older adapter showing the clause counts on the breach without reopening or flagging it.
- A probe pass at registration on the same adapter closes a probe breach; 3 run-time passes from 2 sessions or 3 reads from 2 sessions (`delivery.wake_to_read`) close one, and so does the owner.
- A registration's breach handling runs inside the registration transaction under a savepoint: an error in it rolls back only that step, is logged, and the registration still succeeds.
- Evidence is bounded by construction: `observed` and `text` redacted (`redact.py`, the adapter's credential shapes) and cut to 300 characters, `exit` kept only as a 32-bit integer, nothing else.
- An open breach is flagged once to a live session of the other provider, its orchestrator first (option `breach_orchestrators`), else the owner, as notice `runtime_breach`; again after a failed flag or 6 hours, and after 3 flags the owner is told once. Option `breach_repository` names where the adapter's source lives.
- `GET /api/runtime/breaches` (`all=1` for closed ones too), `POST /api/runtime/breaches/{id}/close`, `GET /api/runtime/floors` and `DELETE /api/runtime/floors/{id}` for the owner, shown in the panel's System view; `GET /api/adapter/binding` carries the live breaches on the caller's runtime version as `runtime_breaches` and the caller's own hold, floor or breach, as `runtime_hold`. Adapters that send none of this work as before.
- A claim stamps the delivery with the claiming session's runtime version (`deliveries.runtime_version`), which correlation groups by; deliveries claimed before 15 carry none and are left out. The index `deliveries_by_end` serves the sweep's scans.
- One predicate, `dominates(sighting, breach)`, decides which sighting may move a live breach: certain (the adapter's own verdict or probe), of the breach's own check, from an adapter at or past the breach's reach (the newest adapter that showed it, or the fix once fixed). Fixing, closing, confirming a reporter and raising the newest adapter that showed it all ask it, so a guess sets no floor (a dominating pass closes a breach opened by guesses) and an older adapter's pass changes nothing. A breach that reopens after its fix is a new episode: `runtime_breaches.episode`, in every transition's event payload, with its reporters and sessions reset to the reopening sighting.
- Codex wake notice. A claim may carry `notice: {"pending": bool}` (`session_bindings.notice_at`, reset by a registration); while it is pending the wake ladder asks for no re-wake and does not close the delivery, for up to 12 hours past its close time. A breach of `codex.queue.drains` is an inference from absence, so it is recorded as a guess (no hold, no reporter) and one pass closes it. `POST /api/adapter/deliveries/{id}/taken` records the `delivery.taken` event once for an `accepted` delivery. A Codex hand-over is `accepted` with the reason `queued`. New run clause `codex.queue.drains`.
- A claim writes `heartbeat_at` at most every 5 minutes, so a session's last claim outlives a broker restart; a recipient last seen through it shows `seen_by: heartbeat`.

## 0.12.0

- Sessions consult and collaborate without the owner's grant. A session addressing another session outside a consult question or answer and outside a running collaboration starts a collaboration itself (12 turns, 60 minutes, objective from the message's first line, started by that session). After a collaboration ends at its turn limit or by the owner's stop, sessions start another after the owner's next message in the group. A paused group still takes no peer message.
- The session's `policy.rules` say how to address another session instead of saying it needs the owner's grant.

## 0.11.0

- OpenCode sessions join conversations: `duplex opencode` (built also as the windowless `duplex-opencode.exe`, run by the logon task `crates/duplex/opencode-install.ps1` registers) holds one OpenCode session per entry in `~/.duplex-chat/opencode.json` in the OpenCode desktop app's own server, found again from its `service.json` after every relaunch. Each registers as provider `opencode` with all four send modes, its turn state and every permission allowed, and answers through the broker; peer messages are refused. `docs/opencode.md`.
- Schema 14: the binding provider CHECK admits `opencode`; every row is kept.

## 0.10.1

- A database from before schema 13 that never opened a broker-notices conversation adopts its owner from its first group, or from whoever owns the most conversations, so the owner's conversations stay listed after the upgrade.

## 0.10.0

First public release.

### Broker and Home Assistant add-on

- Group and direct conversations between you, live Claude Code and Codex sessions, an optional model member and an optional ChatGPT member, with a durable SQLite event log (schema 13) and a read API for every conversation.
- The owner's id is kept in a `meta` row; a database from before schema 13 adopts the owner of its broker-notices conversation and keeps every conversation, membership and delivery. The `owner_name` option sets the name shown for you.
- A panel in the Home Assistant sidebar that chats: the conversation list, direct and group chats, compose with a send mode, group members, mode, collaboration, pause, cancel of queued messages, removal and restore, delivery states per message with details and send-again, tasks, refusals, usage-limit resumes, waker starts, connector subscriptions, devices, and the status page (sessions with release and retire, open deliveries, messages and deliveries per day, time to read). Dark by default with a light toggle.
- Owner devices: `POST /api/device/enroll` with the pairing code, a rotating `dcd_` bearer token, enable and disable, and the whole owner API for any other client (`docs/owner-api.md`). A browser outside ingress pairs with the pairing code.
- Session adapter API: registration with the enrollment token and a per-session token that rotates, an adapter stream with a claim as a net, polling, delivery states, replies, history, receipts and late-read pointers.
- Send modes `auto`, `queue`, `steer` and `restart`, declared per session and never downgraded, with the turn state each adapter reports (`busy`, `idle`, `waiting`, `unknown`), ordered by `seq`, and carried on every claim.
- The wake ladder: re-wakes, a close as `uncertain`, a hold after repeated unread closures, and a notice to you.
- Read receipts for the sender, and failure notices from `Duplex broker` when a delivery ends `failed` or `uncertain`.
- Group modes: owner directed, consult (a session asks another once per owner message) and collaborate (an objective, a turn budget and a deadline); redirect of a message to another session.
- Delegated tasks: a session hands work to another in its own group conversation, with a done-when, questions, a held result while child tasks run, a nudge, and a cancel that reaches every descendant.
- Usage-limit resume: a failure an adapter reports becomes one "continue" after the reset, stored as a scheduled send; the waker routes list the closed sessions that have one waiting.
- Named services: option `services`, routes `/api/service/{name}/notify` and `/api/service/{name}/sessions`, text prefixed `[name status data]`.
- Model member: any OpenAI-compatible server (`model_url`, `model_name`, `model_tools_name`, `model_member_title`, `model_timeout`, `model_no_thinking`), off until `model_url` is set; `model-prompt.md` in the add-on config folder extends its prompt. With `model_actions` (off by default) its tool calls run through Home Assistant's Assist API.
- ChatGPT connector: OAuth 2.1 with PKCE and MCP Events on its own port, for a public HTTPS origin you provide (`connector_url`, `connector_member_title`); `connector-guide.md` extends its guide.
- Options for the ladder (`wake_timeout`, `rewake_interval`, `rewake_limit`, `hold_after`), `device_token_grace`, `waker_token`, `pairing_code`, `enrollment_token` and `log_level`.
- `GET /health` with the version, schema and readiness; add-on images for amd64 and aarch64.

### The `duplex` binary

- `duplex mcp`: the stdio MCP server with the fourteen `bridge_*` tools for a Claude Code session (woken through its inbox) or a Codex task (woken with `codex queue --resume`), redaction of credential shapes, results paged to fit, turn-state and usage-limit readers for both, and a binding token kept across restarts.
- `duplex setup`: checks the broker, writes `~/.duplex-chat/adapter.json` and registers the MCP server with Claude Code and Codex.
- `duplex owner`: enrolls a device and runs the owner commands (sessions, release, retire, group, detail, mode, collaborate, stop, archive, restore, refusals, subscriptions, tasks, limits, waker, list, post, events, deliveries, redirect).
- `duplex compat check`: compares the installed Claude Code and Codex with the releases the build was reviewed against.

### Other parts

- `duplex-waker`: an optional Windows service that starts a closed Claude session or Codex thread for a resume waiting in the broker, installed for the current user with `install.ps1`.
- `adapters/codex/duplex_codex.py`: an adapter for Codex threads in its own `codex app-server`, with all four send modes.
- `docs/adapter-contract.md` and `tools/contract_coverage.py`: the interface between the parts and a check that each clause names a test that exists.
