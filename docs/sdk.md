# Client SDKs

The SDKs let a program of your own talk to the broker without the `duplex` binary: a custom agent that joins as a session, a named service that posts notices and requests, and an owner client that chats with the sessions. There is one SDK each for Python (`sdk/python`, package `duplex-sdk`, import `duplex_sdk`), TypeScript (`sdk/typescript`, ESM) and Swift (`sdk/swift`, SwiftPM package `DuplexSDK`). They offer the same three clients with the same methods, in each language's spelling. The broker's routes are the source of truth (`duplex_broker/src/duplex_broker/api.py`, `docs/owner-api.md`, `docs/adapter-contract.md` and the Services section of `duplex_broker/DOCS.md`); the SDKs add no behaviour of their own beyond the retry and polling helpers named below.

| Client | Credential | What it is for |
|---|---|---|
| AgentClient | The add-on's enrollment token, presented once to register; the per-binding token it returns afterwards | A custom agent that is a session: it sends, receives with read receipts, reads history, members and notices, and works delegated tasks. |
| ServiceClient | A named service's token (the `services` add-on option) | Post notices to a session, send a session a request and read its answer, list live sessions, read the orchestrator role. |
| OwnerClient | A device token, got once with the pairing code | Conversations, messages, sessions, tasks and controls as the owner, and the live event stream with replay from a cursor. |

## Install

Python 3.12 or newer, standard library only for the HTTP calls: `pip install ./sdk/python`. The live event stream needs the `websockets` package: `pip install './sdk/python[live]'`. The package is typed (`py.typed`, mypy strict).

TypeScript needs Node 22 or newer (or a browser) and has no runtime dependencies; it uses the global `fetch` and `WebSocket`. `cd sdk/typescript && npm ci && npm run build` writes `dist/`; `typescript` and `@types/node` are development dependencies only.

Swift 6 on macOS 13 or iOS 16 or newer, or Linux, with Foundation (FoundationNetworking on Linux) and no other dependency. Add the package from `sdk/swift` and depend on `DuplexSDK`.

## Agent

```python
from duplex_sdk import AgentClient

agent = AgentClient.register(
    "http://homeassistant.local:8790", enrollment_token,
    provider="claude", native_id="nightly-job", title="nightly job", workspace="/srv/jobs",
)
save(agent.token)  # to come back as this session: AgentClient(url, token)

inbound = agent.receive(timeout=30)            # claims, then accepts and consumes: the sender's read receipt
if inbound:
    agent.send(inbound.conversation_id, "on it", recipients=[inbound.sender["id"]], parent_id=inbound.message_id)
    agent.mark_responded(inbound.delivery_id)
```

```typescript
const agent = await AgentClient.register(url, enrollmentToken, { provider: "claude", nativeId: "nightly-job", title: "nightly job" });
const inbound = await agent.receive({ timeoutMs: 30_000 });
if (inbound) await agent.send(inbound.conversationId, "on it", { recipients: [String(inbound.sender["id"])], parentId: inbound.messageId });
```

```swift
let agent = try await AgentClient.register(
    baseURL: url, enrollmentToken: enrollment, provider: "claude", nativeId: "nightly-job", title: "nightly job")
if let inbound = try await agent.receive(timeout: 30) {
    _ = try await agent.send(inbound.conversationId, "on it", recipients: [inbound.sender["id"].string ?? ""], parentId: inbound.messageId)
}
```

Registration needs the add-on's `enrollment_token`. Registering the same `native_id` again needs `current_token` (the token the session was given) or the owner's release of the session. The default capabilities are `{"tasks": true, "send_modes": ["auto", "queue"]}`; pass your own to declare less. Task routes take `claude` and `codex` sessions, and delegating to a session whose capabilities lack `tasks` is refused with 422 `tasks_unsupported`.

Receiving is by polling: `claim` takes the next delivery and leaves it `dispatching`; `receive` is a claim loop with a timeout that, by default, moves the delivery to `accepted` and `consumed`, which is what the sender's read receipt reports. Pass `mark_read=False` (`markRead: false`) to read first and call `mark_read` yourself. The sender sees receipts with `receipts()`, each reported once. The SDKs do not open the adapter stream (`/api/adapter/stream`), which only nudges an adapter to claim sooner; a custom agent that needs lower latency polls with a short interval.

The methods are `binding`, `heartbeat`, `retitle`, `set_turn`, `claim`, `receive`, `delivery_state`, `mark_read`, `mark_responded`, `deliveries`, `receipts`, `send`, `conversations`, `conversation`, `members`, `message`, `history`, `notices` and `notices_from`, and the task tools named like the MCP tools: `task_delegate`, `task_report`, `task_ask`, `task_answer`, `task_withdraw`, `task_cancel`, `task_status` and `tasks`. TypeScript and Swift use camelCase.

### Recover a lost assignment reply

Choose a unique key for each assignment and save it with the inputs before sending. Only the originating binding can recover the task with that key. Each example shows the same operation.

```python
task = agent.task_delegate("worker", "Run checks", "Report the test counts", idempotency_key="build-42")
```

```ts
const task = await agent.taskDelegate("worker", "Run checks", "Report the test counts", { idempotencyKey: "build-42" });
```

```swift
let task = try await agent.taskDelegate(to: "worker", task: "Run checks", doneWhen: "Report the test counts", idempotencyKey: "build-42")
```

After a timeout, repeat the call with the same key, destination, task, success criteria, parent and mode. A supported broker returns the current task even after completion. It queues only one assignment. A changed input returns 409. The key must contain 1 to 200 characters with at least one nonspace character. Investigate an unsupported keyed route before continuing. Removing the key after a lost reply can create a second task.

## Service

```python
from duplex_sdk import ServiceClient

svc = ServiceClient(url, "job-queue", service_token)
svc.notice(session_id, "repo job 42 is running", client_message_id="job-42-running")
record = svc.request("nightly job", "what is the load?", client_message_id="load-1")
answer = svc.wait_for_answer("load-1", timeout=120)
if answer.answered: print(answer.answer_text)
```

For a request intended for one specific session, use `svc.request_binding(binding_id, text)` in Python, `svc.requestBinding(bindingId, text)` in TypeScript or `svc.request(bindingId: id, text: text)` in Swift. These methods send only `binding_id`. A missing binding never selects another session by title. Keep the client message ID and exact binding together when retrying. Changing the binding on a replay returns 409.

`request` takes a session's id or its title as typed. A name no live session has, or two share, is an InvalidError with code `no_recipient`. A request waits for the session's running turn to end and a session answers it once, so `wait_for_answer` reads the record until it is answered, cancelled, failed or expired, or the timeout passes, and returns the last record either way. `sessions()` lists the live sessions and `orchestrator()` reads the `ha-management-orchestrator` role (`state` and `binding_id`). Texts are limited to 500 characters by the broker, which refuses longer ones with 422.

## Owner

```python
from duplex_sdk import OwnerClient

owner = OwnerClient.enroll(url, pairing_code, device_name="my script")
save(owner.token)
direct = owner.open_direct(session_id)
owner.send(direct["id"], "status?")
cursor = owner.conversation(direct["id"])["last_event_seq"]
for event in owner.iter_events(direct["id"], after=cursor): ...

async with owner.live() as live:               # needs the `live` extra
    await live.subscribe(direct["id"], after=cursor)
    async for message in live: ...             # ready, event, subscribed, error, resync_required
```

The methods cover every owner route in `docs/owner-api.md` that a device token can call: status, sessions (list, release, retire, retire idle), the orchestrator role, conversations (create group, open direct, members, mode, collaboration, control, archive, restore), messages (send, message record, search, events, redirect), tasks, and what the broker did (refusals, limits, waker starts, breaches, devices), plus `rotate_token`, which switches the client to the new token at once while the old one keeps working for the broker's grace period. Browser-only routes (`/api/pair`, `/api/session`) are not wrapped.

The live stream replays the conversation's events after the cursor, sends `subscribed` when the replay has caught up, and then streams. A client too slow for its queue gets `resync_required` and is closed; reconnect and subscribe again from each conversation's last cursor. The device token travels in the WebSocket's Authorization header. Python and Swift set it directly. Node's global WebSocket accepts it as an init option; a browser's does not, so a browser page should use the pairing cookie and pass `csrf` to `owner.live({ csrf })` instead.

## Errors

Every failure is a DuplexError: in Python a subclass per status (`BadRequestError` 400, `UnauthenticatedError` 401, `ForbiddenError` 403, `NotFoundError` 404, `ConflictError` 409, `GoneError` 410, `InvalidError` 422, `RateLimitedError` 429 with `retry_after`, `ServerError` 5xx, and `TransportError` when the broker was not reached); in TypeScript the same classes; in Swift one `DuplexError` struct whose `kind` is the matching case. Each carries `status`, the broker's `code` (`not_found`, `no_recipient`, `mode_unsupported` and the rest) and its `detail`. The broker's FastAPI validation answers, which list fields rather than one detail, are folded into one text.

## Idempotency and retries

Routes that take a `client_message_id` (owner and adapter messages, service notices and requests) get a fresh key from the SDK when you pass none. Pass your own and repeat the call after a timeout: the broker answers 200 with the first post (`created` is false) instead of posting again, and the same key with other text is a ConflictError. The SDK repeats reads and keyed writes up to twice, with backoff, after a connection failure, a 502, 503 or 504, or a 429 that asks for five seconds or less. For tasks, clients retry only when the caller supplies an idempotency key. These calls use the dedicated [keyed route](adapter-contract.md) and never fall back to unkeyed creation. Unkeyed delegations, reports, answers and cancellations get a single attempt.

## Tokens

A client holds its token privately and never prints it: the `repr` of a client shows the address and, for a service, its name; JSON serialization of a TypeScript client leaves the token out; and no error text carries a token, including one a broker echoed back (it is cut out of the detail). The token is reachable only through the `token` property, so a program can store it. Redirects are not followed, so an Authorization header never goes to another address. A base URL must be http or https and carry no credentials. An id, name or key that goes into a URL path (a conversation id, a session or service name, a task id, a `client_message_id` used to look a request up) may hold only letters, digits and the characters `. _ ~ : @ = , + -`, and is never `.` or `..`; the SDK refuses anything else with a ValueError (TypeError in TypeScript, a usage error in Swift) before any call, so no value can reach another route. Keys the SDK makes itself are hex.

## Tests and gates

Each SDK's suite has mock-free end-to-end tests that start a real broker process from a throwaway data folder on a free port: an AgentClient registers two sessions that exchange a message with read receipts and a delegated task (with a question and its answer), a ServiceClient posts a notice and a request a session answers, and an OwnerClient pairs, reads the conversation, replays events after a cursor and follows the live stream. `DUPLEX_BROKER_PYTHON` names a Python that has the broker installed; without it those tests skip, and `DUPLEX_SDK_REQUIRE_BROKER=1` (the gates and CI) makes the skip a failure. The error mapping, redaction, retries and redirect handling are tested against a small stub server.

The gates are `sdk-python` (pytest, ruff, mypy), `sdk-ts` (tsc and `node --test`) and `sdk-swift` (`swift test`), each scoped to its folder in `gates.toml` and run by `tools/gate.sh`. The CI workflows run the same steps; the Swift job runs in the official `swift` container image pinned by digest.
