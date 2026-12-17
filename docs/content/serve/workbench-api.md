---
title: "Workbench API"
description: "Caudra Serve routes for editing files, working with Git, searching a checkout, and reviewing graphs."
---

## Worktree routes

[Authenticated clients](/docs/serve/api/#answers-and-authentication) can browse and edit a checkout through `/api/n/self/worktrees/<id>/`. The web UI uses these routes for `Files` and `Changes`.

- The main checkout uses its listed worktree ID too.
- A project outside Git uses its project ID, where the `git/` routes answer `422 Unprocessable Entity`.
- Mutations change the files on the server directly, without an agent permission prompt.

### Read and write files

These routes, relative to `/api/n/self/worktrees/<id>/`, read and change files:

| Route | What it does |
|---|---|
| `GET tree?path=` | Lists one directory, with each entry's last change as `modified_ms` in UTC milliseconds and `ignored` set on entries that Git ignores. Symlinks are marked with their target kind |
| `GET read?path=` | Returns file bytes, with ETags and one byte range. The `x-caudra-content-hash` header holds the SHA-256 hash for a later save |
| `GET quick-open?q=` | Ranks file paths |
| `POST write` | Takes `path`, UTF-8 `contents`, and `expected_hash`. A stale hash gets `412` without changing the file. Binary files cannot be edited as text |
| `PUT write-bytes?path=&expected_hash=` | Writes the request body as the file's bytes and answers with the new `{"hash"}`. With `expected_hash`, it replaces an existing file and answers `200`, or `404` when the file is missing. Without it, it creates the file and any missing folders and answers `201`, or `409` when something is already at `path`. A stale hash, or a file that changes during the write, gets `412` and leaves the file as it was |
| `POST create` | Creates entries |
| `POST rename` | Moves entries without replacing an existing entry |
| `POST delete` | Removes files, or directories with everything in them. It never follows a symlink inside a directory it removes |

Reads and writes take files up to 8 MiB, or 16 MiB for an `.excalidraw` drawing. PDFs, audio, and video of any size stream from [`preview`](/docs/serve/media-api/#stream-a-worktree-file-at-one-version) instead.

### Paths, links, and ignored files

Paths stay inside the checkout:

- Absolute paths, `..`, and `.git` entries are refused.
- Reads and writes follow links only to targets inside the checkout. Rename and delete affect the link itself.
- Dangling links and targets outside the checkout cannot be read or written.

Ignored files are listed and usable, with these limits:

- Listings include ignored entries, and reads, writes, deletes, downloads, and media tickets work on ignored files.
- The watch reports ignored files only in folders it already watches, and it never watches an ignored folder.
- Search and quick open skip ignored files unless `include_ignored` is true.
- Code intelligence refuses ignored files.

### Caudra's own folders

`GET caudra` lists Caudra's own folders for a listed worktree as `{"mounts": [{"kind": "config", "id": "caudra.config", "root": "…"}, …]}`, in the order `config`, `plans`, `memories`, `scratch`. It creates a missing plans, memories, or scratch folder, readable only by you.

- Each `id` works in place of a worktree ID with every workbench endpoint, the watch socket included: `caudra.config`, and `caudra.plans.<id>`, `caudra.memories.<id>`, and `caudra.scratch.<id>` for worktree `<id>`.
- The `git/` endpoints do not apply.
- A node whose link limits leave out `terminal` omits `config` and answers `403` for `caudra.config`.

### Requests that overlap

Workbench reads can run together, but a write waits up to 5 seconds for overlapping reads and writes.

- A request gets `409` when that wait expires or a removal claims an overlapping worktree. It does not resume after the removal ends.
- Reads wait up to 5 seconds for a pending or active writer, even in other tabs.
- Open search and watch sockets never block saves. Their results are observations rather than a snapshot of the whole checkout.

### Git routes

The routes under `git/` read and change the repository:

| Route | What it takes and returns |
|---|---|
| `GET git/status` | Staged, unstaged, and untracked paths. A renamed path carries the path it left as `from` |
| `GET git/graph` | A page of commits. Takes `offset`, `limit` up to 200 commits, and a `source` of `auto`, `local`, `tracked`, `all`, or `ref` with a `ref`. `local` follows local branches, `tracked` adds their upstreams, and `all` takes `hide_remotes`, a JSON array of remotes whose branches it leaves out. A commit has `remote_only` when only remote branches reach it. `origins` maps a commit ID to the `session` that made it with that session's `title` and `cwd` |
| `GET git/origins?commits=` | The same `origins` for up to 200 commit IDs, separated by commas |
| `GET git/refs` | The refs, `branch_states`, and `fetched_at`. `branch_states` has the `default` branch and, for each branch, its `upstream` with ahead and behind counts and its `base` state against the default branch. `fetched_at` is the time of the last fetch in Unix seconds |
| `GET git/stashes` | The stashes |
| `GET git/commit?id=` | A commit's detail: its files and refs, its page on the code host as `web_url`, `boundary` when it sits at the edge of a shallow clone, and `origin` as in `origins` |
| `GET git/range?base=&head=` | Repository state for a range |
| `GET git/diff` | A diff, as [Diffs, blobs, hunks, and conflicts](#diffs-blobs-hunks-and-conflicts) describes |
| `POST git/stage`, `unstage`, `discard` | Take a `paths` array |
| `POST git/commit` | Takes a `message`, and `all` to commit every tracked change. Runs git with its hooks and signing settings. A hook failure gets `422` with the command output |
| `POST git/push` | Pushes to the configured upstream. `force` pushes with `--force-with-lease` |
| `POST git/pull` | Allows only fast-forward updates unless `rebase` is set |
| `POST git/fetch` | Takes a `remote`, or `all` to fetch every remote with `--prune`, and `deepen` with a commit count, or `unshallow`, to fetch more of a shallow clone's history |
| `POST git/switch` | Takes a `branch`, and `fast_forward` to move the local branch up to that remote branch first |
| `POST git/remote-branch/delete` | Takes a remote branch `name` and deletes it on its remote |
| `POST git/branch` | Takes a `name` and an optional `from` |
| `POST git/branch/delete`, `git/tag/delete` | Take a `name`. A branch with unmerged commits gets `409` unless `force` is set |

### Diffs, blobs, hunks, and conflicts

`GET git/diff` takes a `path` and a `target` of `working`, `staged`, `commit`, or `range`. A commit needs `revision`. A range needs `base`, and its `revision` defaults to `HEAD`. Diffs answer with an `ETag` and honor `If-None-Match`.

| Diff | Fields |
|---|---|
| Text | `structure`, the engine's result: its `engine`, `stat`, `moves`, and `hunks` of rows and spans, and the `old_hash` and `new_hash` of the two sides. Line numbers start at 1, and spans count UTF-16 code units within a line |
| Binary | `sides`: each side's `size`, the `kind` its bytes sniff as, and its `hash`, `null` for a side without the file. `first_difference` is the first byte offset where the sides differ |

| Route | What it takes and returns |
|---|---|
| `GET git/blob` | The same fields as `diff` and a `side` of `old` or `new`. Returns that side's bytes with an `ETag` and `Range` support. Images, PDFs, audio, and video keep their type, and anything else is `application/octet-stream`. A side without the file gets `404` |
| `POST git/diff/preview` | The same fields as `diff` and a draft `text`. Returns the `structure` of the draft against the old side. Answers `429` when one worktree asks too often |
| `POST git/hunk` | `path`, `from`, a `target` of `working` or `staged`, an `action` of `stage`, `unstage`, or `revert`, the hunk's `before` and `after` line ranges as `[start, length]`, and the `old_hash` and `new_hash` of the structure it came from. A hash that no longer matches gets `409` |
| `GET git/conflict?path=` | The conflict's `kind`, the `labels` of each side, the `base`, `current`, and `incoming` texts, the file on disk as `result` with its `result_hash`, the `stage_ids`, the merge `regions`, and `auto_result`, which merges every change that does not conflict |
| `POST git/resolve` | `path`, either `contents` or a `choice` of `current`, `incoming`, or `delete`, the `expected` `stage_ids` and `result_hash`, and `stage`. A conflict that changed after it was read gets `409` |

### Search and watch sockets

Search and file changes use ticketed WebSockets. `POST search/ticket` or `POST watch/ticket` returns a one-use ticket for that worktree and stream. The matching `GET search/connect` or `GET watch/connect` takes the `caudra.workbench` and `caudra.ticket.<ticket>` subprotocols.

A watch client works in this order:

1. Wait for `ready` before reading the initial state.
2. Reload the affected paths after each `changes` batch.
3. Read again after a reconnect, and after a batch with `resync=true`.

A search request carries `op: "search"`, a numeric `id`, and `query`, with these optional fields:

| Field | Value |
|---|---|
| `regex`, `case_sensitive`, `whole_word` | Match options |
| `include`, `exclude` | Comma-separated globs |
| `include_ignored` | Search ignored files too |

`op: "cancel"` cancels the matching `id`. Results end with `done`, which reports cancellation or truncation.

### Replace across files

Project-wide replacement is available through the API only. Both replacement endpoints take `query`, `replacement`, and the optional [search fields](#search-and-watch-sockets). Omit `op` and `id`.

- Queries cannot be empty. Each query, filter, and replacement holds at most 4096 UTF-8 bytes and no NUL byte.
- Literal replacements keep dollar signs unchanged. Regex replacements accept `$1`, `${1}`, `$name`, and `${name}` capture references, with `$$` for a literal dollar sign.
- Matching is line-based, as in search.

| Endpoint | Response |
|---|---|
| `POST replace/preview` | `files` with each file's `path`, current SHA-256 `hash`, and `matches`. Each match has a one-based `line`, a one-based Unicode-character `column`, and the matched `before` text and replacement `after` text. `limit` is 1000 matches, `byte_limit` is 1048576 bytes of before and after text, and `truncated` says a limit omitted matches |
| `POST replace/apply` | Takes an additional `files` array of 1 to 1000 distinct `{path, expected_hash}` objects. Returns a `files` array with each `path` and `status`. `replaced` includes its new `hash` and replacement `count`. `stale` means the hash or contents changed and nothing was written to that file. `skipped` includes a `reason`. `failed` includes an `error` for a write that failed or could not be confirmed |

Apply changes every match in each selected file, including matches omitted from a truncated preview. These rules apply:

- Apply does not accept individual match selections. Files absent from the request stay unchanged.
- Apply writes each file whole or not at all, and a stale file does not stop other files from changing.
- Read the per-file results before you retry, and reload a file whose write could not be confirmed.
- Replacement uses search's ignore rules, confinement, and 2 MiB input file limit. Output must fit the 8 MiB write limit.
- Preview omits files it cannot read as UTF-8 text. Apply reports `skipped` with `binary`, `too_large`, `vanished`, `ignored`, `excluded`, `no_matches`, or `unavailable`.

| Status | When |
|---|---|
| `200` | A valid apply request, even when some files are stale or skipped |
| `400` | Invalid queries, globs, or hashes, or duplicate targets |
| `403` | A target path outside the checkout, before any file is written |
| `404` | A missing worktree |
| `409` | The wait rules of [Requests that overlap](#requests-that-overlap) |

### Graph files

Graph tabs read `.cgraph` files through `graph/`:

| Route | What it takes and returns |
|---|---|
| `GET graph/revisions?path=` | The commits that changed the file, 50 at a time and at most 100 with `limit`, the SHA-256 of the working tree's file, and the `offset` of the `next` page |
| `POST graph/outline`, `rows`, `search`, `focus`, `routes`, `records`, `facts`, `evidence`, `batches`, `attachment`, `queue` | The file's `path` and an optional `revision`, then the read's own fields, such as a `view` of `valid_at`, `known_at`, and `include_proposed` |
| `POST graph/diff` | `path` with an `old` and a `new` revision, the working tree when left out |
| `POST graph/review` | `path`, the `base` SHA-256 the reviewer saw, and `decisions`. Records them as `user` |

| Status | When |
|---|---|
| `404` | A revision without the file |
| `409` | A review against a file that changed since `base` |
| `413` | A graph past the engine's size, time, or memory limits |
| `415` | A path that does not end in `.cgraph` |
| `503` | A busy engine |
