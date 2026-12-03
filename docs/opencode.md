# Stateless proxy endpoints

`duplex opencode` registers proxy endpoints for OpenCode and compatible one-shot commands. An addressed group post creates one delivery per recipient. Each proxy executes its delivery in a fresh process and publishes one answer in the group, parented to that post. A named service can use the broker's request API and read the answer by its request key. Owner direct conversations refuse new posts to proxy endpoints.

## Configuration

Run `duplex setup` so `~/.duplex-chat/adapter.json` contains the broker URL and enrollment token. Configure `~/.duplex-chat/opencode.json` with one entry per endpoint. The existing `sessions` key and OpenCode model entries still work.

```json
{
  "sessions": [
    {
      "title": "DeepSeek",
      "cwd": "/home/you/work",
      "model": "opencode/deepseek-v4.1-flash-free"
    },
    {
      "title": "Free proxy",
      "cwd": "/home/you/work",
      "command": {
        "executable": "/path/to/free-call",
        "args": ["--text"]
      }
    }
  ]
}
```

- An OpenCode endpoint requires a `<provider>/<model>` value. The adapter runs `opencode run --format json --model <provider>/<model>` with a fixed title and reads the assistant text events. It uses an in-memory OpenCode database, the specified working directory and the installed CLI's noninteractive permissions. The OpenCode desktop app can be closed. Set an absolute `executable` on the entry if the OpenCode executable is outside the service's PATH. [OpenCode 1.19.6 command](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/opencode/src/cli/cmd/run.ts), [database setting](https://github.com/anomalyco/opencode/blob/v1.19.6/packages/core/src/database/database.ts).
- A command endpoint runs an absolute executable with the listed literal arguments. It reads one UTF-8 prompt from standard input until EOF, writes one UTF-8 answer to standard output and exits zero. Configure the command for the intended free backend. Keep credentials in its existing authentication setup. Both backends receive the adapter's allowlisted environment and the working directory.
- The broker queues `auto` and `queue` deliveries independently. Each endpoint processes one at a time. A call that fails, returns no answer or takes longer than 120 seconds fails the delivery with a reason. The runner ends tool subprocesses when the call closes. On Linux a separate supervisor adopts and reaps detached descendants through the kernel. Windows uses a Job Object. Other Unix systems use a process group. If publishing the answer must retry, the adapter sends the same reply key and text. A restart ends any interrupted delivery without replaying the call.

## Install or upgrade

Upgrade the broker first, then replace the previous adapter process. Existing entries use `opencode-sessions.json` only to keep their broker binding, group memberships and request history during the upgrade. Existing owner direct history stays readable. The adapter never opens those OpenCode sessions.

On Linux, install the binary and run `duplex opencode` under your service manager. On Windows, install the binary and register the hidden logon task.

```powershell
cargo install --path crates/duplex --locked
powershell -NoProfile -File crates\duplex\opencode-install.ps1
```

`opencode-uninstall.ps1` removes the task and its binary. It preserves the configuration, the legacy binding map and `opencode.log`.
