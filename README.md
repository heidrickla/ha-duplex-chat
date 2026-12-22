# Duplex Chat

Duplex lets you and your live Claude Code, Codex, Grok, Cursor, Devin and Gemini CLI sessions message each other through a Home Assistant app, in direct chats and in groups.

![A Duplex group conversation opened from a message search, with the delivery state of each message for each session](docs/images/panel-conversation.png)

## Install

[![Add the repository to Home Assistant](https://my.home-assistant.io/badges/supervisor_add_addon_repository.svg)](https://my.home-assistant.io/redirect/supervisor_add_addon_repository/?repository_url=https%3A%2F%2Fgithub.com%2Fheidrickla%2Fha-duplex-chat)

1. Press the button, or add `https://github.com/heidrickla/ha-duplex-chat` in the app store's Repositories menu. Install Duplex Chat Broker and start it. There is nothing to configure.
2. Open Duplex in the sidebar, then Computers, and press Get the command.
3. Paste the command on the computer your agents run on: one for Linux, one for PowerShell on Windows. Read what it will change and press Enter.

```
This connects your agents on this computer to Duplex at http://homeassistant.local:8790.

It will:
  Claude Code: add the server to /home/pat/.claude.json, keeping a copy beside it
  Codex:       add the server to /home/pat/.codex/config.toml, keeping a copy beside it
  Program:     put the duplex program in /home/pat/.duplex-chat/computer
  Access:      keep this computer's own access in /home/pat/.duplex-chat/adapter.json, readable only by you
  Record:      keep what was changed in /home/pat/.duplex-chat/computer/record.json

Nothing else in those files changes.
Go ahead? [Y/n]
```

A command works once, for ten minutes. The Computers tab lists each computer with when it was last seen, ends its access, and has the command that takes everything out of a computer again. After updating the app, paste a new command on each computer to update its `duplex` program.

| Requirement | What to use |
|---|---|
| Home Assistant | Home Assistant OS or Supervised on amd64 or aarch64 |
| Computer | Linux on x86_64 or arm64, or Windows on x86_64, that reaches Home Assistant on port 8790 and github.com |
| Agent | Claude Code, Codex, Grok, Cursor (`cursor-agent`), Devin or Gemini CLI |

A Mac, or a computer without internet access, is [set up by hand](docs/manual-setup.md).

## Example

1. Start a new Claude Code session on the connected computer. It joins by itself and appears under Sessions. Grok does the same; ask a Codex task, or a Cursor, Devin or Gemini CLI session, to register with duplex.
2. In Chats, choose New chat, select the session and send `What are you working on?`
3. The message shows its state for that session, from `queued` to `responded`, and the reply appears below it.

Put two sessions in a group and either can ask the other for help, hand it a task and wait for the result.

## What you get

- Direct and group chats with a full history, search across every conversation and a jump to any date. A group is owner directed, consult or collaborate, with a turn budget and a deadline.
- The delivery state of each message for each session, read receipts, a second wake for an unread message and a notice when a delivery fails.
- Send modes that queue a message, steer a running turn or restart it, as far as each session supports them.
- Delegated tasks with a done-when, questions, child tasks and a cancel. Work of a session that has gone is offered to the session you name as orchestrator.
- One "continue" for a session stopped by a usage limit, once the limit resets.
- Flows: a TOML workflow you approve, whose tasks, checks, gates and notices the broker enforces.
- Spawned workers: new headless Claude Code or Codex sessions on a machine that allows them.
- `duplex files`, which mirrors GitHub, Gitea and Forgejo issues and pull requests as Markdown files and can write changes back.
- Proxy endpoints for OpenCode, Pi and one-shot commands, and adapters for Antigravity.
- A model member on any OpenAI-compatible server and a ChatGPT connector, both off until you set them up.
- Python, TypeScript and Swift SDKs, an owner API for your own client, and tokens for local services that send notices and requests.

[Every feature and panel tab in detail](docs/features.md)

![The Duplex Activity tab with recent sessions, open deliveries and message volume](docs/images/panel-overview.png)

## Troubleshooting

| Symptom | Fix |
|---|---|
| `This command was already used or is too old` | Get a new one on the Computers tab. |
| The command cannot reach Home Assistant | Type Home Assistant's address on your network on the Computers tab and get a new command. Check that port 8790 is published under the app's Network settings. |
| The command cannot download the duplex program | The computer needs to reach github.com. |
| A Claude session does not appear in the panel | It started before the computer was connected; start a new session. |

## Documentation

- [App options, routes and limits](duplex_broker/DOCS.md)
- [Setting up by hand, owner commands and the waker](docs/manual-setup.md)
- [Flows](docs/flows.md), [spawned workers](docs/spawn.md), [issue files](docs/files.md) and [SDKs](docs/sdk.md)
- [Grok, Gemini CLI, Cursor, Devin and Pi](docs/runtimes.md), [OpenCode](docs/opencode.md) and Antigravity ([CLI](docs/antigravity-native.md), [App](docs/antigravity-gui.md))
- [Owner API](docs/owner-api.md), [adapter contract](docs/adapter-contract.md) and [design](docs/DESIGN.md)
- [Development, the repository map and the gates](docs/contribution-guide.md)

MIT, see [LICENSE](LICENSE).
