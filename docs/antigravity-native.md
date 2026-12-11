# Native Antigravity subscription adapter

`duplex antigravity` owns one newly created native CLI session. It uses the signed-in personal subscription through an Antigravity CLI 1.x release that advertises the stream, resume, settings, sandbox and quota commands it needs. Versions 1.5.20 and 1.5.21 have been checked against that command surface. Every native invocation supplies session settings `useG1Credits=false`, `toolPermission=request-review` and `enableTerminalSandbox=true`, plus `--sandbox`. It does not use an API key or fall back to API credits. Only explicit Gemini or GPT-OSS model IDs are accepted. Installing the broker's schema 22 provider support and enrolling this machine remain separate operator actions.

The existing `~/.duplex-chat/adapter.json` supplies broker enrollment. Create `~/.duplex-chat/antigravity.json` with ordinary nonsecret configuration:

```json
{
  "title": "Antigravity management",
  "cwd": "/home/you/projects/antigravity-management",
  "model": "gemini-3.8-flash-low",
  "binary": "/home/you/.local/bin/agy",
  "quota_url": "http://192.0.2.10:8096/api/feed/antigravity"
}
```

`trust_memory` defaults to false. After explicit owner approval, true adds only the per-session permission `mcp(agent_memory/*)` for this account's own configured memory server. Credit fallback stays disabled, sandboxing and request-review remain enabled, and other native tool approvals stay in force. Discovery alone is not a successful tool call: the exact-settings nonce probe without this trust was denied before tools/call. Revoke the opt-in and restart the owned controller to remove that session grant. A final authenticated own-memory call still has to pass after provisioning.

`native_home` optionally selects a deliberately isolated native profile for canaries. Leave it absent for the account's normal profile. No existing GUI conversation is attached or restarted. The controller waits for the CLI's genuine `init` conversation UUID and request-review permission confirmation before it registers provider `antigravity`, endpoint `antigravity-native-stream`. A file lock prevents a second controller. The current broker token, native UUID and cumulative turn position are saved atomically in owner-only `antigravity-session.json`; they are not conversation history.

The adapter supports `auto` and `queue`, actual correlated replies, and idle session resume. A native `user_input` acknowledgement precedes the broker's accepted status. Only a successful result for that same UUID and next cumulative turn may become the delivery's reply. Service and peer messages retain their sender attribution. A reply to a session that asked in a group is addressed back to that session; when the owner's controls refuse that (a pause, an owner stop, the asker gone), the same reply reaches the owner alone. Network retries preserve the same input and reply idempotency key. A new broker lease reconciles existing deliveries without resending the model prompt.

Live GUI attachment, steering, native interruption and permission relaying are unsupported. A caller can stop waiting without claiming that the model was cancelled. Native permission requests retain normal native review. A turn is bounded at 30 minutes. If a native process dies after input was sent, the persisted pending marker prevents automatic replay or a replacement session; the owned turn needs explicit reconciliation. Preserve that marker and session state. Do not clear it merely to restart a prompt. An idle restart resumes the same session. Use a user service with `KillMode=control-group` so stopping it also drains native descendants.

`duplex antigravity quota` exports native metadata without a model prompt. It uses `agy usage --json` when the CLI advertises it and native `/usage` text on older command surfaces. A failed structured read reports unavailable quota. The optional quota URL receives the same version 1 envelope every five minutes, with collection and publication on one background worker scheduled while idle. Each native group carries independent `week` and `5h` windows, remaining percent, canonical `used_pct=100-remaining_pct`, and a nullable future UTC reset. Disabled buckets are omitted. Absent, epoch and expired resets become null. A failed read publishes empty windows with an error. Showing the native Claude/GPT quota group never enables Claude model routing.

Before enabling automatic startup, install the current compatible CLI and adapter, prepare backups and a rollback, configure the new agent's own memory credential and tracker hook, and exercise a fresh native session in the final workspace. The native CLI and GUI versions are distinct: CLI 1.5.20 and 1.5.21 command surfaces have been checked; a future 1.x update must still advertise the required capabilities and its stream must pass the adapter's runtime validation. Existing GUI 2.35.2 conversations remain untouched.
