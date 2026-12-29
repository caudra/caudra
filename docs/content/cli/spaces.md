---
title: "Spaces from the shell"
description: "Create spaces, set their limits, and move or share what they hold from scripts."
---

## caudra space

`caudra space` creates and changes [spaces](/docs/spaces/) and prints what they hold and what is limited there.

```bash
caudra space new Acme --budget 20/day
caudra space new Release --in Acme --limits release.toml
caudra space move project acme-api Acme
caudra space share memory house-style Acme
caudra space show Release
```

| Command | Action |
|---|---|
| `list` | Print the spaces, each below the one it is in. `caudra space` alone does the same |
| `show <SPACE>` | Print the limits of a space and where each comes from, what the space spent, whether it is paused, and what belongs to it |
| `new <NAME>` | Create a space |
| `set <SPACE>` | Change a space. `--name` renames it |
| `allow <SPACE> <PART> [<ITEM>]` | [Allow something the space blocks](#allow-what-a-space-blocks) |
| `block <SPACE> <PART> <ITEM>` | [Block something in the space](#block-something-in-a-space) |
| `move <KIND> <ITEM> <SPACE>` | Give something to another space. A project takes along its sessions and the [memory collections](/docs/memory/global/#collections-and-spaces) that show only in it. An agent that has had a conversation moves only with its project. Spaces that an item is shared with keep their access, except to a secret |
| `share <KIND> <ITEM> <SPACE>` | [Let another space use something](/docs/spaces/#share-something-with-another-space), or only read it |
| `pause <SPACE>`, `resume <SPACE>` | Stop the work in a space and in every space inside it, then let agents work there again |
| `delete <SPACE> --into <SPACE>` | Delete a space and give everything it held to another one. Asks first unless you add `--yes` |
| `history [<SPACE>]` | Print the last 50 changes to one space, or to all of them, newest first |
| `export`, `import <FILE>` | [Copy spaces](#copy-spaces-with-a-file) to another setup |

- Name a space by its ID, by its path such as `Acme/Release`, or by its name. If a top-level space has the name, Caudra takes that one. If several spaces inside others have it, Caudra prints their paths and changes nothing.
- The baseline of all spaces is called `All spaces`.
- `<KIND>` is `project`, `memory`, `computer`, `browser_profile`, `agent`, `topic`, `app` or `secret`. `<ITEM>` is its name as `caudra space show` prints it, or its ID from `caudra space show <SPACE> --json`. Outside `General`, the name of a topic or a secret starts with its space, such as `Acme/GH_TOKEN`.
- The name of a space has 1 to 64 characters and no `/`.
- Only you can run these commands. They are refused in the shell of an agent.
- On a machine that a hub manages, the commands that change a space, or that move or share a project, memory or a computer, are refused. Run them on the hub.

| Flag | Description |
|---|---|
| `--in <SPACE>` | With `new` and `set`, put the space inside this one. `--in "All spaces"` takes it back out |
| `--mode <ask\|auto\|yolo\|none>` | With `new` and `set`, the [permission mode](/docs/spaces/#permission-mode-of-a-space) its sessions start in. `new` picks `yolo` by default. `none` leaves your own setting in place |
| `--limits <FILE>` | With `new` and `set`, replace the limits with those in a [TOML file](/docs/spaces/limits/#write-limits-in-a-file), or in standard input for `-`. `none` removes them all, the budget included |
| `--budget <BUDGET>` | With `new` and `set`, the [most its agents may spend](/docs/spaces/limits/#set-a-budget), such as `20/day` in US dollars or `"5000000 tokens/week"`. For a budget in dollars and tokens together, use `--limits` or [`Limits and budget`](/docs/spaces/web/#change-a-limit). The other limits stay as they are. `none` removes the budget |
| `--read`, `--use` | With `share`, let the other space read only, or use it. Memory is read only by default, and everything else is shared for use |
| `--stop` | With `share`, stop sharing |
| `--json` | Print JSON. `export` prints TOML either way |

### Allow what a space blocks

`caudra space allow` lifts one limit of a space. `<PART>` is the part of its [limits](/docs/spaces/limits/#write-limits-in-a-file) that blocks something, and `<ITEM>` is what to allow:

```bash
caudra space allow Release websites docs.rs
caudra space allow Release models.chat anthropic/claude-opus-5
caudra space allow Release blocked "shell git push *"
caudra space allow Release read_only_commands
```

- Under `blocked`, name the whole entry in one argument.
- `read_only_commands` takes no `<ITEM>`. Where the space blocks `shell`, agents can then run [commands that only read](/docs/spaces/limits/#allow-only-commands-that-read), except those under `blocked`. Where it allows `shell`, nothing changes.
- `allow` cannot lift [`changes_only_in_projects`](/docs/spaces/limits/#allow-file-changes-only-in-projects). Replace the limits of the space with [`caudra space set --limits`](/docs/spaces/limits/#write-limits-in-a-file) instead.
- If a pattern such as `anthropic/*` blocks the item, the whole pattern goes. Caudra then says that everything it blocked is allowed now.
- Only the limits of the space you name change. When a space around it blocks the item too, allow it there as well.

### Block something in a space

`caudra space block` adds one item to what a space blocks and leaves its other limits as they are:

```bash
caudra space block Release tools shell
caudra space block Release websites example.com
```

- `<PART>` is one of the parts `allow` takes, except `blocked` and `read_only_commands`.
- If the space lists the only items it allows, the command takes the item off that list. When a broader entry still allows it, as `computer` does for `computer:exec`, Caudra names the entry and changes nothing.
- The limit holds at once for every session in the space and in the spaces inside it.

### Copy spaces with a file

`caudra space export` prints the name, mode and limits of every space as TOML. `caudra space import` creates the spaces of such a file, and gives the ones that already exist the mode and limits it holds. An entry without `mode` removes the mode of that space:

```bash
caudra space export > spaces.toml
caudra space import spaces.toml
```

```toml
version = 1

[[space]]
path = "Acme"
mode = "yolo"

[space.limits.budget]
usd = 20.0
per = "day"

[[space]]
path = "Acme/Release"
mode = "yolo"

[space.limits.tools]
except = ["browser"]
```

Spaces that the file leaves out stay as they are. If one entry is wrong, nothing is imported. Projects and other contents are not in the file, because their IDs differ between machines.
