---
title: "Projects"
description: "How folders bind to projects across machines and how a hub matches projects from its nodes."
---

A project identifies the same code across machines. Its ID, such as `prj_01kc…`, stays the same across moves, fresh clones, and different paths on linked nodes. The ID determines which [memory collections](/docs/memory/) the project sees.

Binding a folder to a project leaves its [local state](/docs/memory/#notes-and-the-journal) and files in place.

## How a folder binds

Caudra matches the git remotes and root commits of a repository you own against known projects, unless a [project marker](#the-project-marker) names one. It binds the folder to a clear match, suggests projects when the match is unclear, and creates a project when nothing matches.

```mermaid
flowchart TD
  A{Projects matching remotes?} -->|One| B{Root commits differ?}
  B -->|Yes| C[Suggest projects]
  B -->|No or unknown| D[Bind to match]
  A -->|Several| C
  A -->|None| E{Matching root commits?}
  E -->|Yes| C
  E -->|No| F[Create project and bind]
```

Caudra checks the folder when its first session starts, when it becomes a git repository, and once a day.

| Evidence | What counts |
| --- | --- |
| Remotes | Every nonlocal fetch URL after `url.<base>.insteadOf` rewrites. Credentials do not count. `ssh`, `https`, and `git@host:` forms match. With several matches, the tracked remote's project comes first. |
| Root commits | Roots reachable from `HEAD`. A shallow clone has unknown roots. Forks share roots, so roots alone only suggest a project. A fork can bind through `upstream` if the original is the only remote match. |
| Plain folder without a marker | The folder name and package names in `Cargo.toml`, `package.json`, `pyproject.toml`, and `go.mod` yield suggestions only. Bind the folder yourself. |
| Ownership | A repository another user owns never binds automatically or creates a project. |

A submodule has its own project. A linked worktree shares its main checkout's binding.

Set [`auto_bind = false`](/docs/configuration/#projects) under `[projects]` in the global `caudra.toml` to turn matches into suggestions. The repository's `.caudra/caudra.toml` cannot set it.

Until bound, a folder sees only what applies everywhere.

### Make a folder a project

A git repository becomes a project when a session starts in it, unless Caudra only [suggests projects](#how-a-folder-binds) for it. For every other folder, you decide:

1. Start a session in the folder.
2. Open `Settings` > `Projects` in the web UI. The folder is listed under `Needs review`, or under `Kept separate` if you unbound it.
3. In its `⋯` menu, choose `Split off` to give the folder a project of its own, or `Bind to` to add it to a project you have, as `caudra project bind` does.

## Bound by you, bound by evidence

A binding records who chose the project. Only a choice you make confirms it and grants access to sensitive memory collections. A clone can carry any remote or marker.

| Binding | Source | Confirmed |
| --- | --- | --- |
| `auto` | Matching evidence | No |
| `marker` | [Project marker](#the-project-marker) | No |
| `operator` | `caudra project bind` or your choice on the `Projects` page | Yes |

Caudra never switches a bound folder to another project on its own.

- If root commits stop matching after a history rewrite, the binding stays in effect. `Projects` flags it as `stale` for review.
- `caudra project unbind` refuses all projects until you run `caudra project bind`. Agents of every space can then open the folder. Its notes and board cards belong to `General`, or to the project of a folder around it that you bound. Where a space allows [file changes only in projects](/docs/spaces/limits/#allow-file-changes-only-in-projects), its agents only read in the folder.
- A missing folder becomes `absent`, and keeps its project when it returns. Caudra forgets it after 90 days if all your projects belong to `General`.

## The space of a project

Every project belongs to one [space](/docs/spaces/), which decides what the sessions of the project may use and spend. A session that you start in a space the project is shared with follows the limits of that space instead.

A project that Caudra creates for a new folder belongs to the space of the session that opened the folder first, except in these cases:

- Inside a project folder that you bound, it joins the space of that project.
- A folder that already has notes, board cards or private [graphs](/docs/code/#graphs) in `General` stays there.
- A project that you make with `Split off` on the `Projects` page stays in the space that had the folder. If the folder belonged to no project and neither case above applies, the project goes to the space of the session that worked there last. On a linked machine it goes to `General` instead, so move it from there.

`caudra space move project <project> <space>` moves a project with its sessions, boards and notes, and with the [memory collections](/docs/memory/global/#collections-and-spaces) that show only in it.

Moving a project also [confirms](#bound-by-you-bound-by-evidence) the folders that Caudra matched to it, except a folder that holds a folder of another space. Undoing the move takes this back. Folders on linked machines stay confirmed.

Caudra asks once before it starts a session in a folder whose binding is not [confirmed](#bound-by-you-bound-by-evidence), if its project belongs to a space other than `General` or if you picked a space that may not use the project:

| Answer in the terminal | Button in the web UI | What happens |
| --- | --- | --- |
| `y` | `Yes, use Acme` | Caudra confirms the binding, as `caudra project bind` does, and the session works in the space of the project. |
| `n` | `No, use General`, or another space | Caudra unbinds the folder, as `caudra project unbind` does. The session works in the space you picked. If you picked none, it works in the space of a folder around it that you bound, or else in `General`. |

- If you named a space with `--space` that may not use the project, `y` confirms the folder but starts no session. Start again without `--space`.
- `Cancel` in the web UI starts no session and leaves the folder as it is. Your prompt stays in the message box.
- A session that you start in a space that may use the project opens without the question. Pick the space with `--space`, or [in the web UI](/docs/spaces/#in-the-web-ui).
- Where Caudra cannot ask, such as in a headless run, a new terminal tab, an incognito chat in the web UI or the Android app, you get an error that names the project and its space.
- `caudra project merge` refuses two projects of different spaces. Move one of them first.

## The project marker

`caudra project bind <project> --marker` also writes `.caudra/project.toml` into the folder:

```toml
id = "prj_01kc…"
```

Caudra writes the marker only on request. Commit it for other checkouts or sync it with a plain folder to share the project ID across machines.

- Sessions in subfolders of a marked plain folder use its project.
- The marker binds only when [`auto_bind`](#how-a-folder-binds) is on, you own the folder, and the project's root commits do not contradict the folder's. Otherwise Caudra only suggests the project. A marker binding is never confirmed.
- On a node that a [hub](#hubs-and-nodes) manages, a project that the node first meets in a marker belongs to the space it has on the hub. If the hub does not know the project, it belongs to `General` until you move it. In a checkout inside a folder that you bound to a project of another space, Caudra then only suggests the project.
- If a project that you deleted comes back through a marker or from a node, it belongs to the space it had before.
- Caudra ignores a marker that does not hold exactly one `id`, with a warning.
- `--marker` refuses to replace a marker that names another project. Add `--force` to replace it.

## Hubs and nodes

An unlinked machine assigns its own project IDs. Each node still identifies folders offline. On linking, the [hub](/docs/serve/) combines the node's list with the shared list for its managed nodes.

| Node project | Result on the hub |
| --- | --- |
| One remote match in the same space, compatible or unknown roots, and a repository you own | The node's ID becomes an alias for the hub project. Existing references still work. |
| No match | The project joins under its original ID. |
| Multiple matches, a match in another space, or a matching repository you do not own | The project joins separately. Review the suggested merge on `Projects`. |

A match in another space still counts if the hub never had the node's project, the node has it in `General`, and both repositories hold the same root commit. When a folder joins a project of another space this way or through a marker, its notes and board cards go along. Its earlier sessions stay in `General`, and Caudra [asks you](#the-space-of-a-project) before it starts the next one there.

The node sends project names, remotes, root commits, folder bindings, and full paths. `Projects` shows those paths. The hub returns only the projects and aliases the node needs, never another node's evidence. A node with spaces of its own tells its hub only about the projects in `General`. Once it takes the hub's spaces, the hub hears about the others at once.

## The command line

[`caudra project`](/docs/cli/subcommands/#caudra-project) and `caudra project show` report the current folder's project, binding source, and confirmation status. Use `--path <dir>` for another folder or `--json` for JSON.

```bash
caudra project
caudra project list
caudra project bind api
caudra project bind prj_01kc… --marker
caudra project unbind
caudra project rename "Billing API" --description "Payments and invoices"
caudra project merge prj_01kd… prj_01kc… --yes
```

In a subfolder of a repository, `bind` and `unbind` decide for the whole repository.
