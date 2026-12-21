# dirtrace

Record every change in a directory over time, then replay it. Built to watch how a coding agent works: start the recorder, let the agent run, and afterwards scrub through every write, diff and rename in order, with the agent's turns marked on the timeline.

Project-agnostic: it works on any directory and needs nothing from the project.

## One command: `dirtrace serve`

```sh
cargo install --path .              # needs ../codemeter next to this folder
dirtrace serve ~/code               # a repository, or a folder of repositories
```

For as long as it runs, this:

- **records** every file change under the folder (each repository's `.gitignore` is honoured),
- **imports token usage** from Claude Code and opencode sessions started anywhere inside the folder: every model request with its token counts, and every tool call (reads, edits, searches, shell commands) with an estimate of the tokens its result added to the context,
- **serves MCP tools** at `http://127.0.0.1:7357/mcp`, so the agent itself can check token use, file activity and code metrics,
- **serves a live web page** at `http://127.0.0.1:7357/` and the full replay at `/replay`.

Nothing needs installing in the agents for the import. To give them the MCP tools:

```sh
claude mcp add --transport http dirtrace http://127.0.0.1:7357/mcp
```

```jsonc
// opencode.json
{ "mcp": { "dirtrace": { "type": "remote", "url": "http://127.0.0.1:7357/mcp" } } }
```

Options: `--addr` (default `127.0.0.1:7357`), `--store`, `-x 'glob'`, `--no-agents`, `--poll-secs` (2), `--verbose` to print every event. Stop with Ctrl-C; running it again on the same store resumes.

### MCP tools

| Tool | What it returns |
|---|---|
| `activity` | Totals for the recording or a recent span (`since: "30m"`): tokens per agent session (context sent, cache reads and writes, output), tool calls per tool with estimated result tokens, the files that cost most to read or changed most, change counts, markers. |
| `timeline` | Events in order (file changes, model requests, tool calls, markers), filterable by kind, path, session and time. |
| `file_history` | One file's reads, tool calls and recorded changes. |
| `change` | One event with its unified diff. |
| `mark` | Puts a marker on the timeline. |
| `compare`, `measure`, `function_info`, `list_metrics` | codemeter's structural metrics. `path` is relative to the served folder, e.g. `path: "myrepo"`. |

### Where the token numbers come from

| Agent | Source | Read from |
|---|---|---|
| Claude Code | session transcripts | `~/.claude/projects/**/*.jsonl` (or `$CLAUDE_CONFIG_DIR/projects`) |
| opencode | its session store, all three layouts: JSON files, SQLite 1.x, SQLite 2.x | `~/.local/share/opencode` (or `$OPENCODE_DATA_DIR`, `$XDG_DATA_HOME/opencode`) |

Only sessions whose working directory is inside the served folder are imported, and only from the time the store was created. Each imported event keeps its source id, so nothing is imported twice.

What the numbers mean:

- A **request** event is one model call. `context` = uncached input + cache read + cache write: everything the model was sent. Output includes reasoning when the agent reports it apart.
- A **tool** event is one tool call. `result_tokens` is an **estimate** (result characters / 4) of what the result added to the context. That content is then re-sent with every later request in the session, mostly as cheap cache reads, so a big early read keeps costing until the context is compacted.
- Tokens are counted per request, not per file. Per-file numbers are the estimates of the tool results that named that file.

`dirtrace import` does the same import once, into an existing recording made with `record`:

```sh
dirtrace import --store myproj.dirtrace            # sessions since the store was created
dirtrace import --store myproj.dirtrace --since 2h
```

## Quick start

```sh
cargo install --path .              # or: cargo build --release

dirtrace record ~/code/myproj       # Ctrl-C to stop; writes ./myproj.dirtrace
# … let the agent work …

dirtrace log                        # the timeline
dirtrace show 42                    # one change and its diff
dirtrace replay --diff --speed 20   # play it back in the terminal
dirtrace html -o replay.html        # time graph + scrubber in the browser
dirtrace checkout 42 -o /tmp/at42   # the whole directory as it was at event 42
```

Read commands find the store from `--store`, `$DIRTRACE_STORE`, or the only `*.dirtrace` folder in the current directory.

## Commands

| Command | What it does |
|---|---|
| `record <dir>` | Watch `<dir>` and append every change until Ctrl-C. Running it again on the same store resumes, and first records anything that changed while it was off. |
| `serve <dir>` | Record, import agent token usage, and serve MCP tools and a live web page (see above). |
| `import` | Import Claude Code and opencode token usage and tool calls into an existing store. |
| `mark "<text>"` | Put a marker on the timeline (an agent turn, a prompt, "tests pass"). Safe to call while recording. |
| `log` | List events: `#seq +mm:ss.mmm kind path +added -removed`. `--json` gives one object per line with `seq` and `t_ms`, for scripts and models. |
| `show <seq>` | One event with its unified diff. |
| `replay` | Print the events with their original pacing (`--speed`, `--max-gap`), optionally with `--diff`. |
| `files [seq] [--at T]` | Files that existed at that point. |
| `cat <path> [seq] [--at T]` | A file's content at that point. |
| `checkout [seq] [--at T] -o <dir>` | Rebuild the whole directory as it was at that point. |
| `html -o replay.html` | A single self-contained HTML file: one row per file, one dot per change (size = lines changed), markers as dashed lines, a play button and scrubber, the diff of the current change, and the file tree at that moment. Click a file to see its content at that moment. Arrow keys step, space plays. The URL keeps `#seq`, so a link points at one moment. |

`log` and `replay` take `--path <text>`, `--from <seq>`, `--to <seq>` and `--no-init`. Times for `--at` can be `90`, `90s`, `1:30`, `2m` or `1500ms` from the start of the recording.

## Marking agent turns

Markers are what make a replay readable. With Claude Code, hooks can add them automatically. In the project's `.claude/settings.json`:

```json
{
  "hooks": {
    "UserPromptSubmit": [{ "hooks": [{ "type": "command",
      "command": "jq -r '.prompt' | head -c 80 | xargs -0 dirtrace mark" }] }],
    "Stop": [{ "hooks": [{ "type": "command", "command": "dirtrace mark 'agent stopped'" }] }]
  }
}
```

and start the agent with `DIRTRACE_STORE=/path/to/myproj.dirtrace` in its environment. Any other agent or script can do the same by calling `dirtrace mark`.

## What gets recorded

- Regular files under the directory. Symlinks, sockets and empty directories are not recorded.
- `.git/` is always skipped, and so is the store itself if it lives inside the directory.
- `.gitignore` files at every level, and each repository's `.git/info/exclude`, are honoured (turn off with `--no-gitignore`). Add more with `-x 'glob'`, repeatable.
- Files larger than `--max-size` (20 MB) are logged with their size, but their content is not stored.

Keep the store **outside** the watched directory (the default is the current directory, `./<name>.dirtrace`), so the agent never sees it.

## How it works

- **Watcher events are hints, not facts.** The OS watcher (inotify, FSEvents, ReadDirectoryChangesW via the `notify` crate) only says which paths to look at. For each one, dirtrace stats and hashes the file and compares it with what it last recorded. So the log contains real content changes, however the OS reports them: an editor's "write temp file, rename over" becomes one `modify`, and touching a file without changing it records nothing.
- **Batches.** Events are collected until writes go quiet for `--debounce-ms` (75 ms), or for at most `--max-batch-ms` (300 ms). Writes to one file closer together than that are merged into one change. A file that is created and deleted inside one batch never shows up.
- **Renames** are detected when a delete and a create in the same batch have identical content.
- **Rescan.** Every `--rescan-secs` (10 s) it walks the tree to catch anything the watcher dropped. Unchanged files are skipped by size and mtime, so this is cheap.
- **Storage.** `events.jsonl` is an append-only log, one JSON event per line, and the line number is the event's `seq`. Each version of each file is stored once in `blobs/`, named by its BLAKE3 hash and zstd-compressed. Identical content is stored once, however often it appears. Diffs are computed when you look, so the log never goes out of sync with the content.

Event fields: `at` (Unix ms), `kind` (`session_start`, `init`, `create`, `modify`, `delete`, `rename`, `mark`, `request`, `tool`, `session_end`), `path`, `from` (renames), `hash`, `prev` (hash before), `size`, `binary`, `added`, `removed` (lines), `note`. Imported agent events add `agent`, `session`, `model`, `tokens` (`input`, `output`, `cache_read`, `cache_write`, `reasoning`), `tool`, `result_tokens`, `ms` and `ext` (source id).

## Limits

- Changes are seen at batch granularity, not per `write()` call.
- Agent events are appended a second or two after they happen, so the log is in time order only roughly. Viewers place them by time.
- Both imports are tested against fixtures in the formats that existing usage tools (ccusage, CodeBurn) read, not against live Claude Code or opencode installs. Unknown shapes are skipped rather than misread, so a format change shows up as missing data, not wrong data.
- Reads by tools that don't name a file (a `grep` over a folder, a shell `cat`) count toward the tool and the session, not toward a file.
- Very large trees (100k+ files) work, but the initial scan hashes everything once, and Linux may need a higher `fs.inotify.max_user_watches`.
- The HTML viewer recomputes state from the start on each step, which stays fast up to tens of thousands of events.

## Tests

`tests/serve_smoke.sh` starts `serve` on a folder with two repositories, a fake Claude Code transcript and a fake opencode store, then checks the MCP tools, the web routes, the Origin check, a clean stop and that re-importing adds nothing. `cargo test` covers the transcript and opencode parsers.

`tests/smoke.sh` records a scripted session (creates, modifies, an ignored file, a rename, an atomic write, a delete, an offline change) and checks `log`, `show`, `checkout`, resume and `html`.
