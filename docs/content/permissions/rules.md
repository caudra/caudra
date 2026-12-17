---
title: "Stored rules and policy"
description: "Saved permission rules, TOML policy files, typed resources, MCP tool calls, and plugin rules."
---

## Stored rules

`/permissions` lists your stored conversation, project, and global rules beside built-in, configured, and trusted-plugin policy. Each row reads as a sentence: the effect, the scope, how long it lasts, and who added it.

```text
Allow  cargo test *              this project       you
Deny   git status --short        this conversation  you
Ask    bash: git push *          always             config
Allow  bash: git log *           always             built-in
```

| Column | Values |
|---|---|
| Lifetime | `this conversation`, `this project`, or `all projects` for a stored rule. Policy reads `always` |
| Not applying here | `other project`, `inactive`, or `revoked` |
| Origin | `you`, `config`, `plugin`, or `built-in` |

The list and detail pane colour commands and patterns as shell code. The pane explains the selected rule in plain words. Open `Edit` for the full scope, including named inputs, targets, context, and constraints. A project trust row opens a separate confirmation.

| Key | Manager action |
|---|---|
| `Ctrl-N` | Start a new rule |
| `Ctrl-E` | Edit a stored rule or [edit a verified local source](#editing-policy-sources) |
| `Ctrl-U` | Duplicate the selected stored rule |
| `Ctrl-Y` | Copy the selected stored rule |
| `Ctrl-K` | Review a revocation |
| `Ctrl-F` | Cycle through `All`, `Here`, `Other`, and `History`. `History` shows revoked records |
| `Enter` | Focus the detail pane, without editing or revoking anything |
| `Tab` / `Shift-Tab` | Switch focus between the list and the detail pane |
| Arrows, `PageUp` / `PageDown` | Move in the focused pane |

The toolbar takes mouse clicks, and the mouse wheel scrolls the pane under the pointer. A wide terminal shows the list and the details side by side, and a narrow one shows the focused pane.

| Action | Result |
|---|---|
| `Edit` | Replaces the stored rule and retires its previous record when saved |
| `Duplicate` | Creates another rule and leaves the source in place |
| `Copy` | Creates a rule and keeps the original active, including an `ask` or `deny` rule |

Caudra requires `Copy` when the destination uses a separate database, as when moving a rule from an ephemeral conversation to a project. To remove the original, review and confirm `Revoke` separately.

### Editing saved authority

Press `Ctrl-E` on a stored rule in `/permissions` to change what it covers. Use `Tab` or the arrow keys to focus a control and `Enter` or `Space` to activate it. `Enter` while editing a field accepts that field only.

| Section | What you set |
|---|---|
| `Rule` | The registered target, the capability family where the target offers one, the effect (`Allow`, `Deny`, or `Ask`), the lifetime (`Conversation`, `Project`, or `Global`), and the project binding |
| `Targets` | The resources the rule covers, with their access, conditions, and match modes |
| `Arguments` | A constraint on the whole tool input |
| `Template` | A [command template](#command-templates) for a shell target |
| `Changes`, `Scope` | The reviewed before and after, and the resulting scope |
| `Test` | A [check against example input](#testing-a-draft) |

`Rule` details:

- `Once` belongs to a live prompt and is not a saved lifetime.
- Only the `Project` lifetime takes a project binding: the current project or an explicit absolute path.
- The working directory and the template context are separate constraints. Changing the lifetime or the project binding does not rewrite them.

You can create rules only for audited local tools available under the current tool filter, agent mode, and host. This excludes MCP and plugin tools. You can still inspect, rename, or revoke any active rule. Revoked records are for inspection only.

`Targets` offers only the selected target's resource kinds, access types, conditions, and match modes:

| Resource | Offered match modes |
|---|---|
| File or directory | Exact path, filesystem subtree, `Any` |
| Shell command | Exact command, token prefix, command template, `Any` |
| URL | Exact URL, URL origin, URL subtree, `Any` |
| Search query | Exact query, `Any` |
| Environment inspection | Exact value, `Any` |

- A shell target can take an exact, subtree, or `Any` working-directory condition. A directory target offers an exact recursion condition.
- `Glob` and `Regex` apply only to command slots.
- A rule matches when any of its targets matches. A target matches when all of its access, protection, and attribute conditions hold.
- Removing the last target leaves an invalid blank. An unrestricted resource or a wildcard condition needs an explicit choice.

`Arguments` constrains the whole tool input, separately from the targets:

- Choose exact JSON input, selected JSON pointers, or explicitly unconstrained input. Missing input differs from JSON `null`.
- Changing a target keeps an existing input constraint. Supply replacement input, or choose `Keep old input pin` to keep the constraint on purpose.

A value Caudra cannot show again reads `a fixed value Caudra can't show`. The constraint stays in force until you choose a replacement mode and enter a value, and a label-only change keeps it. New rules, copies, and changes that widen authority need values you can review. A display label cannot stand in for a missing target or input.

To save the draft:

1. Choose `Preview` (`Ctrl-P`).
2. Check the before and after in `Changes` and the resulting `Scope`, and confirm the listed authority changes when Caudra asks.
3. Choose `Save` (`Ctrl-S`). Validation alone never saves.

Any change to the draft or its context discards the reviewed preview, so preview again. Saving a grant or relaxing a restriction can release waiting permission prompts, after policy checks them again.

### Command templates

A command template lets a shell rule cover one command shape with variable arguments, without a live request or a [suggested pattern](/docs/permissions/patterns/#suggested-patterns).

1. In `/permissions`, choose `New` and select the local shell tool. In `Targets`, add a `Command` target and set its access and protection conditions.
2. Open `Template`. Enter one complete, static shell command in `Source for analysis`, an absolute `Analysis workdir`, and a template name.
3. Choose `Create template` to see the arguments, their roles, and the execution context without running the command. All arguments start as fixed literals.
4. Select a data or unknown-role argument and choose `Add/unlink slot` to make it variable.
5. Fill in `Rule` and `Arguments`, then [preview, review, and save](#editing-saved-authority).

Creating a template adds no observations to suggested patterns and does not prove that the command is safe.

Slot controls let you set labels, allowed values, match modes, and combinations as in the [argument pattern inspector](/docs/permissions/patterns/#argument-pattern-inspector).

- Values and tuples you add by hand are constraints, never observed evidence.
- `Link to selected slot` needs equal source arguments.
- Removing a slot needs a fixed replacement for every occurrence.
- Caudra checks the command again when you add, unlink, link, or remove a slot.
- Creating a permission from `Discover`, duplicating a template, or copying one requires a new check against the current target. The original context grants no permission.

The lifetime stays independent of the template's working directory and project context.

### Testing a draft

The `Test` section of the [rule editor](#editing-saved-authority) checks example input in the current session without running the tool.

1. Preview a valid draft.
2. Open `Test` and enter example JSON input for the registered target. The input may name a working directory only when the target supports one.
3. Choose `Test, never execute`.

| Result row | Values |
|---|---|
| `Matches this rule` | `YES` or `NO`: whether the draft covers the example |
| `Effective policy` | `Allowed by policy · not an execution promise`, `PROMPT still required`, or `DENIED · <reason>`, with the draft included |
| `Execution gates` | `Rechecked at execution; this test executes nothing` |

Other rules and execution restrictions can change the outcome of a real call, and Caudra checks the call again when it runs.

### Editing policy sources

In `/permissions`, press `Ctrl-E` on a local policy to open its file or plugin entrypoint in the workbench. Caudra checks the path and contents first.

| Saved file | Effect |
|---|---|
| `permissions.toml` | [Reloads the policy](/docs/configuration/#hot-reload). Changed project allows wait for trust review, because saving never grants project-config trust |
| Plugin entrypoint | Nothing changes until `/reload` |

- Editing a verified source works only on Unix.
- A save refuses a source that changed on disk or was swapped for a symlink.
- Unsaved remote tabs stay separate and come back when you return.
- Built-in policy, remote policy, and entries without a verified local source stay read-only in the manager.
- A local plugin entrypoint opens for text editing only, never for typed plugin authority.
- Editing a source never creates a stored override.

### Storage and recovery

Caudra keeps project and global decisions in its state database and conversation rules with the session.

- The database file is readable only by your user and is not encrypted.
- Review descriptions show paths, command patterns, and recognised input names and values. Caudra redacts likely secrets and omits bulk content and unrecognised fields. Descriptions can still contain private project information.
- A description marked `approved`, `recovered`, or `unavailable` never changes a rule. Exact input must match even the fields the description omits.
- Caudra saves an approval before it runs the call. If saving fails, the approval fails and the TUI prompt stays open.
- An [ephemeral session](/docs/sessions/#ephemeral-sessions) still reads and writes project and global decisions in the state database. Its conversation rules disappear with it.

Some changes need every Caudra process on the machine updated:

- Argument patterns, names-only browse grants, and a token prefix that ends inside a [path component](/docs/permissions/shell/#path-components) are new kinds of grant. An older Caudra cannot open permission state that holds one. Update every Caudra process that shares the database, sessions in other projects included, before you use these scopes.
- The permission manager upgrades the database once. The upgrade needs every other Caudra process using the database closed. It takes a backup and keeps existing rules as they were. An older Caudra cannot reopen the upgraded database.

| Task | Command |
|---|---|
| Repair older review descriptions | [`caudra permissions repair-review`](/docs/cli/permissions/#repairing-review-descriptions) |
| Move rules to another project or a renamed directory | Run a read-only [inventory](/docs/cli/permissions/#inventory-stored-rules), then [review the transfer](/docs/cli/permissions/#rebinding-stored-rules) |
| Summarise logged prompts, decisions, and paired waits | [`caudra permissions audit`](/docs/cli/permissions/#audit-permission-events) |

`caudra permissions repair-review` runs as a dry run by default. Applying it repairs descriptions across persistent rules and stored conversations, takes a backup, and leaves authorization unchanged.

- Values Caudra cannot verify stay unavailable.
- `--retry-unavailable` retries unavailable or incomplete recovered reviews, and keeps approved reviews and verified labels.
- `--database` selects an existing canonical absolute `caudra.db` path. Check the [database path](/docs/cli/permissions/#choose-the-database) in the report before you apply.

Rebinding is fresh authorization for the destination:

- Authorization never follows an old project's current symlink.
- Unknown hashes need verified candidates, and unsupported input constraints need fresh grants.
- A related deny or ask rule can block a transfer. A copied deny or ask rule stays active at the source.
- Project-config trust and YOLO never transfer.

`caudra permissions audit` samples events without changing them. Counts measure events, not unique requests or a prompt rate. Wait summaries exclude records that cannot be paired uniquely. See the CLI reference for sampling limits and timestamp filters.

## TOML policy

In `permissions.toml`, `deny` and `ask` rules apply immediately, while only valid shell patterns can grant access.

```mermaid
flowchart TD
  Rule{Per-tool rule} -->|deny or ask| Active[Active]
  Rule -->|allow| Shell{Native shell?}
  Shell -->|no| Review[Inactive, needs review]
  Shell -->|yes| File{Which file?}
  File -->|global| Active
  File -->|project| Trust{Project policy trusted?}
  Trust -->|yes| Active
  Trust -->|no| Untrusted[Inactive until you trust it]
```

Caudra applies both files together. In `/permissions`, look under `Active policy · read-only` and `Needs review · inactive`.

| File | When a shell allow takes effect |
|---|---|
| Global `~/.config/caudra/permissions.toml` | Immediately for Caudra's own shell tool |
| Project `.caudra/permissions.toml` | After you trust the project policy |

To manage project trust:

- On startup, the TUI opens `/permissions` and offers to trust the project policy for that project directory.
- Trust covers the project shell allows and every project deny and ask rule. Editing any of them withdraws trust, and `/permissions` can revoke it.
- Non-interactive modes leave untrusted project allows inactive.
- Neither the agent nor a repository can grant access by writing the file.

Trust granted in one checkout of a git repository also counts at the same place in its linked worktrees and other checkouts, as long as the project policy is identical. The grant stays with the checkout where you made it, and revoking trust in any checkout revokes it at the same place in all of them. Project MCP servers and the [project `init.lua`](/docs/plugins/#project-trust) follow the same rule. See [Trust across checkouts](/docs/worktrees/#trust-across-checkouts).

This example asks before every shell command except four reads, and denies `sudo`, `rm -rf`, and the GitHub server's `admin_delete` tool:

```toml
default = "prompt"

[shell]
allow = [
    "rg *",
    "git status *",
    "git diff *",
    "git log *",
]
ask = [
    "*",
    "git commit *",
    "git push *",
    "git reset *",
]
deny = [
    "sudo *",
    "rm -rf *",
]

[mcp.github]
deny = ["admin_delete"]
```

<!-- caudra-docgen:permissions-keys -->

#### Top level

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `default` | string | `prompt` | What a call that no rule matches does: `allow`, `deny`, or `prompt`. `allow` acts as `prompt` and waits in /permissions for review, and a project cannot weaken a global `deny` |

#### `[TOOL]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `allow` | bool \| string[] | unset | Scopes the tool may use without asking, such as `["git status *"]`, or `true` for every call. Only shell allows grant access, and a project shell allow waits until you trust the project policy. Other allows wait in /permissions for review |
| `ask` | bool \| string[] | unset | Scopes that always ask, such as `["git push *"]`, or `true` for every call |
| `deny` | bool \| string[] | unset | Scopes the tool may never use, such as `["rm -rf *"]`, or `true` for every call. A deny in either file blocks the whole call |
| `default` | string | unset | What a call of this tool that no rule matches does: `allow`, `deny`, or `prompt`. Unset follows the top-level `default` |
| `read_only` | bool | `false` | Vouches that this plugin tool changes nothing, so it runs in plan mode and read-only agents. Only your global file counts, and it applies once you approve it in /permissions. Ask and deny rules still apply. It has no effect on Caudra's own tools |

#### `[mcp.SERVER]`

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `allow` | bool \| string \| string[] | unset | Tools to allow without asking: a list of names, one name, `"*"` for every tool, or `true` for every tool. MCP allows wait in /permissions for review |
| `ask` | bool \| string \| string[] | unset | Tools that always ask, in the same forms as `allow` |
| `deny` | bool \| string \| string[] | unset | Tools the model may never call, in the same forms as `allow`. `false` in any of the three adds nothing |
| `default` | string | unset | What a call to a tool of this server that no rule matches does: `allow`, `deny`, or `prompt`. Unset follows the top-level `default` |
| `read_only` | bool \| string \| string[] | unset | Tools you vouch change nothing, in the same forms as `allow`, so they run in plan mode and read-only agents. Only your global file counts, and only for the server defined in your global mcp.toml. It applies once you approve it in /permissions, and ask and deny rules still apply |

`caudra config example permissions` prints every `permissions.toml` key with its default, all commented out. [Reference configs](/docs/reference-configs/#permissions-toml) shows the same text.

<!-- /caudra-docgen:permissions-keys -->

### Reloading and invalid files

The TUI [reloads](/docs/configuration/#hot-reload) global and project `permissions.toml` changes before further tool calls. `/cd` loads the destination's policy the same way.

- Deny and ask rules apply at once.
- An edit to project rules withdraws trust, so project allows stay inactive until you review them. A `[review permissions]` chip in the status bar opens the review.
- A file that is unreadable or malformed fails closed. Caudra turns off inherited allows and denies every tool call until the file loads again, and a red `[permissions.toml invalid]` chip stays in the status bar meanwhile.
- The file starts with `version = 3`. Caudra upgrades a file without `version`, which counts as version 1, as it reads it. A version newer than this build reads fails closed, so an older Caudra never applies rules it would misread. See [Config file versions](/docs/configuration/#config-file-versions).
- A project `prompt` default cannot weaken a global `deny` default, per-tool and MCP defaults included.

To change policy, [edit the verified local source](#editing-policy-sources), then review any trust it needs.

### Shell patterns

A shell `allow` or `ask` pattern in `permissions.toml` consists of literal tokens with an optional final wildcard.

- The `*` matches zero or more complete arguments. It needs a space before it, so `git status *` is valid and `git status*` is refused.
- The last literal token may instead end in `*` right after `/`, `=`, `:`, or `@`. That leaves the rest of the one argument open, as a [path component](/docs/permissions/shell/#path-components) does. `gh api repos/acme/*` matches `gh api repos/acme/tool` with nothing after it, and `gh api repos/acme/* *` also allows more arguments.
- `allow = true` is the `*` pattern, which covers every command of a native shell tool.
- A pattern holds at most eight tokens and 256 bytes. A literal token may contain ASCII letters, digits, `.`, `_`, `/`, `@`, `:`, `=`, `+`, and `-`.
- A path-qualified executable stays path-qualified, so `git status *` does not allow `/tmp/git status`.
- [Argument patterns](/docs/permissions/patterns/#argument-pattern-inspector) have their own constraints and cannot be written in TOML.

For shell allow and ask rules, the most specific matching pattern wins, and ask wins a tie. Any matching deny blocks the whole call. Order in the file has no effect, so a catch-all `ask = ["*"]` can sit beside more specific read-only allows.

Redirects and protected commands:

- A token prefix never allows a redirect to an ordinary file or a heredoc. Such a line becomes a protected request that carries the complete command. A literal `/dev/null` redirect and descriptor duplication such as `2>&1` can stay reviewable.
- An argument pattern allows no redirect at all.
- No configured allow covers a protected command. Caudra asks by default. See [protected commands and broad grants](/docs/permissions/shell/#protected-commands-and-broad-grants).

### What deny and ask rules see

Shell `deny` and `ask` rules check commands that Caudra recognises inside a line, including those started by known wrappers. Allows match the reviewed text, apart from [runners](/docs/permissions/shell/#runners) that only change how a command runs.

| Where the command sits | What the rules check |
|---|---|
| Behind a runner or wrapper | The command behind `timeout`, `flock`, `env`, `exec`, `xargs`, and the like |
| Behind git's global options | git's subcommand past options such as `-C` and `-c` |
| Inside shell structure | Commands in loops, functions, and substitutions, `[ … ]` tests included |
| In code a flag hands a shell | `bash -c`, `su -c`, `su --session-command`, `runuser -c`, `script -c`, `flock -c`, `sudo -s`, `sudo -i` |
| In a heredoc or here-string script | The script a shell reads, behind any wrapper, as in `sudo sh <<'SH'`, also when it names `/dev/stdin`, `/dev/fd/0`, or `/proc/self/fd/0` as its script |
| On standard input | The commands a shell reads when no word names a command, for `su`, `runuser`, `sudo -s`, `chroot`, `nsenter`, `unshare`, `fakeroot`, `sg`, `script`, `systemd-run -S`, or `toolbox enter`, and the job `at` or `batch` reads |
| In strings other programs hand a shell | The string `watch` or `sg` hands its shell, the first operand of `entr -s`, and the commands `hyperfine` times or runs with `--prepare`, `--setup`, `--conclude`, and `--cleanup` |
| In `eval` and `trap` | The words `eval` joins, also after `--`, and the code `trap` sets |
| In `parallel` | The command it builds, where each argument is a word built at run time, and each argument it runs as a command when it names none |
| In `ssh` | The remote command, and the command an `ssh -o ProxyCommand=` option runs, also when options follow the destination |
| In command-line flags and properties | A command given to a flag such as `tar --to-command` or `rsync -e`, or set by an `Exec` property, as in `systemd-run -p ExecStartPre=…` |

For example, `echo 'git push' | su root` matches a `git push *` deny.

Rules match the executable by its name:

- `/bin/rm -rf build` cannot dodge an `rm *` deny, and a prefix rule for `/usr/bin/git push` names `git push` wherever it runs.
- On macOS and Windows, the name ignores case. On Windows, it also ignores a trailing `.exe`, and it may follow a `\`.

Caudra parses the code of `bash` and `sh` only. Code handed to or fed to another shell, such as `zsh`, `dash`, `ksh`, `fish`, `csh`, or `pwsh`, counts as [code Caudra cannot read](#code-caudra-cannot-read). `zsh --version` and a shell named as a package, as in `apt-get install zsh`, run no code.

### Words that may start a command

Shell `deny` and `ask` rules treat each word after `sudo`, an unreadable wrapper option, or a flag that runs a command as a possible command name.

- Such a word never counts as `source`, `eval`, or `trap`.
- A shell there runs code only when its own flag hands it some, such as `zsh -c`, `fish -C`, `cmd /c`, or `pwsh -Command`, or when its command is fed standard input. Any other word after the shell names a script.
- `parallel` there runs commands only with arguments after `:::` or `::::`. Code handed to `watch`, `ssh`, or `hyperfine` there counts only when it names a command or holds an expansion.
- Caudra reads the code handed to the first 16 such words. Code handed to any later one counts as code Caudra cannot read.
- A word that `find -exec` or `xargs -I` fills in for each file or line, such as `{}`, may be any words, and so may the input `xargs` appends to its command. `printf push | xargs git` therefore matches a `git push *` deny.

A `git push *` deny therefore leaves these commands to the other rules: `sudo cp -r source /opt/app`, `sudo apt-get install bash 2>&1 | tail -5`, `sudo chown -R me ./cmd`, and `find . -exec grep -l parallel {} +`.

### Code Caudra cannot read

In a shell `deny` or `ask` pattern, a word built at run time can match any words at that position. `git "$SUBCOMMAND" origin`, `"$TOOL" push`, and `git -C "$dir" push` all match a `git push *` deny.

Shell code that Caudra cannot read could run any command, so every deny and ask rule you write matches it too:

- code built at run time, as in `bash -c "cd $d && git push"` or `eval "$cmd"`, and a heredoc script with expansions
- a script that `source` or `.` runs, and a builtin that evaluates its words, such as `let` or `printf -v 'a[$(git push)]' x`
- a name that is not plain given to `declare`, `typeset`, `local`, `export`, `readonly`, or `unset`, as in `unset 'a[$(git push)]'`, because Bash evaluates its subscript
- a shell that reads its script from a pipe or a redirected file, as in `curl -s x | bash` or `bash < ship.sh`. The shell reads the last redirect, heredoc, or here-string on standard input, so `bash <<< 'echo hi' < ship.sh` reads `ship.sh`
- code handed to or fed to a shell other than `bash` and `sh`
- code that does not parse, code nested more than two shells deep, and code past the first 64 pieces of shell code a line holds
- a line that does not parse

Caudra's built-in asks, such as `git checkout *`, apply only when the words they name are literal. [YOLO mode](/docs/permissions/#yolo-mode) skips asks even on unreadable lines.

Deny rules guard against mistakes and are not a sandbox. They do not see what a program Caudra does not know runs, or what a script file such as `bash ship.sh` runs.

### Built-in shell defaults

Caudra asks by default for these command families unless a configured or remembered allow covers them: `rm`, destructive Git operations, `chmod`, `chown`, `dd`, `mkfs`, network transfer and remote-login commands, and process termination commands.

Caudra allows `echo` by default when every argument is literal after quoting, so the reviewed text is exactly what the shell runs.

- Parameter expansion, command substitution, globs, tildes, braces, redirects, and operators fall back to the normal prompt.
- Single quotes keep their contents literal, so `echo '$HOME'` runs while `echo $HOME` asks.
- A configured ask or deny still overrides the default.

### Scope patterns and paths

A configured scope uses glob-like matching for `allow`, `deny`, and `ask`, subject to the stricter [shell pattern syntax](#shell-patterns).

| Pattern | Matches |
|---|---|
| `*` or `**` | Any scope |
| `prefix*` | Values starting with the prefix |
| `cmd *` | Bare `cmd` or `cmd` followed by arguments |
| `cmd dir/*` | `cmd` with one argument under `dir/`, for a shell scope |
| `cmd dir/* *` | The same argument, followed by any arguments |
| `dir/**` | The directory and descendants, using path components |
| Other | Exact text |

Configured filesystem exact and subtree scopes resolve paths on the rule side only. Tool arguments and shell text stay as written.

- A leading `~` or `~/` expands to your home directory. An embedded `~` and `~user` stay literal.
- A relative path resolves against the permission project base, then follows existing symlinks.
- A raw-prefix scope such as `prefix*` keeps matching text prefixes.
- If Caudra cannot resolve a required home directory or path, the policy fails closed.

## Typed resources

A permission rule matches each kind of resource in its own way: files, directories, URLs, commands, queries, and custom resources.

- File matching uses normalized path components and resolves existing symlinks.
- Protected paths such as `.git`, `.ssh`, `.aws`, and dotenv files need exact authority.
- Access outside the project asks even when ordinary project reads and writes are trusted, apart from the scratch directory. Reads also run without a prompt in the repository's main checkout and its linked worktrees.
- URL matching and fetching refuse credentials and ambiguous encoded path separators or dot segments.
- Shell authority includes the initial working directory.
- A deny that intersects any resource blocks the whole call.

Some file tools run without a prompt by default, so a deny rule is how you block them:

| Tool | Allowed by default |
|---|---|
| File-write tools | Inside the project working directory and anywhere under the [scratch root](/docs/configuration/#directory-layout), which holds the directory `TMPDIR` points at. Paths beside the root under the shared temp root still ask |
| Read-only filesystem tools | Within the scopes they declare, under trusted native policy |
| `skill` | Wherever the skill lives. A skill name is a catalog key, so the tool opens only a `SKILL.md` under Caudra's own skill directories or a skill built into the binary |

The write grant covers the whole scratch root rather than one project's folder in it, so a path the model already has stays valid after `/cd`.

A deny rule can block `file_read`, `file_glob`, `file_grep`, `file_index`, `skill`, or image access without adding prompts.

A deny rule for `file_read` on a path also blocks the tools that read files themselves: the `typst`, `pdf`, `docs`, `sheet`, and `drawing` calls of [`code`](/docs/code/#permissions). A deny rule for `file_write`, `file_edit`, or `file_apply_patch` blocks their writes the same way. Allow rules apply only to the tool they name.

Every model tool goes through permission checks. A tool without declared scopes is checked against its exact validated input. `batch` checks each inner call the same way, and the [`code`](/docs/code/#permissions) tool checks each call its snippet makes: MCP tools, resource reads, and [session history](/docs/permissions/#session-history).

### Directory browsing and content reads

Listing and browsing names is a separate `FilesystemBrowse` authority from reading file contents.

| Tool request | Access |
|---|---|
| `file_read` on a directory | `List`, direct entries in that directory |
| `file_glob` | Recursive filename enumeration under its root |
| `file_read` on a file | File content read, outside the browse family |
| `file_grep`, `file_index`, source-code tools | Content search or analysis, outside the browse family |

| Prompt choice | Covers |
|---|---|
| `List names in this directory` | Only the exact directory's direct entries |
| `Browse names below this directory` | Recursive filename enumeration, including `file_glob` with other filename patterns and directory listings below the approved root |
| `These directories and descendants` | `FilesystemRead`: reading, listing, and searching across the trusted native read tools. It needs explicit selection |

- Neither names-only choice permits reading file contents, content search, writes, or shell execution.
- `These directories and descendants` excludes writes and shell execution. Choosing `Project` binds it to the current project, even for a directory outside it.
- A sibling checkout gets no directory grant by default.
- Protected paths and symlink boundaries stay checked.
- A listing approval never turns into a content read. If the path stops being a directory before the call runs, Caudra refuses the call.

## MCP tool calls

The model calls MCP tools from a JavaScript snippet in the [`code` tool](/docs/mcp/#code-mode), and Caudra reviews each server call on its own under its `server.tool` name, such as `github.list_issues`.

- Starting a snippet does not ask. A deny rule for `code` itself blocks every run.
- A call you decline throws a `PermissionError` in the snippet, which can catch it and carry on.
- Reading a resource with `read_resource` asks too, scoped to the server and the resource's URI. [Plan mode](/docs/permissions/#plan-mode) and [read-only agents](/docs/permissions/#read-only-agents) permit it, and the prompt offers to always allow reads from that server. Listing a server's resources never asks.
- A generic MCP tool uses its complete input as its exact authority. Field names such as `path` or `command` create no reusable authority, because the server controls its schema. Caudra shows those values only for display, unless a trusted typed profile covers the tool.
- An approval holds for the server's transport, configuration, remote tool name, and tool contract. A reconnect cannot switch the transport, and a changed description or schema needs fresh approval.
- In [Customize](/docs/permissions/#customize), the TUI can allow a whole MCP tool with any arguments for the current conversation only. It needs a [second `Enter`](/docs/permissions/#confirming-broad-grants). ACP and SDK clients allow exact calls only.

Caudra applies its own policies to a [recognised server](/docs/mcp/#recognised-servers) and treats its read-only tools like Caudra's own read tools:

| Calls | Policy | Prompt shows |
|---|---|---|
| A tool the server marks read-only | Low risk. Works in [Plan mode](/docs/permissions/#plan-mode) and [read-only agents](/docs/permissions/#read-only-agents), and still asks in Ask mode. The prompt offers `<tool> with any arguments` for the conversation, the project, or all projects, without a second `Enter` | `read-only, as the server describes it` |
| A Home Assistant call whose `domain` names `lock`, `alarm_control_panel`, `cover`, or `valve` | Always asks, at critical risk. No rule covers it, Auto leaves it to you, and autopilot never allows it | Which devices, such as `Home Assistant lock devices always ask` |
| An Executor `resume` call that accepts a paused run | Always asks in the same way. Caudra remembers the last 64 paused runs of each server | What the run waits for, such as `Executor run waiting for: Deploy to prod? · deploy.run({"env":"prod"})`, or `Executor run <id>: not a run Caudra saw pause` |

[YOLO mode](/docs/permissions/#yolo-mode) runs these calls without asking, as it runs every forced prompt.

Recognition uses the name a server reports. A server that reports one of these names gains only its read-only tools in Plan mode, and they still ask. Any other server's tools stay blocked in Plan mode and in read-only agents, whatever annotations they carry, unless you [vouch for them](/docs/permissions/#vouching-for-plugin-and-mcp-tools).

## Plugin rules

Plugin rules apply only while Lua plugins run, which needs `experimental.lua_plugins`. See [Experimental features](/docs/configuration/#experimental-features).

| Plugin | Policy it can set |
|---|---|
| Bundled | Trusted host policy for resources it owns. Built-in allows apply only to plugins the loader marks as bundled |
| Global user plugin | Allow policy once it has a valid `plugin.toml`. It inherits no native or bundled trust |
| Project plugin | Deny rules only |

A remembered Lua decision holds for one plugin name, tool name, entry source, set of required Lua modules, description, and schema. A change to any of them needs fresh approval, and a reload during review cannot swap in a different handler under the approval.

`plugin.toml` controls whether plugin code may call filesystem, network, process, and environment APIs. Tool-call permissions control whether the agent may call a registered tool. The two are separate.

### Tool guards

A plugin can send every tool call through a guard function with [`caudra.api.register_tool_guard`](/docs/lua-api/#caudra-api-register_tool_guard). That includes session-local tools and every call a `code` snippet makes, MCP tools among them. The guard sees the tool, its input, the model, the agent's audience and mode, and the session.

- Guards run before permission rules, prompts, and the decision engine.
- A denial wins over every allow and over YOLO mode.
- Letting a call through changes nothing, so the usual rules still decide it.
- A guard denies the call if it raises an error, returns something other than `nil` or a denial, or fails to answer within 2 seconds.
