---
title: "Conversation and file revert"
description: "Go back to an earlier message in a conversation, and undo the file changes a session made after it."
---

## Conversation revert

A conversation revert changes the active head rather than deleting items. Selecting a user prompt lands before that prompt and restores it to the composer. Other item types are inclusive.

Sending a prompt after revert creates a new branch from that point. The abandoned branch remains stored. Unrevert is available until new work commits the new branch.

`Esc Esc` with no session work left uses the same conversation-only mechanism through the rewind picker. If tasks are still active, it stops that work instead.

## File revert

File revert undoes the file changes that this session's tool calls made after the chosen message, newest first. Files that no record names stay as they are, including your own edits. If the agent edits `a.rs` and `b.rs` and you then edit `c.rs`, reverting to the prompt that started the agent's turn restores `a.rs` and `b.rs` and leaves `c.rs` alone.

The chosen message sets the boundary as in a [conversation revert](#conversation-revert). A user prompt reverts the changes of its own turn too, and any other item keeps the changes made up to it. A message that compaction rewrote counts from its original. Caudra refuses a file revert at a rewritten message whose original it cannot find.

The first **Revert files** or **Revert both** only previews. It counts the files the revert would create, replace, and delete, and the later calls that ran without a record and keep their changes. Repeat the same action to run it. Any other revert, an unrevert, or a new turn drops the preview. After a new turn, the repeated action is refused, and the next one previews again.

Before writing anything, the revert checks every path it would touch. A path is a conflict when the file changed since it was recorded (`changed`), when another change landed between two of the records (`interleaved`), or when a record could not store it (`unrecorded`). One conflict aborts the whole revert, conversation half included, and the notice lists the conflicts by kind and path. **Revert conversation** still works.

Caudra also refuses a file revert, and names the reason, when the records it needs were dropped to keep the store within its [size budget](#limits), when calls of this session are still changing files, or when an earlier file revert did not finish.

A session's records reach back only to the point where its current store took over. That point moves forward when recording comes back on after being off, and when the session moves to another directory. A session saved by an older version starts at its first load. A fork starts where its parent does. A file revert to a message before that point is refused.

**Unrevert** puts the reverted files back, then moves the conversation head back. Reverts made one after another stack, and Unrevert undoes all of them. A file that changed since the revert is a conflict, and then nothing is unreverted. New work in the session keeps the reverted files as they are and ends unrevert.

If Caudra stops during a file revert, the store works out from the records and the files how far it got the next time it opens. The session keeps that revert pending: Unrevert puts back what it changed, and new work keeps the files as they are. A revert that finished after Caudra stopped is adopted with a notice, and the conversation stays where it was. A call that was still running when Caudra stopped counts as a call without a record.

Records are not migrated from the workspace snapshots of earlier versions. A file revert that an older version left pending is cleared when its session loads, with a notice, and can no longer be unreverted. If Caudra stopped during that revert, some files may be partly restored. `caudra storage prune` and the TUI sweep delete the old `session-snapshots/` and `workspace-snapshots/` directories.

File revert covers regular files and symbolic links in the session directory. It cannot reverse running processes, databases, network calls, Git branches or index state, nested repository state, or changes outside the session directory. `/cd` changes the process workspace for every live session and is blocked while any session is busy or has a pending revert.

### Recording

Sessions record in the TUI, `--print`, the SDK, and ACP alike, unless [change recording is off](#disable-change-recording).

Before a tool call that may change files, Caudra records what the call can change. After the call it records the same scope again and keeps only what changed, with the content before and after. A call that changes nothing leaves no record.

| Call | What its record covers |
| --- | --- |
| File tools | The paths they write |
| Shell lines that only read, such as `git status`, `rg`, or `ls` | Nothing |
| Shell lines whose writes are all literal paths | The paths that `rm`, `mv`, `cp`, `touch`, `mkdir`, `ln`, `tee`, and `sed -i` change, and the targets of output redirects |
| Other shell lines and plugin tools | The whole session directory |
| [`code`](/docs/code/) runs | The whole session directory, from the first server call that may change files to the end of the run |
| `code` runs that call no server, or only `history`, decision helpers, and tools a recognised server marks read-only, as in plan mode and read-only agents | Nothing |

A glob, a variable, a heredoc, an unlisted option, or any other program sends a shell line to the whole directory. `cp` and `ln` record only the destination, and `mv` or `cp` into a directory records that whole directory. Paths outside the session directory are not recorded. Your own edits, including `!` commands from the composer, get no record of their own.

A whole-directory record cannot tell who made a change. An edit that you or another program make while such a call runs counts as that call's change, and a file revert undoes it. Long background shell commands widen this window.

When a record cannot be made, the reason decides what happens. If the store refuses it, for example because the record would pass a [limit](#limits), the store is full, or the workspace keeps no change records, the call runs without a record. Caudra shows the reason once, and later previews count the call. If the store is busy or another error occurs, Caudra blocks the call and names the reason, so no change runs without its record. A store that fails to open with a transient error blocks calls until a later call opens it.

Records are stored in the Git object format under the Caudra state directory, in `workspace-changes/<workspace-hash>/`. Each workspace has one store, shared by every session that works there. Every new record trims the store back to `max_bytes_mb`, dropping the oldest records first, whichever session made them.

Records never include the Caudra state directory. A session whose directory contains the stores, such as one started in your home directory, records nothing, and Caudra says so once.

### Disable change recording

Run `caudra --no-snapshots` to turn change recording off for one process. The flag applies to TUI, `--print`, SDK, and ACP sessions.

For a persistent setting, add this to your `caudra.toml`:

```toml
[storage.snapshots]
enabled = false
```

`--no-snapshots` overrides the configured value without saving it.

File revert is unavailable while recording is off. Conversation revert still works. Records already made stay in the store, but a file revert cannot reach back past the point where recording comes back on. An existing file revert can still be unreverted.

### Limits

A whole-directory record walks the session directory. The walk applies the `.gitignore` file of each directory, whether or not the workspace is a Git repository, and does not read `.git/info/exclude` or the global Git ignore file. It stores symbolic links as links and never follows them. It leaves out nested repositories, special files such as sockets and devices, and other filesystems. A path that a call names is recorded even when `.gitignore` ignores it. Records never hold `.git`, `.ssh`, `.workcell`, `.env`, `.npmrc`, `.pypirc`, or `.netrc` at the top of the session directory. A change to anything left out is not recorded, and a revert leaves it alone.

Each whole-directory record walks the tree twice, before and after its call, and reads again only the files that changed.

| Setting | Default | Effect |
| --- | --- | --- |
| `storage.snapshots.enabled` | `true` | `false` turns change recording off |
| `storage.snapshots.max_bytes_mb` | `512` | The most file data one record may cover, and the size each workspace store is trimmed to |
| `storage.snapshots.max_files` | `50000` | The most files one record may cover |
| `storage.snapshots.max_file_bytes_mb` | `100` | Larger files are not stored |

A record that would cover more is refused, and its call runs without a record. Every covered file counts, changed or not. In a session directory over these limits, only file tools and shell lines with literal paths are recorded, and a named directory over them, such as the target of `rm -r`, is refused too. A file over `max_file_bytes_mb` is not stored. When a call changes one, a revert across that call stops with an `unrecorded` conflict.

A value above the default is lowered to it. Zero is rejected when the configuration loads.

Records keep only the executable bit of a file, as Git does. A reverted file keeps its other permission bits, and a recreated file gets default permissions from your umask. Each file is replaced atomically, but a revert of several files is not atomic as a whole.
