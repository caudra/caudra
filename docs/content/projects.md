---
title: "Projects"
description: "How Caudra knows that folders on different machines hold the same code, how folders bind to a project, and how a hub merges what its nodes know."
---

A project is the same code on every machine. Each project has an id such as `prj_01kc…` that stays the same when the folder moves, when you clone the repository again, or when the code lives on a linked node at another path. Things that belong to a project across machines, such as which [memory](/docs/memory/) collections it sees, key on this id.

Each folder still keeps its own state under the state directory, keyed by its path, as [Memory](/docs/memory/#notes-and-the-journal) describes. Binding a folder to a project changes none of that and moves no files.

## How a folder binds

Caudra looks at a folder when the first session starts in it, and again once a day. It collects evidence:

- the fetch URL of every git remote, with `url.<base>.insteadOf` rewrites applied, credentials removed, and `ssh`, `https`, and `git@host:` forms written the same way. A remote on the local disk counts for nothing.
- the root commits of the history `HEAD` reaches. A shallow clone has no known roots, which counts as unknown rather than as different.
- the folder name, and the package names in `Cargo.toml`, `package.json`, `pyproject.toml`, and `go.mod`
- whether you own the repository or folder

Then it decides:

| Evidence | Result |
|---|---|
| A remote matches exactly one project, and the root commits match or are unknown | The folder binds to that project |
| Remotes match several projects | Suggested only, the project of the remote the checked-out branch tracks first |
| A remote matches but the root commits differ | Suggested only |
| Only the root commits match | Suggested only. A fork shares the root commits of its original |
| Nothing matches, in a git repository you own | Caudra creates a project and binds the folder to it |
| A plain folder without a [marker](#the-project-marker) | Never bound by evidence. Caudra suggests projects with the same name or package, and you bind it |

A fork binds to its original when one of its remotes, such as `upstream`, points at the original. A git submodule is a project of its own. A linked worktree uses the binding of its main checkout.

With [`auto_bind = false`](/docs/configuration/#projects) under `[projects]` in the global `caudra.toml`, a match that would bind is only suggested. A repository's own `.caudra/caudra.toml` cannot set it. A repository another user owns never binds on its own and never creates a project.

A suggested or unbound folder has no project, so it sees only what applies everywhere until you bind it.

## Bound by you, bound by evidence

A binding records who decided it:

- `auto`: the evidence bound the folder.
- `marker`: a [project marker](#the-project-marker) bound it.
- `operator`: you bound it with `caudra project bind` or on the Projects page.

Only an operator binding counts as confirmed. Some things, such as memory collections marked sensitive, reach a folder only through a confirmed binding, because a cloned repository can carry any remote and any marker.

Caudra never moves a bound folder to another project on its own. When the root commits of a bound folder stop matching its project, as after a history rewrite, the binding turns `stale`. A stale binding still applies, and the Projects page flags it for you to check.

When you unbind a folder, Caudra refuses every project for it, and no evidence binds it again. `caudra project bind` undoes that.

A folder that no longer exists turns `absent`. Caudra forgets an absent folder after 90 days. A folder that comes back keeps its project.

## The project marker

`caudra project bind <project> --marker` also writes `.caudra/project.toml` into the folder:

```toml
id = "prj_01kc…"
```

Commit the marker to bind every checkout of the folder to the project, including plain folders without git and folders a file sync tool copies between machines. A copy of the folder holds the same id, so it binds to the same project. A session in a subfolder of a marked plain folder belongs to the marked folder's project. Caudra writes the marker only when you ask, and a binding that comes from a marker is not confirmed. A marker that does not hold exactly one `id` is ignored with a warning.

## Hubs and nodes

A machine that is not linked keeps its own list of projects and makes the ids itself. A [hub](/docs/serve/) keeps one list for the nodes it manages. Each node keeps resolving its folders on its own, offline too, and the two lists merge when the node links:

- When a project the node made matches exactly one project on the hub by remote and root commits, the node's id becomes another name for the hub's project. Everything that names the old id keeps working.
- A project that matches nothing joins the hub's list under the id the node gave it.
- A project that matches several, or comes from a repository the user does not own, joins the hub's list too, and the Projects page suggests the merge for you to decide.

A node tells its hub the remotes, root commits, and names of its projects, and which of its folders are bound to which project. It sends each folder's full path, which the hub's Projects page shows. The hub sends a node only the projects and aliases it needs, never another node's evidence.

## The command line

```bash
caudra project
caudra project list
caudra project bind api
caudra project bind prj_01kc… --marker
caudra project unbind
caudra project rename "Billing API" --description "Payments and invoices"
caudra project merge prj_01kd… prj_01kc… --yes
```

`caudra project` and `caudra project show` resolve the current folder and print its project, how it was bound, and whether that is confirmed. `--path <dir>` resolves another folder, and `--json` prints JSON. See [`caudra project`](/docs/cli/subcommands/#caudra-project).
