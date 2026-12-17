# Integration files

`duplex files` turns the issues and pull requests of a Gitea or Forgejo forge and of GitHub into a tree of Markdown files, so an agent works with them through `ls`, `cat`, `grep` and ordinary file writes instead of an API. It is the estate's take on Agent Relay's relayfile: a synced directory rather than a FUSE mount, so it behaves the same on Linux and Windows. The code is `crates/duplex-files`; the subcommand is part of the `duplex` binary.

```
duplex files check --config files.json          read the config and say what it mirrors
duplex files sync --config files.json --once    one pass, then exit
duplex files sync --config files.json           a pass every interval_secs, until stopped
```

Exit status: 0 done, 1 a pass had errors (named on standard error), 2 the arguments or the config are wrong.

## The tree

```
<root>/
  .changes.jsonl                         what changed when, one JSON object per line
  .duplex-files/state.json               cursors, ETags, each item's last written form, notices waiting
  .duplex-files/ledger.jsonl             each write-back, before it is sent and when it is done
  .duplex-files/lock                     held by the running sync; a second one on the root is refused
  <provider>/<owner>/<repo>/
    issues/<n>.md                        an issue with its comments
    pulls/<n>.md                         a pull request with its comments and files
    issues/new/<anything>.md             write-back: a new issue
    issues/<n>.comments/new/<any>.md     write-back: a comment on issue n
    pulls/<n>.comments/new/<any>.md      write-back: a comment on pull request n
```

`<provider>` is the provider's `name` in the config. An item file starts with YAML front matter: `provider`, `repo`, `kind` (`issue` or `pull`), `number`, `title`, `state`, `labels`, `author`, `created_at`, `updated_at`, `closed_at`, `url`, `comments` (the count), and for a pull request `draft`, `merged`, `head`, `base`, `additions`, `deletions` and `changed_files`; last, `write` says whether this file's front matter is written back. Strings are written as JSON strings and lists as JSON arrays, which YAML reads as double-quoted scalars and flow sequences. The body follows: a `# title` heading, the description, for a pull request a `## Files changed` table (the first 300 files, with a line saying so when there are more), and `## Comments`, one `### <author>, <time> (comment <id>)` heading per comment, oldest first.

Each line of `.changes.jsonl` has `at` (the sync's time), `provider`, `repo`, `kind`, `number`, `path` (from the root, with `/`), `change` and, where it applies, `fields` and `updated_at` (the forge's). `change` is `created` (first seen), `updated` (`fields` names what differs: `title`, `state`, `labels`, `comments`, `merged`, or `body` when it is none of those), `restored` (a missing or refused file written again), or a write-back: `opened`, `commented` (`fields` holds `comment <id>`) or `edited` (`fields` holds `state`, `labels` or both). `tail -f` it, or `grep` it by `path`.

## How it stays current

Each pass reads every configured repository in turn. A repository's change list is `GET /repos/{owner}/{repo}/issues?state=all&since=<cursor>` (GitHub adds `sort=updated&direction=asc`), all pages through the `Link` header. The cursor is the newest `updated_at` of the last listing read to its end, taken a second back so a forge whose `since` means "after" still lists an item changed within the cursor's second. The first page goes with `If-None-Match` and the ETag of the same address from the last pass, so a repository with nothing new costs one request answering 304. The sync skips an item whose `updated_at` matches what it last wrote and whose file is there; it reads any other whole (its comments when it has any, and for a pull request `pulls/{n}` and `pulls/{n}/files`) and replaces its file through a temporary file and a rename. The cursor and ETag move only after a listing was read to its end, so an item a failure skipped is listed again next time.

Rate limits: an answer whose `X-RateLimit-Remaining` is 0 blocks the provider until `X-RateLimit-Reset`; a 403 or 429 with `Retry-After`, or one whose message names a rate limit (GitHub's secondary limit), blocks it for that long (60 seconds without a time). While blocked, the provider's calls fail at once without a request, and the pass moves to the next provider. A pass whose requests got no answer or a server error makes the provider wait an interval, doubling each failed pass, up to 30 minutes; refusals (a 4xx) do not. GitHub without a token allows 60 requests an hour, and counted the 304 answers too when this was measured (2026-12-17); a token raises it to 5,000, where 304 answers are free.

A file in the tree that the sync wrote and that is now missing is read again and written back (`restored`).

## Write-back

Write-back is off unless both the provider and the repository say `"write": true`, and it needs a token. Where it is off, a file under `new/` gets a `.error` beside it saying so and is left alone, and an edited item file gets an `.error` and is written again from the forge. Nothing is ever sent for a repository the config does not name; files under such a folder are never read.

- A new issue: a file `issues/new/<anything>.md`. Its title is the front matter's `title`, or else the first line's `# heading`; `labels` in the front matter sets labels; the rest is the body. No other front matter key is taken.
- A new comment: a file `issues/<n>.comments/new/<anything>.md` or `pulls/<n>.comments/new/<anything>.md`, for an item already in the tree. The text after any front matter is the comment.
- State and labels: edit `state` (`open` or `closed`) or `labels` in an item's front matter. The flow form `[a, b]` and the block form (`labels:` then `  - a` lines) are both read, as are plain, single-quoted and double-quoted scalars. Any other change to an item file is not written back: the file is written again from the forge, with an `.error` saying so (a change to state or labels in the same edit is still sent).

Only `.md` files whose names do not start with a dot are read under `new/`, so an editor's temporary files are left alone, and a link is never followed: a linked file, or a `new` or `<n>.comments` folder that is a link, is skipped, so nothing outside the tree is read and sent. Line breaks may be `\r\n`.

Each write is applied once. Its ledger key is a hash of the repository, the file's path and what it asks for (the file's text, or the state and labels asked for). Before the request, `{"state": "pending"}` is appended to `.duplex-files/ledger.jsonl` and flushed; after the forge's answer, `{"state": "done"}` with the new issue's number or the comment's id. What is posted ends with an invisible marker, `<!-- duplex-files:<key> -->`. A pass that finds a write still `pending` (the process died, or the connection dropped, between the forge acting and the ledger's `done`) first looks for the marker among the repository's issues, or the item's comments, updated since ten minutes before the pending entry, and records the one it finds instead of posting again. A state or label change sets values, so a pending one is simply sent again. After a write is done, the file under `new/` is deleted and the item's own file is written from the forge, so the tree shows the real issue or comment.

A failed write leaves `<file>.error`, with the time and the forge's answer (never a token). A failure a later try may not repeat (no answer, a server error, a rate limit) is tried again on the next pass and the `.error` goes once it succeeds. A refusal (a 4xx, a file that cannot be read, a label the forge does not have) is recorded in the ledger as `failed` and not tried again while its `.error` is there: change the file, or delete the `.error` to try the same text again. On Gitea and Forgejo labels are set by id, so a label name the repository does not have is refused before anything is posted; GitHub takes names.

## Notices

A repository may name sessions in `notify`, each a broker binding id or a session title. When a pass finds one of its items changed, each named session gets a notice through the broker's named-service API (`duplex_broker/DOCS.md`, Services): `POST /api/service/<service>/notices`. A notice wakes nothing; the session reads it with `bridge_notices`, so it learns of a new comment without polling the forge. The text names what changed (new comments and who wrote the latest, a state change, a merge, new labels, a new title), the item's title and its file, for example `forge/acme/app issue 4: 1 new comment, the latest by lewis. "Crash on start". File forge/acme/app/issues/4.md`; the broker prefixes `[<service> status data]`. A repository's first import sends none. Titles are resolved through `GET /api/service/<service>/sessions` among live sessions; a title no live session has, or two share, waits. Each notice's `client_message_id` is a hash of the item, its `updated_at` and the session, so a notice posted again after a lost answer is recorded once. Notices the broker has not accepted wait in `state.json` (at most 500) and go on the next pass; one the broker refuses for its recipient (a 4xx other than 401 and 429) is dropped and logged. Changes the sync made itself are in the change log and send no notice.

The broker needs a service entry for it, in the add-on's `services` option, for example `{"name": "files", "token": "<a long random value>"}`; the same value goes in the file or variable `notices` names.

## Config

JSON. A relative `root` is taken from the config file's folder.

```json
{
  "root": "/home/you/forge-tree",
  "interval_secs": 60,
  "providers": [
    {
      "name": "forge",
      "kind": "forgejo",
      "api_url": "http://forge.lan:3000",
      "token_file": "/home/you/.duplex-chat/forge-files.token",
      "write": true,
      "repos": [
        {"repo": "heidrickla/ha-duplex-chat", "write": true, "notify": ["ha-management orchestrator"]},
        {"repo": "heidrickla/airgap-secops", "pulls": false}
      ]
    },
    {
      "name": "github",
      "kind": "github",
      "token_env": "GITHUB_TOKEN",
      "repos": [{"repo": "heidrickla/ha-duplex-chat"}]
    }
  ],
  "notices": {
    "broker_url": "http://127.0.0.1:8790",
    "service": "files",
    "token_file": "/home/you/.duplex-chat/files-service.token"
  }
}
```

| Key | Meaning |
|---|---|
| `root` | The tree's root. |
| `interval_secs` | Seconds between passes, at least 10 (default 60). |
| `providers[].name` | The provider's folder and its name in notices: lower-case letters, digits and hyphens. |
| `providers[].kind` | `github`, or `gitea` (alias `forgejo`). |
| `providers[].api_url` | GitHub's API root (default `https://api.github.com`), or a forge's origin, to which `/api/v1` is added. Required for a forge. |
| `providers[].token_file`, `token_env` | Where the token is read: the first line of a file, or an environment variable with an upper-case name. Neither: anonymous, read only. |
| `providers[].write`, `repos[].write` | Write-back, on only when both are true (default false). |
| `repos[].repo` | `owner/name`. |
| `repos[].issues`, `repos[].pulls` | Which kinds are mirrored (default both). |
| `repos[].notify` | Sessions that get a notice when an item changes; needs `notices`. |
| `notices.broker_url` | The broker, an `http://` address. |
| `notices.service` | The service's name in the broker's `services` option. |
| `notices.token_file`, `token_env` | Where the service's token is read. |

A token never goes in the config: a `token` key is refused as an unknown field, a `token_env` that is not an upper-case variable name is refused without repeating it, and a config error repeats a value only when it is a field name. Tokens are read once at start. They are sent only to their own provider's API origin (a `Link` to another origin is refused), never printed, and kept out of every file the sync writes.

## Transport

A plain `http://` address (a forge on the LAN) goes through ureq, as the broker does. An `https://` address goes through `curl`, as `duplex compat check` does, so the `duplex` binary still carries no TLS stack; curl ships with Linux distributions and with Windows 10 and later. curl gets every option, the authorization header included, as a config on its standard input (`-K -`), so the token never appears on a command line, and `-q` keeps a `.curlrc` out.

## Limits

- Polling, not webhooks: a change shows within one interval plus the pass.
- Only state and labels are written back from an item file; title and body edits are not, and neither are pull request reviews, review comments, assignees or milestones.
- An issue or comment deleted or moved at the forge stays in the tree; the listing by `since` does not show deletions.
- A pending write whose issue or comment was deleted at the forge before the next pass is posted again: its marker is no longer there to find.
- Pull request files past the first 300 are counted, not listed.
- Editing a file under `new/` while its write is still pending (after a pass that got no answer) makes it a different write, which is posted on its own; let the pending one finish first.
- `.changes.jsonl` and `ledger.jsonl` only grow; rotate them with the sync stopped.
