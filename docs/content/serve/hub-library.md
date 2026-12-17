---
title: "Hub library"
description: "Skills, system prompt profiles, and custom commands that Caudra Serve keeps for its nodes."
---

`Skills & prompts` at `/hub/library` lists [skills](/docs/skills/), [system prompt profiles](/docs/system-prompts/), and [custom commands](/docs/commands/#custom-commands) for the hub and its [managed nodes](/docs/serve/nodes/#manage-a-node). Each entry shows its source and holders by kind. Holder status is `Current`, `Pending`, `Failed` with a reason, `Offline`, or `Withheld`.

The library holds up to 1024 entries, one per kind and name. `New` uses the [node editor and limits](/docs/serve/node-settings/#node-skills-and-prompts). You can also [import or upload](#import-and-upload) entries and [change several at once](#bulk-actions).

| Source | Where edits apply | `All managed nodes` default in the web UI |
| --- | --- | --- |
| `Library` | `Edit` updates every holder. `Delete` names holders before removing their copies. | On for new entries, imports, and uploads |
| `Hub's own` | Personal entries appear without import, as `This node's own` under `Nodes`. `Edit` changes the hub file. `Delete` names holders and deletes the file and their copies. Renames keep assignments. | Off, so the entry reaches no node until you assign it or turn the switch on |

After this version saves the library, an older Caudra on the hub cannot read it.

## Assign library entries

[Manage nodes…](/docs/serve/hub/#managing-nodes-in-bulk) on an entry chooses its holders. `All managed nodes` on an entry sends it to every node the hub manages and to each node that links later. With the switch off, the entry goes only to the nodes you assigned.

- With the switch on, `Manage nodes…` shows managed nodes checked and locked. `Through All managed nodes:` lists recipients. A switch or assignment that would exceed 1024 hub entries on any node fails.
- The switch never covers the hub. Check `This hub` to give an entry to the hub, which covers all Caudra processes sharing the server's state directory. Personal entries omit that row because the hub already uses them.
- If a holder has a local entry of the same kind and name, the results flag it. The local entry keeps its name and the [hub copy loads](/docs/skills/#hub-library) as `hub:<name>`.

### Changes to the hub's own entries

Edits to the hub's personal files, including TUI edits, reach all holders. A save while the hub runs keeps assignments even if the editor replaces the file.

- If an entry was deleted, or replaced by another file or folder of the same name, while the hub was not running, the hub withdraws it at start and turns off `All managed nodes`. Assign it again. An unreadable directory listing leaves assignments intact.
- `Withheld` means no node receives the entry until you fix the listed problem: a symbolic link in or at the entry, a size or file limit, a load failure, or a name conflict.
- For a matching library entry of the same kind, the library copy continues to reach its holders, and the hub's own entry waits until you rename one of them. Skills and commands cannot share a name because sessions would offer the skill instead. `Show the other entry` opens the conflicting entry.

### Copies on managed nodes

A node keeps library copies under `hub-managed/` in its state directory. The next sync replaces local edits with the hub version.

| Event | Effect |
| --- | --- |
| Link drops | Copies stay on the node. |
| Management transfers or ends, including removal or revocation | The node empties `hub-managed/`. `caudra link manage --none` does so even without a running node process. |
| Node runs an older build than this version | The hub refuses sync. Update the node to receive changes. |

Even on Windows, the hub library preserves the executable bit for Unix nodes. Windows copies and personal entries in Windows config directories have no executable bit.

## Import and upload

`Import from nodes…` copies local entries into the hub library and leaves originals on the nodes. `Add all to hub library…` on a [node's tab](/docs/serve/node-settings/#node-skills-and-prompts) preselects that node and all its own entries.

1. In `Nodes`, choose source nodes. Offline or incompatible nodes that cannot list entries show why selection is unavailable.
2. In `Entries`, search one table grouped by node and kind. Check entries, a whole node, or one kind on a node. `In the library` marks names already in use.
3. In `Clashes`, resolve names shared with library entries, personal hub entries, or other selections. Choose `Skip`, `Replace`, or `Rename` individually or use `For every clash`. Replacement requires the same kind and preserves holders and `All managed nodes`. Rename suggests adding the node label and updates a front matter `name` matching the old name.
4. In `Options`, `All managed nodes` starts on. `Also assign to` adds explicit assignments for each import, including `This hub` if checked.
5. `Results` stays open until all entries finish. Each shows `Added`, `Replaced`, `Skipped`, or `Failed` with the reason, then assignment outcomes.

### Upload files

`Upload…` previews files, a folder, or a `.zip` you choose or drop before saving anything. The library page saves to the hub. On a node, `Save to` offers the node's own entries or the hub library. For skill scripts, `.zip` preserves the executable bit and folder uploads lose it.

| Upload | Kind |
| --- | --- |
| Folder containing `SKILL.md` | Skill |
| `.md` under `system-prompts/` | Profile |
| `.md` under `commands/` | Command |
| Other `.md` | `Kind guessed` with the reason. Front matter with `layout`, `tools`, `subagent_model`, or `subagent_thinking` means profile. Otherwise `argument-hint` or `$ARGUMENTS` indicates a command. Command is also the fallback. |

Review lists skipped files and reasons. The hub skips hidden files and directories except tool directories such as `.claude` and `.agents`. It also skips macOS and Windows extras such as `__MACOSX` and `.DS_Store`.

- Exclude or rename entries, switch a single file between profile and command, or choose `Replace it` for an existing name.
- Hub saves offer `All managed nodes` on by default and `Assign to`. Results match the [import wizard](#import-and-upload).

The hub rejects the whole upload for any of these violations:

| Check | Limit |
| --- | --- |
| Unpacked contents | 1024 files, 64 MiB total, 8 MiB per file |
| Paths | 4096 bytes and 64 folders deep. No absolute paths or `..` escaping the upload. |
| Files | No symbolic links or encrypted files |

### Upload API

`POST /api/library/unpack` previews an upload without saving it. Send up to 72 MiB as `application/zip` or `{"files": [{"path", "content"}]}` with base64 content.

The response is `{"entries": [{"kind", "name", "source", "files", "guess", "reason", "problems"}], "skipped": [{"path", "reason"}]}`. `guess` is `certain` or `guessed`. Save entries through the [library](#hub-library-api) or [node](/docs/serve/node-settings/#node-library-api) routes.

| Status | `kind` | Cause |
| --- | --- | --- |
| `413` | `"too_large"` | Upload exceeds file count or size limits. |
| `422` | `"invalid_archive"` | Unreadable upload, unsafe or overlong path, symbolic link, or encrypted file. |
| `429` | `"busy"` | Two uploads are already unpacking. Retry the request. |

## Bulk actions

Select library entries individually or use the checkbox beside a kind to select all of that kind. The bottom bar counts selections and offers these actions:

| Action | Effect |
| --- | --- |
| `Assign…` | Gives each entry to selected nodes. `This hub` appears when a `Library` entry is selected. |
| `Unassign…` | Removes each entry from selected nodes. |
| `All nodes on`, `All nodes off` | Changes `All managed nodes` immediately without confirmation. |
| `Delete…` | Lists what each holder loses and marks personal hub files for deletion. |

Results show `Done` or `Failed` with a reason per entry and assignment outcomes per node. If the library changed since the page loaded, the page rereads it without saving.

### Bulk library API

`POST /api/hub-library/bulk` takes `{"action", "ids", "holders", "revisions"}` with the library's `ETag` in `If-Match`. A changed library returns `412` with `kind: "stale_revision"` and saves nothing.

| Field | Rules |
| --- | --- |
| `action` | `assign`, `unassign`, `all_nodes_on`, `all_nodes_off`, or `delete` |
| `ids` | 1 to 1024 entries |
| `holders` | Node IDs or `self`, only for `assign` and `unassign`. Entry count times holder count cannot exceed 16384. |
| `revisions` | Maps IDs to read revisions. Delete requires every ID's revision. Other actions reject only the stale IDs with `kind: "stale_revision"`. |

The response is `{"results": [{"id", "ok", "kind", "error", "holders", "withdrawn", "file_deleted"}], "same_name_on_node", "library_revision"}`. `holders` lists `{"holder", "outcome", "code"}` for assignments and removals. For deletes, `withdrawn` lists former holders and `file_deleted` is `true` for a deleted personal hub file.

## Hub library API

`GET /api/hub-library` returns `{"revision", "entries": [{"id", "kind", "name", "description", "revision", "source", "all_nodes", "problem", "holders": [{"holder", "status", "error", "via"}]}]}`. The library revision in `ETag` changes with entries, including personal files, and assignments.

| Field | Values |
| --- | --- |
| `kind`, `source` | `skill`, `profile`, or `command`. Source is `library` or `own`. Personal IDs use `own:<kind>:<name>`. |
| `problem` | Withheld entries give `{"kind", "message", "id"}`. `kind` is `symlink`, `too_large`, `invalid`, `name_clash`, or `skill_command_clash`. `id` identifies the conflicting entry. |
| `holders` | `holder` is a node ID or `self` for the hub. `status` includes `withheld`. `via` is `assigned` or `all_nodes`. |

Create, replace, import, and switch requests return the entry with the new `library_revision`. A front matter `name` must match the entry name.

| Route under `/api/hub-library` | Request or result |
| --- | --- |
| `GET /entries/<id>` | Adds `files` to the entry. |
| `POST /entries` | Takes `{"kind", "name", "files", "all_nodes"}` with `If-None-Match: *`. Unlike the web UI, the API defaults `all_nodes` to `false` for creates and imports. |
| `PUT /entries/<id>` | Replaces or renames at the entry's read revision in `If-Match`. |
| `DELETE /entries/<id>` | Takes the entry revision in `If-Match`. Returns `{"withdrawn": [...], "library_revision"}` with former holders. |
| `PUT /entries/<id>/all-nodes` | Takes `{"on"}` with the library's `ETag` in `If-Match`. |
| `POST /import` | Takes `{"node", "kind", "name", "rename", "all_nodes", "into"}`. `rename` updates a matching front matter name. For replacement, send `into` as `{"id", "revision"}` without `all_nodes`. The target keeps its ID, holders, and switch. |

[Assignments](/docs/serve/hub/#bulk-assignment-api) use `/api/hub-assignments` with `{"kind": "skill", "id"}` or kind `"profile"` or `"command"`. The response lists node entries in `library` and hub entries in `hub_library`. After changes, `same_name_on_node` identifies assigned entries and holders with local entries of the same kind and name.

| Condition | Result |
| --- | --- |
| Name taken within the kind | `409` with `kind: "name_conflict"` |
| Skill and command share a name | `409` with `kind: "skill_command_clash"` |
| Node would exceed 1024 entries | Switch returns `409` with `kind: "too_many_entries"`. Assignment returns `refused` with `code: "too_many_entries"`. |
| Personal hub entry assigned to `self` | `refused` with `code: "own_entry"` |
