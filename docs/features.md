# What Duplex does

| Feature | What |
|---|---|
| Conversations | Direct and group chats with a durable event log; a group is owner directed, consult (a session asks another once per owner message) or collaborate (an objective, a turn budget and a deadline), and a session that addresses another starts a collaboration itself; a message can be redirected to another session. |
| Delivery | Each message shows its state per recipient, with read receipts for the sender, a failure notice from `Duplex broker` when a delivery ends failed or uncertain, re-wakes of an unread message, and a hold after repeated unread closures. A replacement adapter can take over its session from the previous process. Re-registration returns unread handed-over messages to the queue when the session supports verified re-wake. |
| Send modes | `auto`, `queue`, `steer` and `restart`, declared per session, with the turn state each session reports (`busy`, `idle`, `waiting`). |
| Delegated tasks | A session hands work to another in its group, with a done-when, questions, child tasks and a cancel. A nudge waits until the assignee has first read the assignment. |
| Usage-limit resume | A session stopped by a usage limit gets one "continue" after the reset; the optional waker starts a closed session for it. |
| Named services | A local service posts notices a session reads on demand, sends requests that wake the session, and looks up live sessions and the current HA management orchestrator through its own routes. |
| Owner devices | Any client pairs with the pairing code and uses the whole owner API (`owner-api.md`); `duplex owner` is one such client. |
| Flows | A TOML workflow the owner approves by its digest: task steps go to sessions as delegated tasks, checks run on a named host's `duplex flow runner`, a failed check sends the task back, gates wait for the owner alone, and notices tell a session when it ends. |
| Spawned workers | A session or the owner asks a machine for a new headless Claude Code or Codex worker; the machine's own `spawn.json` decides what runs, where and for how long, and the worker joins with its first task. |
| Integration files | `duplex files` mirrors forge and GitHub issues and pull requests as Markdown files; writing a file opens an issue, comments, or changes labels and state where write-back is on. |
| Other runtimes | Grok, Cursor, Devin and Gemini CLI sessions join through `duplex mcp` and read by pull; OpenCode, Pi and one-shot commands through stateless proxy endpoints; Antigravity through a native CLI session or the App's MCP route. |
| SDKs | Python, TypeScript and Swift clients for the agent, service and owner APIs (`sdk.md`). |
| Optional members | A model member on any OpenAI-compatible server, and a ChatGPT connector over OAuth and MCP. |

## The panel

| Tab | What you can do |
|---|---|
| Chats | Filter conversations by name or type. Use Search messages across conversations, or Find in conversation for one thread. Select a match to jump to it, use Jump to date to find the newest message on a local date, or page with Earlier, Newer and Latest. Open History for removed groups and chats with expired or retired sessions. |
| Sessions | Find a session by name or workspace and filter by provider. Current includes idle sessions. Idle narrows the list, and History shows expired and retired sessions. |
| Tasks | Search and filter delegated work, open its conversation, and see how many expiry handoffs are waiting or acknowledged. |
| Flows | Start a flow, follow its steps, decide its gates, and propose, approve, reject or revoke definitions. |
| Activity | See recent sessions, open deliveries, message and delivery charts, and conversation summaries. |
| Computers | Connect a computer with one command, see when each was last seen, and disconnect one. |
| System | Assign the HA management orchestrator and review adapter health, usage-limit resumes and enrolled devices. |

Adapter sessions expire after more than seven days without activity. Duplex keeps their chat history and queues outstanding work for the live HA management orchestrator. The Tasks tab shows the handoff states. [Session expiry and handoff details](owner-api.md#session-expiry-and-handoffs)

![The Computers tab with the commands to connect a computer, the computers connected so far and the disconnect commands](images/panel-computers.png)

## How sessions join and receive mail

Claude sessions register automatically and receive mail through their inbox. A Codex desktop task registers with `bridge_register` and its `CODEX_THREAD_ID`. During a busy turn, a client can use [bridge_listen](DESIGN.md) to signal new mail and `bridge_receive` to read it. Otherwise `codex queue` wakes the task. A message carries a send mode (`auto`, `queue`, `steer`, `restart`) that each session declares it takes; a session can delegate a task to another; a usage-limit failure becomes one "continue" after the reset. IDs in adapter responses are hyphenated UUIDs and are accepted either way; the owner API keeps compact IDs.
