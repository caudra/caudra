---
title: "Stored rules and policy"
description: "Saved permission rules, TOML policy files, typed resources, MCP tool calls, and plugin rules."
---

## Stored rules

Use `/permissions` to manage stored conversation, project, and global rules and inspect policy. Builtin, configured, and trusted-plugin policy appears alongside stored rules. Each row reads as a sentence: the effect, the scope, how long it lasts, and who added it. Commands and command patterns in the list and the detail pane are coloured as shell code.

```text
Allow  cargo test *              this project       you
Deny   git status --short        this conversation  you
Ask    bash: git push *          always             config
Allow  bash: git log *           always             built-in
```

A stored rule lasts for `this conversation`, `this project`, or `all projects`, and policy reads `always`. `other project`, `inactive`, and `revoked` mark rules that do not apply here. The origin is `you`, `config`, `plugin`, or `built-in`.

The detail pane summarizes the selected rule in plain words: what it allows or refuses, where, for how long, and who added it. `Enter` focuses the pane without editing or revoking anything. The full scope, with named inputs, typed targets, context, and authority constraints, appears in Edit. Project-config trust rows open a separate confirmation.

| Key | Manager action |
|---|---|
| `Ctrl-N` | New rule |
| `Ctrl-E` | Edit the selected stored rule, or Edit source when a verified local source is available |
| `Ctrl-U` | Duplicate the selected stored rule |
| `Ctrl-Y` | Copy the selected stored rule, leaving its source unchanged |
| `Ctrl-K` | Start a separate Revoke review |
| `Ctrl-F` | Cycle All, Here, Other, and History filters. History shows revoked records |

The toolbar also supports mouse input. Wide terminals show the list and details side by side. Narrow terminals show the focused pane. `Tab` / `Shift-Tab` switches focus, and arrows or `PageUp` / `PageDown` navigate the focused pane. The mouse wheel scrolls the pane under the pointer.

Edit replaces the stored rule and retires its previous record when saved. Duplicate creates another rule without retiring the source. If a lifetime change crosses separate conversation and persistent databases, use explicit Copy instead of replacement. Copy and a later Revoke are separate reviewed writes, not an atomic move. Copy leaves every source rule active, including deny and ask rules.

### Editing saved authority

The editor has Rule, Targets, Arguments, Template, Changes, Scope, and Test sections. Use `Tab` or arrows to focus controls and `Enter` or Space to activate them. `Enter` while editing a field accepts that field only.

In Rule, choose a registered target, effect, lifetime, and project binding. Capability families are available only where offered by the target. Effects are Allow, Deny, and Ask. Saved lifetimes are Conversation, Project, and Global. Once belongs to a live prompt. Only Project lifetime takes a project binding, either the current project or an explicit absolute path. Workdir and template context are separate constraints. Changing lifetime or project binding does not rewrite them.

Authoring uses the current host catalog, not tool names or arbitrary identity text. The implemented provider supports audited local Workcell registrations, subject to the current tool filter, agent mode, and host availability. MCP and plugin tool authority authoring is unavailable. Existing active rules remain inspectable and revocable. Label-only edits preserve their authority. Revoked records are inspection-only.

Targets offers only the selected registration's resource kinds, access types, conditions, and match modes:

| Resource | Offered match modes |
|---|---|
| File or directory | Exact path, filesystem subtree, Any |
| Shell command | Exact command, token prefix, command template, Any |
| URL | Exact URL, URL origin, URL subtree, Any |
| Search query | Exact query, Any |
| Environment-inspection custom resource | Exact value, Any |

Shell targets can have an exact, subtree, or Any workdir condition. Directory targets offer an exact recursion condition. Glob and Regex are command-slot modes, not general resource match modes. A rule matches when any of its targets does, and a target matches when all of its access, protection, and attribute conditions hold. Removing the last target leaves an invalid blank. Unrestricted resources and wildcard conditions require explicit choices.

Arguments constrains the whole tool input independently of targets. Choose exact JSON input, selected JSON pointers, or explicitly unconstrained input. Missing input is distinct from JSON `null`. Changing a target does not remove an existing input constraint. Supply replacement input or explicitly choose Keep old input pin when retaining that constraint is intended.

A value Caudra stores only as a fingerprint reads `a fixed value Caudra can't show`, and sanitized review labels do not recover it. Such a constraint stays in force until you choose a replacement mode and enter a value. Label-only changes can keep it unchanged. New rules, copies, and authority expansions require reviewable values. A display label cannot substitute for a missing target or input.

Choose Preview (`Ctrl-P`), inspect the before/after Changes and resulting Scope, and confirm the listed authority changes when required. Save (`Ctrl-S`) is a separate action and waits for durable acknowledgment. Background validation never saves. Draft or context changes invalidate the reviewed preview and require fresh review. Saving a grant or relaxing a restriction can release pending requests after policy rechecks.

### Command templates

To create a template without a live request or historical proposal:

1. Choose New and select the registered local shell target. In Targets, add a Command target and configure its access and protection conditions.
2. Open Template. Enter a concrete Source for analysis, an absolute Analysis workdir, and a template name. Choose Create template.
3. The host derives the argument list, roles, and execution context through nonexecuting analysis. The initial template has only fixed literal arguments and no slots.
4. Select an eligible data or unknown-role argument and use Add/unlink slot to make it variable. Configure the remaining Rule and Arguments fields, then Preview, review, and Save.

Analysis requires one complete, static, reviewable shell command. It checks current binding and eligibility without executing the source. Creating a template does not add historical observations or prove that the command is safe.

Typed slot controls edit labels, allowed values, Exact, Glob, Regex, Any, and tuple or independent combinations. Their matching rules are described in the [argument pattern inspector](/docs/permissions/patterns/#argument-pattern-inspector). Manually added values and tuples are constraints, not observed evidence. Link to selected slot requires equal source arguments. Removing a slot requires an explicit fixed replacement for every occurrence. Adding, unlinking, linking, or removing slots requires fresh host analysis before the structural change is applied.

Discover activation and duplicated or copied templates also require fresh source analysis against the current registration. Historical context is not reused as current execution authority. Lifetime remains independent of the template's workdir and project context.

### Testing a draft

After a valid preview, open Test, enter example JSON input for the registered target, and choose Test, never execute. Analysis uses the current session binding and accepts a workdir in input only when the host supports it. No sample command or tool call is executed.

Matches this rule reports whether the draft covers that example. Effective policy separately reports Allowed by policy, Prompt, or Denied with the draft included. Other rules and execution restrictions can change that outcome. Allowed by policy is not a promise of execution. Dispatch gates are checked again when a real call runs.

### Editing policy sources

Edit source opens a verified policy file or loaded plugin entrypoint in the workbench. Caudra checks its path and loaded content before opening it. Saving a `permissions.toml` [reloads the policy](/docs/configuration/#hot-reload), but it never grants project-config trust. Changed project allows wait for trust review. Saving a plugin entrypoint changes nothing until `/reload`.

Verified-source editing currently requires Unix. Saves check the retained file identity and contents and refuse changed sources or symlink substitutions. Existing dirty remote tabs remain separate and are restored when you return.

Builtin policy, remote policy, and entries without a verified local source or supported editing API remain read-only in the manager. A navigable local plugin entrypoint enables text editing, not typed plugin authority authoring. Editing source policy never creates a stored override.

### Storage and recovery

Project and global prompt decisions are stored in the `permission.rules` row of Caudra's owner-only SQLite state database. Authorization uses SHA-256 digests for exact input and resource constraints. Selected-input authorities use JSON pointers and a digest. Host-derived command patterns are clear-text policy, such as `git diff *`.

Argument patterns and names-only browse grants use new durable selector or capability tags, and a token prefix that ends inside a [path component](/docs/permissions/shell/#path-components) uses new pattern syntax. Older binaries cannot open permission state containing those grants. There is no backward-compatibility layer. Update every Caudra process sharing the database before using these scopes, including sessions in other projects.

The permission manager also upgrades the database schema to block delayed session saves. The upgrade requires other database users to close and creates a backup before changing the schema. It preserves existing rules without rebinding their authority. Older binaries cannot reopen the upgraded database.

Separate typed review metadata stores meaningful sanitized paths, command patterns, and recognized first-party input names and values. Likely secrets are redacted, bulk content and unrecognized fields are omitted, and descriptions are bounded. These descriptions can contain private project information even after sanitization. The database is owner-only, not encrypted. Review provenance is approved, recovered, or unavailable. Review metadata never grants authority or relaxes a stored constraint. Displayed omitted fields remain constrained for exact-input rules.

Conversation rules are stored with the session. A persistent write must finish before Caudra executes the approved call. If storage fails, the durable approval fails and the prompt remains open in the TUI.

Older review metadata requires the explicit [`caudra permissions repair-review`](/docs/cli/#repairing-review-descriptions) command. Its default is a dry run. Applying it repairs descriptions across persistent rules and stored conversations, takes a SQLite backup, and leaves authorization unchanged. Unverified historical values stay unavailable. Use `--retry-unavailable` to retry unavailable or incomplete recovered reviews while preserving approved reviews and existing verified labels.

Use `--database` to select an existing canonical absolute `caudra.db` path, and check the database path in the report before applying. Development binaries default to the separate `caudra-debug` namespace. The [CLI reference](/docs/cli/#caudra-permissions) shows how to target the production database explicitly.

Ephemeral runs still read and write project and global permission decisions in the persistent state database. Conversation rules stay with the temporary session and disappear with it.

For rules bound to another project or a renamed directory, use the read-only [CLI inventory and reviewed rebind](/docs/cli/#caudra-permissions). Authorization never follows an old stored project's current symlink to transfer authority. Rebinding is fresh authorization for the destination. Unknown hashes need verified candidates, and unsupported input constraints need fresh grants. Related deny or ask rules can block a transfer and remain active at the source when copied. Project-config trust and YOLO are never transferred.

Use [`caudra permissions audit`](/docs/cli/#caudra-permissions) for a bounded, read-only summary of logged prompts, decisions, and paired waits. Counts measure events, not unique requests or a prompt rate. Wait summaries exclude duplicate or colliding pairing keys. The CLI reference lists sampling limits and timestamp filtering.

## TOML policy

Caudra reads policy from:

- Global: `~/.config/caudra/permissions.toml`
- Project: `.caudra/permissions.toml`

TOML supports `deny`, `ask`, and `allow`. Deny and ask rules are active from global and project config. Only validated shell allow patterns can grant authority. Global shell allows are active immediately and bind to Caudra's native Workcell shell contract. Other name-only allows remain inactive review candidates.

Project shell allows require trust before they become active. On startup, the TUI opens `/permissions` and offers to trust the project policy digest for the canonical project. The digest covers project shell allows and every project deny or ask rule. Editing any of them invalidates trust, and `/permissions` can revoke trust explicitly. Non-interactive modes leave untrusted project allows inactive. Project deny and ask rules remain active without trust because they only restrict access. Changing projects with `/cd` reloads the destination policy before further tool calls.

The TUI also reloads both files when they change on disk, before further tool calls. Deny and ask rules apply at once. An edit to the project rules invalidates trust, so project allows stay inactive until you review them in `/permissions`. A `[review permissions]` chip in the status bar opens the review. Neither the agent nor a repository can grant access by writing the file. A file that fails to load denies every tool call until it loads again, as at startup, and a red `[permissions.toml invalid]` chip stays in the status bar meanwhile. See [Hot reload](/docs/configuration/#hot-reload).

A checkout of a git repository also accepts trust granted at the same place in a linked worktree or other checkout of that repository, as long as the digest is identical. The grant itself stays with the checkout where you made it. Revoking trust in any checkout revokes it at the same place in all of them. Project MCP servers and the [project `init.lua`](/docs/plugins/#project-trust) follow the same rule. See [Trust across checkouts](/docs/worktrees/#trust-across-checkouts).

An unreadable or malformed permissions file fails closed. Caudra disables inherited allows and denies tool calls until the file is fixed.

The file starts with `version = 3`. A file without it counts as version 1, which Caudra upgrades as it reads it. A version newer than this build reads fails closed the same way, so an older Caudra never applies rules it would misread. See [Config file versions](/docs/configuration/#config-file-versions).

A project `prompt` default cannot weaken a global `deny` default, including per-tool and MCP defaults.

`/permissions` lists inactive entries as `needs review` and shows trusted config policy. Source-backed policy is separate from stored rules. Use [Edit source](#editing-policy-sources) when a verified local source is available, then reload and review any required trust separately.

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

Shell allow and ask patterns use literal tokens followed by an optional bare `*` token. The wildcard matches zero or more complete arguments. It must be separated by a space, so `git status *` is valid and `git status*` is rejected. The last literal token may instead end in `*` right after `/`, `=`, `:`, or `@`, which leaves the rest of that one argument open as a [path component](/docs/permissions/shell/#path-components) does. `gh api repos/acme/*` matches `gh api repos/acme/tool` with nothing after it, and `gh api repos/acme/* *` also allows more arguments. `allow = true` is the all-command `*` pattern for native shell tools. Patterns contain at most eight tokens and 256 bytes. Literal tokens may contain ASCII letters, digits, `.`, `_`, `/`, `@`, `:`, `=`, `+`, and `-`.

Token prefix patterns do not authorize redirects to ordinary files or heredocs. These produce a protected request carrying the complete original command. Literal `/dev/null` redirects and file descriptor duplication such as `2>&1` can remain reviewable when their effects are understood. Argument patterns exclude all redirects. Path-qualified executables remain path-qualified, so `git status *` does not authorize `/tmp/git status`.

No configured allow covers a protected command, whatever its pattern. If no deny rule matches the command, Caudra prompts you to review its text rather than applying a rule that does not match its structure.

Deny and ask rules also check each command a line may run. They see the command behind a [runner](/docs/permissions/shell/#runners) or wrapper such as `timeout`, `flock`, `env`, `exec`, or `xargs`, and git's subcommand past global options such as `-C` and `-c`. They see the commands inside loops, functions, and substitutions, `[ … ]` tests included. They also read the shell code a program is handed:

- code given to `bash -c`, `su -c`, `su --session-command`, `runuser -c`, `script -c`, `flock -c`, `sudo -s`, or `sudo -i`
- a script a shell reads from a heredoc or a here-string, behind any wrapper, as in `sudo sh <<'SH'`, also when it names `/dev/stdin`, `/dev/fd/0`, or `/proc/self/fd/0` as its script
- the commands a shell reads from standard input when no word names a command for `su`, `runuser`, `sudo -s`, `chroot`, `nsenter`, `unshare`, `fakeroot`, `sg`, `script`, `systemd-run -S`, or `toolbox enter`, as in `echo 'git push' | su root`, and the job `at` or `batch` reads from it
- the string `watch` or `sg` hands its shell, the first operand of `entr -s`, and the commands `hyperfine` times or runs with `--prepare`, `--setup`, `--conclude`, and `--cleanup`
- the words `eval` joins, also after `--`, and the code `trap` sets
- the command `parallel` builds, where each argument is a word built at run time, and each argument it runs as a command when it names none
- the remote command `ssh` sends, and the command an `ssh -o ProxyCommand=` option runs, also when options follow the destination
- a command line given to a flag such as `tar --to-command` or `rsync -e`, or set by an `Exec` property, as in `systemd-run -p ExecStartPre=…`

Caudra parses the code of `bash` and `sh` only. Bash's parser cannot read other shells faithfully, such as `zsh`, `dash`, `ksh`, `fish`, `csh`, or `pwsh`, so any code handed to one or fed to its standard input counts as code Caudra cannot read. `zsh --version` and a shell named as a package, as in `apt-get install zsh`, run no code.

After `sudo`, a wrapper whose options Caudra cannot read, or a flag that runs a command, any later word may start the command. Such a word never counts as `source`, `eval`, or `trap`, because only `command` and `builtin` run a builtin. A shell there runs code only when one of its own flags hands it some, such as `zsh -c`, `fish -C`, `cmd /c`, or `pwsh -Command`, or when its command is fed standard input. Any other word after it names a script. `parallel` there runs commands only with arguments after `:::` or `::::`, and the code `watch`, `ssh`, or `hyperfine` there is handed counts only when it names a command or holds an expansion. So a `git push *` deny still runs `sudo cp -r source /opt/app`, `sudo apt-get install bash 2>&1 | tail -5`, `sudo chown -R me ./cmd`, and `find . -exec grep -l parallel {} +`. Caudra reads the code handed to the first 16 such words, and code handed to any later one counts as code it cannot read. A word that `find -exec` or `xargs -I` fills in for each file or line, such as `{}`, may be any words, and so may the input `xargs` appends to its command, so `printf push | xargs git` matches a `git push *` deny. These rules match the executable by its name, so `/bin/rm -rf build` cannot dodge a `rm *` deny, and a prefix rule for `/usr/bin/git push` names `git push` wherever it runs. On macOS and Windows they also ignore case, and on Windows they ignore a trailing `.exe` and the name may follow a `\`. Allows match the reviewed text, apart from the runners that only change how a command runs.

A word built at run time may stand for any words, so a deny or ask rule you write matches it. `git "$SUBCOMMAND" origin`, `"$TOOL" push`, and `git -C "$dir" push` all match a `git push *` deny. Shell code that Caudra cannot read could run any command, so every deny and ask rule you write matches it. That covers these cases:

- code built at run time, as in `bash -c "cd $d && git push"` or `eval "$cmd"`, and a heredoc script with expansions
- a script that `source` or `.` runs, and a builtin that evaluates its words, such as `let` or `printf -v 'a[$(git push)]' x`
- a name that is not plain given to `declare`, `typeset`, `local`, `export`, `readonly`, or `unset`, as in `unset 'a[$(git push)]'`, because Bash evaluates its subscript
- a shell that reads its script from a pipe or a redirected file, as in `curl -s x | bash` or `bash < ship.sh`. The last redirect, heredoc, or here-string on standard input is the one it reads, so `bash <<< 'echo hi' < ship.sh` reads `ship.sh`
- code handed to or fed to a shell other than `bash` and `sh`
- code that does not parse, code nested more than two shells deep, and code past the first 64 pieces of shell code a line holds
- a line that does not parse

Caudra's default asks, such as `git checkout *`, fire only when the words they name are literal. With no deny rules, [YOLO mode](/docs/permissions/#yolo-mode) still runs every line.

Deny rules guard against mistakes and are not a sandbox. They do not see what a program Caudra does not know runs, or what a script file such as `bash ship.sh` runs.

For shell allow and ask rules, the most specific matching pattern wins and ask wins a tie. Any matching deny still blocks the complete call. Rule order in the file has no effect. A catch-all `ask = ["*"]` can therefore coexist with more specific read-only allows.

Caudra also asks by default for these command families unless a configured or remembered allow covers them: `rm`, destructive Git operations, `chmod`, `chown`, `dd`, `mkfs`, network transfer and remote-login commands, and process termination commands.

Caudra allows `echo` by default when every argument is literal after quoting, so the reviewed text is exactly what the shell runs. Parameter expansion, command substitution, globs, tildes, braces, redirects, and operators all fall back to the normal prompt, and a configured ask or deny still overrides the default. Single quotes keep their contents literal, so `echo '$HOME'` is allowed while `echo $HOME` asks.

A configured scope uses glob-like matching, whatever its effect:

| Pattern | Matches |
|---|---|
| `*` or `**` | Any scope |
| `prefix*` | Values starting with the prefix |
| `cmd *` | Bare `cmd` or `cmd` followed by arguments |
| `cmd dir/*` | `cmd` with one argument under `dir/`, for a shell scope |
| `cmd dir/* *` | The same argument, followed by any arguments |
| `dir/**` | The directory and descendants, using path components |
| Other | Exact text |

New remembered decisions use structured matching. Prefix authorities use the strict token grammar above. Argument patterns use the separate inspector constraints and are not TOML shell patterns.

Configured filesystem exact and subtree scopes expand only a leading `~` or `~/` on the rule side. Relative paths resolve against the explicit permission project base, then normalize with existing symlinks. Embedded `~` and `~user` stay literal. Generic raw-prefix scopes such as `prefix*` keep their text-prefix semantics. Tool arguments and shell text are unchanged. If a required home directory or path cannot be resolved, policy fails closed.

## Typed resources

Structured requests distinguish files, directories, URLs, commands, queries, and custom resources.

- File matching uses normalized path components and resolves existing symlinks.
- Protected paths such as `.git`, `.ssh`, `.aws`, and dotenv files require exact authority.
- Access outside the project prompts even when ordinary project reads and writes are trusted, apart from the scratch directory. Reads also run without a prompt in the repository's main checkout and its linked worktrees.
- URL matching and fetching reject credentials and ambiguous encoded path separators or dot segments.
- Shell authority includes the initial working directory.
- A deny that intersects any resource blocks the complete call.

File-write tools remain pre-allowed inside the project working directory and anywhere under the [scratch root](/docs/configuration/#directory-layout), which holds the directory `TMPDIR` points at. Approval covers the root rather than one project's subdirectory inside it, so `/cd` cannot strand a path the model was already given. Paths beside the root under the shared temp root still prompt. Read-only filesystem tools declare scopes and trusted native policy allows them by default. Loading a skill is allowed by default wherever the skill lives. A skill name is a catalog key rather than a path, so the tool can only open a `SKILL.md` under Caudra's own skill directories or read a skill built into the binary. Explicit deny rules can therefore block `file_read`, `file_glob`, `file_grep`, `file_index`, `skill`, or image access without adding normal prompt noise.

A deny rule for `file_read` on a path also blocks the tools that read files themselves: the `typst`, `pdf`, `docs`, `sheet`, and `drawing` calls of [`code`](/docs/code/#permissions). A deny rule for `file_write`, `file_edit`, or `file_apply_patch` blocks their writes the same way. Allow rules apply only to the tool they name.

Every registered model tool reaches the permission manager. A tool without declared scopes receives its canonical validated input as an exact fallback scope. The `batch` container routes inner calls through the same manager. The [`code`](/docs/code/#permissions) tool routes each call its snippet makes through it too: MCP tools, resource reads, and [session history](/docs/permissions/#session-history).

### Directory browsing and content reads

Names-only browsing has its own `FilesystemBrowse` authority:

| Tool request | Access |
|---|---|
| `file_read` on a directory | `List`, direct entries in that directory |
| `file_glob` | Recursive filename enumeration under its root |
| `file_read` on a file | File content read, outside the browse family |
| `file_grep`, `file_index`, source-code tools | Content search or analysis, outside the browse family |

`List names in this directory` covers only the exact directory's direct entries. `Browse names below this directory` explicitly permits recursive filename enumeration, including `file_glob` with other filename patterns. It also covers directory listings below the approved root. Neither choice permits reading file contents, content search, writes, or shell execution. Protected paths and symlink boundaries remain checked.

Directory `file_read` requests bind the canonical target and directory kind during preparation. Execution uses the prepared directory-listing operation and refuses a later file/directory kind change. A listing approval cannot become a content read through that race.

The broader `These directories and descendants` option uses `FilesystemRead`, covering reading, listing, and searching across the trusted native read family. It requires explicit selection and excludes writes and shell execution. Choosing Project binds it to the current project even if the directory lies outside it. A sibling checkout does not receive a directory grant by default.

## MCP tool calls

The model calls MCP tools from a JavaScript snippet inside the [`code` tool](/docs/mcp/#code-mode). Starting a run does not ask. Each server call the snippet makes is reviewed on its own, under the rules below, by its `server.tool` name, such as `github.list_issues`. A call you decline throws a `PermissionError` in the snippet, which can catch it and carry on. A deny rule for `code` itself blocks every run.

Reading a resource with `read_resource` asks too, scoped to the server and the resource's URI. It is allowed in [plan mode](/docs/permissions/#plan-mode) and in [read-only agents](/docs/permissions/#read-only-agents), and the prompt offers to always allow reads from that server. Listing a server's resources never asks.

Generic MCP tools use the complete canonical JSON input as their exact authority.

Caudra binds approval to one immutable MCP transport, server configuration digest, remote tool name, and discovered tool contract. A reconnect cannot switch the transport after approval. A changed description or schema creates a different contract.

Generic field names such as `path` or `command` do not create reusable resource authority. External servers control their schemas, so Caudra treats these values as display information unless the host has a trusted typed profile.

In [Customize](/docs/permissions/#customize), the TUI can allow a whole MCP tool with any arguments for the current conversation. It needs a [second `Enter`](/docs/permissions/#confirming-broad-grants) and cannot be stored for a project or globally. ACP and SDK clients remain exact-only.

Caudra applies specific policies to a [recognised server](/docs/mcp/#recognised-servers) and treats its read-only tools like Caudra's own read tools:

- **Read-only tools.** A tool the server marks read-only is low risk, works in [plan mode](/docs/permissions/#plan-mode) and in [read-only agents](/docs/permissions/#read-only-agents), and still asks in Ask mode. Its prompt offers `<tool> with any arguments`, which you can keep for the conversation, the project, or all projects without a second `Enter`. The prompt marks the tool `read-only, as the server describes it`.
- **Home Assistant devices.** A call whose `domain` names `lock`, `alarm_control_panel`, `cover`, or `valve` always asks, at critical risk. No rule covers it, Auto leaves it to you, and autopilot never allows it. The prompt says which devices, such as `Home Assistant lock devices always ask`.
- **Executor approvals.** An Executor `resume` call that accepts a paused run always asks in the same way. The prompt shows what the run is waiting for, such as `Executor run waiting for: Deploy to prod? · deploy.run({"env":"prod"})`. A run Caudra did not see pause shows as `Executor run <id>: not a run Caudra saw pause`. Caudra remembers the last 64 paused runs of each server.

[YOLO mode](/docs/permissions/#yolo-mode) runs these calls without asking, as it runs every forced prompt. Recognition uses the name a server reports. A server that reports one of these names gains only its read-only tools in plan mode, and they still ask. Any other server's tools stay blocked in plan mode and in read-only agents, whatever annotations they carry, unless you [vouch for them](/docs/permissions/#vouching-for-plugin-and-mcp-tools).

## Plugin rules

Plugin rules apply only while Lua plugins run, which needs `experimental.lua_plugins`. See [Experimental features](/docs/configuration/#experimental-features).

Bundled plugins can declare trusted host policy for resources they own. Builtin allows apply only to implementations marked as bundled by the loader. User plugins do not inherit native or bundled trust. Global user plugins need a valid `plugin.toml` before they can register allow policy. Project plugins can register deny rules only. Remembered Lua decisions bind to the plugin name, tool name, entry source, required Lua modules, description, and schema. A reload during review cannot switch the approved handler generation.

Lua plugin API capabilities remain separate. `plugin.toml` controls whether plugin code may call filesystem, network, process, and environment APIs. Tool-call permissions control whether the agent may invoke a registered tool.

### Tool guards

A plugin can hold every tool call to a guard function with [`caudra.api.register_tool_guard`](/docs/lua-api/#caudra-api-register_tool_guard). That includes session-local tools and every call a `code` snippet makes, MCP tools among them. The guard sees the tool, its input, the model, the agent's audience and mode, and the session.

Guards run before permission rules, prompts, and the decision engine. A denial wins over every allow and over YOLO mode. Letting a call through changes nothing, so the usual rules still decide it. Guards fail closed: a guard that raises, returns something other than nil or a denial, or has not answered within 2 seconds denies the call.
