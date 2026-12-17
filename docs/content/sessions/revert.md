---
title: "Conversation and file revert"
description: "Go back to an earlier message in a conversation, and undo the file changes a session made after it."
---

Choose `Revert conversation`, `Revert files`, or `Revert both` on a message to undo later work.

## Conversation revert

A conversation revert moves the [session head](/docs/sessions/#session-history-and-the-head) without deleting items.

| Chosen item | Where the head lands |
| --- | --- |
| A user prompt | Before that prompt, and the prompt returns to the composer |
| Any other item | After that item, which stays in the conversation |

- Sending a prompt after a revert creates a new branch from that point. The abandoned branch stays stored.
- `Unrevert` is available until new work commits the new branch.
- `Esc Esc` with no session work left opens the rewind picker, which makes the same conversation-only revert. If tasks are still active, `Esc Esc` stops that work instead.

## File revert

File revert undoes the file changes that this session's tool calls made after the chosen message, newest first. Files that no record names stay as they are, including your own edits.

For example, the agent edits `a.rs` and `b.rs`, and then you edit `c.rs`. A file revert to the prompt that started the agent's turn restores `a.rs` and `b.rs` and leaves `c.rs` alone.

The chosen message sets the boundary as in a [conversation revert](#conversation-revert). A user prompt reverts the changes of its own turn too, and any other item keeps the changes made up to it. A message that compaction rewrote counts from its original.

### Preview and run a file revert

File revert requires confirmation on the same message.

1. Choose `Revert files` or `Revert both` to preview how many files Caudra would create, replace, and delete. The preview also counts later calls without records. Their changes stay in place.
2. Repeat the same action to run the revert.

Another revert, `Unrevert`, or a new turn discards the preview. After a new turn, Caudra refuses the first confirmation attempt. Repeat the action for a fresh preview.

### File revert conflicts

Before writing, Caudra checks every path the file revert would touch. One conflict cancels the entire revert, including the conversation change. The notice lists conflicts by kind and path. `Revert conversation` still works.

| Conflict | What happened |
| --- | --- |
| `changed` | The file changed since Caudra recorded it |
| `interleaved` | Another edit changed the file between two records |
| `unrecorded` | Caudra could not store the file |

### When Caudra refuses a file revert

Caudra refuses a file revert, and names the reason, in these cases:

- The records it needs were dropped to keep the store within its [size budget](#limits).
- Calls of this session are still changing files.
- An earlier file revert did not finish.
- The chosen message is a rewritten message whose original Caudra cannot find.
- The chosen message comes before the point where the session's records begin.

A session's records reach back only to the point where its current store took over.

| Session | Records begin |
| --- | --- |
| Recording came back on after being off | Where recording came back on |
| Moved to another directory | Where it moved |
| Saved by an older version | At its first load |
| A fork | Where its parent's records begin |

### Unrevert

`Unrevert` restores the files first, then the conversation head.

- `Unrevert` undoes all consecutive reverts together.
- If a reverted file has changed since the revert, the conflict blocks `Unrevert` for all files and the conversation.
- New work keeps the reverted files as they are and ends `Unrevert`.

### File revert after Caudra stops

If Caudra stops during a file revert, some files can be fully reverted while others remain unchanged.

- When you reopen the session, the revert stays pending. Use `Unrevert` to put back what changed or start new work to keep the files as they are.
- If the revert finished after Caudra stopped, Caudra recognizes it on reload and shows a notice. The conversation stays where it was.
- A call that was still running when Caudra stopped counts as a call without a record.

Records from the workspace snapshots of earlier versions are not migrated.

- A file revert that an older version left pending is cleared when its session loads, with a notice, and can no longer be unreverted. If Caudra stopped during that revert, some files may be partly restored.
- `caudra storage prune` and the TUI sweep delete the old `session-snapshots/` and `workspace-snapshots/` directories.

### What file revert cannot undo

File revert covers regular files and symbolic links in the session directory. It cannot reverse these changes:

- running processes
- databases
- network calls
- Git branches or index state
- nested repository state
- changes outside the session directory

`/cd` changes the process workspace for every live session, so Caudra blocks it while any session is busy or has a pending revert.

### Recording

Caudra records file changes in the TUI, `--print`, the SDK, and ACP alike, unless [change recording is off](#disable-change-recording).

Caudra records the file changes of each tool call, with the content before and after. A call that changes nothing leaves no record.

| Call | What its record covers |
| --- | --- |
| File tools | The paths they write |
| Shell lines that only read, such as `git status`, `rg`, or `ls` | Nothing |
| Shell lines whose writes are all literal paths | The paths that `rm`, `mv`, `cp`, `touch`, `mkdir`, `ln`, `tee`, and `sed -i` change, and the targets of output redirects |
| Other shell lines and plugin tools | The whole session directory |
| [`code`](/docs/code/) runs | The whole session directory, from the first server call that may change files to the end of the run |
| `code` runs that call no server, or only `history`, decision helpers, and tools a recognised server marks read-only, as in plan mode and read-only agents | Nothing |

- A glob, a variable, a heredoc, an unlisted option, or any other program sends a shell line to the whole directory.
- `cp` and `ln` record only the destination. `mv` or `cp` into a directory records that whole directory.
- Paths outside the session directory are not recorded.
- Your own edits, including `!` commands from the composer, get no record of their own.

A whole-directory record cannot tell who made a change. An edit that you or another program make while such a call runs counts as that call's change, and a file revert undoes it. Long background shell commands widen this window.

### When a change record cannot be made

If Caudra cannot start recording a change, the reason determines whether the tool call runs.

```mermaid
flowchart TD
  call[Call may change files] --> start{Can recording start?}
  start -->|yes| run[Call runs]
  start -->|store refuses| gap[Call runs without a record]
  start -->|busy or other error| blocked[Call blocked]
  run -->|recording fails| gap
  run -->|changes recorded| recorded[Call has a record]
```

| Problem | Result |
| --- | --- |
| The record would exceed a [limit](#limits), the store is full, or the workspace keeps no records | The call runs without a record |
| Recording fails after the call runs | The changes stand without a record |
| The store is busy or another error prevents recording from starting | Caudra blocks the call with `could not record the workspace before changing it` and the reason. If opening the store failed temporarily, retry the call |

For calls without a record, Caudra shows the reason once and counts the calls in later previews.

### Where change records are stored

Each workspace has one store of change records under the Caudra state directory, in `workspace-changes/<workspace-hash>/`. Every session that works in the workspace shares that store.

- Every new record trims the store back to `max_bytes_mb`, dropping the oldest records first, whichever session made them.
- Records never include the Caudra state directory. A session whose directory contains the stores, such as one started in your home directory, records nothing, and Caudra says so once.

### Disable change recording

Run `caudra --no-snapshots` to turn change recording off for one process. The flag applies to TUI, `--print`, SDK, and ACP sessions, and overrides the configured value without saving it.

For a persistent setting, add this to your `caudra.toml`:

```toml
[storage.snapshots]
enabled = false
```

While recording is off, file revert is unavailable and conversation revert still works.

- Records already made stay in the store, but a file revert cannot reach back past the point where recording comes back on.
- An existing file revert can still be unreverted.

### Limits

Change recording limits the size and number of files Caudra can save for a revert.

| Setting | Default | Effect |
| --- | --- | --- |
| `storage.snapshots.enabled` | `true` | `false` turns change recording off |
| `storage.snapshots.max_bytes_mb` | `512` | The most file data one record may cover, and the size each workspace store is trimmed to |
| `storage.snapshots.max_files` | `50000` | The most files one record may cover |
| `storage.snapshots.max_file_bytes_mb` | `100` | Larger files are not stored |

- A value above the default is lowered to it. Zero is rejected when the configuration loads.
- Exceeding `max_bytes_mb` or `max_files` lets the call run without a record. Every covered file counts, changed or not.
- In a session directory over these limits, only file tools and shell lines with literal paths are recorded. A named directory over them, such as the target of `rm -r`, is refused too.
- A file over `max_file_bytes_mb` is not stored. When a call changes one, a revert across that call stops with an `unrecorded` conflict.
- A revert restores only the executable bit. Existing files keep their other permission bits. Recreated files get default permissions from your umask.

These rules determine which paths Caudra records:

- Whole-directory records respect each directory's `.gitignore`, even outside Git repositories. They ignore `.git/info/exclude` and the global Git ignore file.
- Calls that record specific paths include those paths even when `.gitignore` ignores them.
- Caudra records symbolic links as links and never follows them.
- Whole-directory records exclude nested repositories, special files such as sockets and devices, and other filesystems.
- Records never hold `.git`, `.ssh`, `.workcell`, `.env`, `.npmrc`, `.pypirc`, or `.netrc` at the top of the session directory.
- A change to anything left out is not recorded, and a revert leaves it alone.
