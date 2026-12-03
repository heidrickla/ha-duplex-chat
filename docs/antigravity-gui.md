# Antigravity App GUI Duplex adapter

This is an MCP route for conversations in the Antigravity App. It is separate from
the subscription-backed native `duplex antigravity` controller. Neither route
uses an API key or enables credit fallback. The GUI route does not start, resume,
or wake an idle App conversation.

## Delivery contract

Each App conversation UUID becomes its own broker binding under provider
`antigravity`, endpoint `antigravity-gui-mcp`, with `delivery: on_demand` and
`send_modes: [auto]`. Sending to that binding queues a message. The server has
no background claim loop. A guarded `bridge_receive` call in that same App
conversation makes one explicit `pull` claim and reads the delivery into its
tool result. A second conversation has a different binding and cannot claim
that queue. Existing wake bindings continue to use the normal claim path.

The broker does not report a GUI delivery as read merely because the MCP process
is running. Service requests keep their ordinary deadline, including while
queued. If a process dies after claiming but before returning a tool result,
registration with its saved current token closes that in-flight delivery as
uncertain. It is not silently replayed. The owner can inspect, redirect, or
resend it. No GUI binding declares a re-wake route, enters the wake ladder, or
qualifies for the desktop waker, which selects only Claude and Codex sessions.

## Identity boundary

Use `duplex gui-mcp --workspace DIR --state DIR` as the `duplex_gui` stdio MCP
server and `duplex gui-hook --workspace DIR --state DIR` as its PreToolUse hook.
Both commands require the same existing absolute workspace and private absolute
receipt state path. The hook reads Antigravity's documented `conversationId`,
`workspacePaths`, and `toolCall`. It guards the lazy `call_mcp_tool` and eager
`mcp_duplex_gui_*` routes, denies a caller-supplied `_gui_context`, and adds a
single-use receipt for the server and exact business arguments. The eager
display-only `toolSummary` is omitted from the digest because it is not sent
to the MCP server. The server consumes the receipt before loading broker config
or registering a binding. An absent, malformed, expired, changed, or replayed
receipt fails closed. The hook emits only `allow` or `deny`; it never grants
native tool approval.

The adapter reuses the owner's existing `~/.duplex-chat/adapter.json` enrollment
and stores each GUI conversation's current binding token in that adapter's
private binding directory. It does not use the native CLI conversation UUID.
All GUI tools except Codex-only `bridge_register` are listed. The first guarded
tool call registers its own conversation and `bridge_status` reports
`delivery: on_demand`.

## Owner installation boundary

Before any live change, pin and test the broker and GUI binary together, back up
the broker database, and prepare a precise preview of the global Antigravity
MCP and hook entries. Preserve the existing `agent_memory` MCP server and all
unrelated configuration. Record the original config digests and make private
backups; refuse installation if either file drifts. Install only after the
owner approves that exact Console Run. A rollback removes only the owned GUI
entries against the recorded installed digests, restores the private backups,
and reconciles GUI bindings and queued/in-flight deliveries. Leave the native
controller and memory server in place.

After installation, exercise two fresh App conversations on both lazy and eager
routes. Send distinct broker messages to A and B, verify each receives only its
own message after `bridge_receive`, and verify no delivery is claimed before a
tool call. Test reply, receipt, request expiry, and a restart after a claim.
Do not describe this adapter as unattended delivery unless a separate measured
App wake capability is implemented and verified.
