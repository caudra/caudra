---
title: "Permissions"
description: "How Caudra decides which tool calls to allow, when to ask, and what your answers cover."
---

Caudra checks each action before it sends the call to the tool. You can approve a call once, [save a rule](#permission-prompts) for similar calls, or [set policy in TOML](#toml-policy).

Permissions control consent. They do not sandbox shell commands or external MCP processes.

## Resolution order

A deny on any resource blocks the whole call, even in [YOLO mode](#yolo-mode).

```mermaid
flowchart TD
  Guards{Tool guards} -->|pass| Limits{Space, mode and executor}
  Guards -->|deny| Block[Deny]
  Limits -->|blocked| Block
  Limits -->|permitted| Rules{Matching deny?}
  Rules -->|yes| Block
  Rules -->|no| Mode{Permission mode}
  Mode -->|YOLO| Once[Allow once]
  Mode -->|Ask or Auto| Coverage{Resource checks}
  Coverage -->|all allowed| Permit[Allow]
  Coverage -->|ask required| Prompt[Ask]
  Coverage -->|unmatched| Default{Tool default}
  Default -->|deny| Deny[Deny]
  Default -->|allow| Allow[Allow]
  Default -->|prompt| Auto{Auto approves?}
  Auto -->|yes| Allow
  Auto -->|no| Ask[Ask]
```

[Tool guards](/docs/permissions/rules/#tool-guards) come from experimental Lua plugins. The [limits of a space](/docs/spaces/limits/) block tools, websites and single calls for all its agents, and no rule, approval or permission mode lifts them. Mode restrictions include [Plan mode](#plan-mode) limits on writes.

Caudra checks each resource separately. For example, separate grants for `git diff *` and `git status *` can cover one shell line that runs both commands.

1. Compare matching `ask` and `allow` rules. For shell patterns, the [most specific match wins](/docs/permissions/rules/#toml-policy). An `ask` wins a tie and requires approval. File order does not matter.
2. Apply stored and configured allows to the resources they cover. An exact-call rule requires the complete original input.
3. Check built-in policy for commands without an explicit allow. A built-in rule can require approval for a whole command family. Built-in rules and trusted plugin rules can allow known operations.

In Ask and [Auto](#auto-mode), the default applies to each resource that still lacks a decision. For example, if one command needs approval and another falls under a default deny, Caudra denies the line. A forced prompt requires approval even when an allow matches.

## Lifetimes and authorities

In a permission prompt or `/permissions`, choose what a rule covers (its authority) separately from how long it lasts (its lifetime).

| Lifetime | Where the decision applies |
| --- | --- |
| `Once` | Only the current call |
| `This conversation` | The root conversation and its subtasks, even after you resume |
| `This project` | Sessions in the same canonical project directory |
| `All projects` | Every project |

Subtasks also share the root conversation's permission mode. A fork you create and a conversation you start with `/new` inherit neither conversation grants nor an explicit permission mode.

The default authority covers one exact call, the exact paths of an eligible read, or one exact shell command in its reviewed working directory.

A trusted tool profile can offer wider scopes:

- Browse names only or access a directory tree.
- Match a URL prefix, a command pattern, or a shell working directory.
- Use a search provider or a whole MCP tool.

Project and global rules also depend on the tool contract:

| Tool | What a saved rule follows |
| --- | --- |
| Native | The tool name, effect, and input schema. Rewording the description keeps approvals. Explicit [filesystem family grants](/docs/permissions/rules/#typed-resources) cover several trusted native tools. |
| MCP | The server authority and tool contract. Changing the endpoint or schema requires fresh approval. |

Replacing a tool with one that has a different contract does not transfer its grants.

## Permission prompts

A permission prompt shows what the tool will receive and asks you to choose a numbered answer.

```text
╭ Allow shell command? ────────────────────────────────────────────────────────╮
│                                                                              │
│  cargo test -p caudra-agent permissions::structured                          │
│                                                                              │
│  ❯ 1. Yes                                                                    │
│    2. Yes, and allow ‹cargo test *› for this conversation                    │
│    3. Yes, and always allow ‹cargo test *› in this project                   │
│    4. No, and tell the agent what to do instead                              │
│                                                                              │
│  ← broader  → narrower  e customize  ? details  Esc no                       │
╰──────────────────────────────────────────────────────────────────────────────╯
```

`Yes` approves only the selected request. In answers that save a rule, `‹` and `›` enclose the scope. In this example, answer `2` also covers other `cargo test` commands in this conversation.

- To change the scope before answering, press `Left` to broaden it or `Right` to narrow it. The answers update in place.
- To deny the call, choose `No, and tell the agent what to do instead`. In the one-line field, press `Enter` to send guidance or leave it empty to deny without guidance. `Esc` returns to the answers.
- Once you use [spaces](/docs/spaces/), a line below that field shows the command that [blocks the tool in the whole space](/docs/spaces/limits/#block-a-tool-from-a-permission-prompt).
- If a broad scope in [Plan mode](#plan-mode) or a missing project prevents a project rule, Caudra omits that answer and renumbers the rest.
- If Caudra cannot check a line command by command, as with an inline script, the only choices are `Yes, run it once` and `No, and tell the agent what to do instead`.

### Read a permission request

The prompt title names the action, such as `Allow fetching a web page?`.

| Where to look | What to check |
| --- | --- |
| Right edge of the title | The requesting subagent, queue position such as `1 of 3`, and number of batch commands that need an answer |
| Request | Caudra masks likely secrets and URL query values. It highlights commands as [shell code](/docs/markdown/#shell-code) and heredoc bodies in the receiving program's language. |
| Working directory | The starting folder appears if it differs from the project root. `⚠ Outside this project` marks an external path. |
| Warnings above the answers | `⚠` marks protected paths, lines Caudra cannot check command by command, broad scopes, and [decision engine cautions](/docs/permissions/auto-mode/#permission-warnings) such as `⚠ May delete files (88%)`. |
| Muted text | An unusual reason for asking, such as `Plan mode asks before anything it can't prove read-only.` or a line starting with `Auto asked:`. [Details](#details) gives the usual reason. |

### Prompt keys and mouse controls

You can answer a permission prompt with a number, a letter, or a click.

| Key | Action |
| --- | --- |
| `1` to `4` | Choose the numbered answer |
| `y` | Approve once |
| `s` | Allow for this conversation if offered |
| `a` | Allow in this project if offered |
| `n` | Deny with guidance |
| `Up` or `k`, `Down` or `j` | Move the highlight up or down |
| `Enter` | Choose the highlighted answer |
| `Left`, `Right` | Broaden or narrow the focused command's scope |
| `Tab`, `Shift-Tab` | Focus the next or previous new command in a [batch](/docs/permissions/patterns/#per-command-scopes) |
| `<`, `>` | Broaden or narrow every new command in a batch |
| `e` | Open [Customize](#customize) or, for several new commands, the [step-through](/docs/permissions/patterns/#step-through) |
| `?` | Toggle [Details](#details) |
| `PageUp`, `PageDown` | Scroll a long prompt |
| `Esc` | Deny from the answers or `Details`. Elsewhere, go back without answering. |
| `Ctrl-C` | Deny |

Caudra accepts only a fresh key press after the prompt appears. A held key cannot answer the next prompt. Pressing a different key works immediately.

| Terminal | Footer if you press too soon | When the same key works again |
| --- | --- | --- |
| Reports key releases | `Let go of the key, then press it again.` | After release |
| Reports presses only | `Wait a moment, then press the key again.` | After one second without a press or repeat |

Answers and footer keys accept clicks. Press and release on the same answer to choose it.

Hover for half a second to see a [tooltip](/docs/quick-start/#tooltips). To disable tooltips, set `tooltips = false` under `[ui]`.

- Answers show their letter keys and what they remember.
- Command rows show their status and any command too long for the column.
- Badges, tabs, `Customize` fields, inspector controls, and parts of `Advanced` explain their function.
- Footer keys show descriptions that did not fit.

### File and URL scopes

Use `Left` and `Right` in a permission prompt to change which files or pages a saved rule covers.

| Request | Initial scope | What the scope covers |
| --- | --- | --- |
| Eligible file read | `this file` or `these files` | Exact paths allow different `offset` and `limit` values. Exact-path search grants still restrict the search expression. |
| Directory access | The directories the request touched | Each step adds the parent directory, up to the filesystem root. |
| Web page | `this page and below` | Each step removes a path segment, up to the origin. |

A scope outside the repository adds `⚠ Outside this repository`. A scope that includes your home directory adds a red `⚠ Outside your home directory` and needs [confirmation](#confirming-broad-grants).

For `https://example.com/path/to/sub/page`, the initial scope covers `https://example.com/path/to/sub/page/**`. Pressing `Left` widens it in this order:

1. `pages under example.com/path/to/sub/`
2. `pages under example.com/path/to/`
3. `pages under example.com/path/`
4. `any page on example.com`

Caudra shows the scheme only for URLs other than HTTPS. For paths deeper than eight segments, the prompt offers the eight deepest prefixes and the origin. A URL without a path offers only the origin. To include other origins, choose `any public web page` in [Customize](#customize) and confirm.

### Pending permission requests

Permission prompts from the main agent and its subtasks wait in a queue, and one never replaces another.

A grant you save can answer other waiting prompts too. Separate grants can answer one prompt together. Caudra answers a waiting prompt only when the grants cover every resource in it and no deny, ask, lifetime, or workspace restriction stops it.

The [lifetime](#lifetimes-and-authorities) determines which waiting requests can share a grant. Caudra checks policy again before execution, even if the prompt still shows earlier approvals.

### Customize

`Customize` shows every scope and lifetime available for a permission request, including blanket grants such as `any shell command`.

```text
╭ Allow shell command? · Customize ────────────────────────────────────────────╮
│                                                                              │
│  cargo test -p caudra-agent permissions::structured                          │
│                                                                              │
│  Effect     [Allow]  Deny                                                    │
│  Remember    Once  [This conversation]  This project   All projects          │
│  Scope        this exact command                                             │
│               cargo test -p caudra-agent *                                   │
│             ❯ cargo test *                                                   │
│               cargo *  ⚠ broad                                               │
│               your own pattern…                                              │
│               any command in this folder  ⚠ broad                            │
│               any shell command  ⚠ broad                                     │
│                                                                              │
│  Tab next field  ↑↓ choose  Enter apply  v advanced  Esc back                │
╰──────────────────────────────────────────────────────────────────────────────╯
```

Press `e` to replace the answers with `Customize`. For a batch, press `e` to start the [step-through](/docs/permissions/patterns/#step-through), then open `Customize` from `Review`.

| Field | Choices |
| --- | --- |
| `Effect` | `Allow` or `Deny`. You can deny once, for this project, or for all projects. |
| `Remember` | The [lifetimes](#lifetimes-and-authorities) available for the selected scope and effect |
| `Scope` | The main prompt's scopes, `your own pattern…`, and blanket grants. Only `Customize` offers blanket grants. `⚠ broad` marks scopes that need [confirmation](#confirming-broad-grants). |

Protected paths, remote requests, [Plan mode](#plan-mode), and unavailable storage can limit scopes and lifetimes. For a broad scope in Plan, the prompt says `While planning, broad scopes last for this conversation.`

From `Review`, the scopes cover the whole line. You can allow `these commands exactly` or choose a blanket grant. For `Deny`, the scope is `this exact script`.

| Key | Action in `Customize` |
| --- | --- |
| `Tab`, `Shift-Tab` | Focus the next or previous field |
| `Up`, `Down` | Choose a scope |
| `Left`, `Right` | Switch the effect in `Effect`. Elsewhere, change the lifetime. |
| `Enter` | Apply the choice or open the field for [your own pattern](/docs/permissions/patterns/#writing-your-own-pattern) |
| `i` | Open the [argument pattern inspector](/docs/permissions/patterns/#argument-pattern-inspector) on a template |
| `v` | Show or hide the full rule the scope would store |
| `?` | Open [Details](#details) |
| `Esc` | Return to the previous view without answering |

### Confirming broad grants

Before saving a broad grant, Caudra asks you to confirm what the agent could do without asking again.

A red line describes the grant, for example `⚠ The agent could run any shell command without asking.` For `This conversation`, press `Enter` again. For a project or global rule, type the matching phrase exactly.

| Scope | Confirmation phrase |
| --- | --- |
| Any shell command, any command in a folder, a whole program such as `cargo *`, or a [custom pattern with the same reach](/docs/permissions/patterns/#writing-your-own-pattern) | `ALLOW BROAD SHELL ACCESS` |
| A folder that includes your home directory | `ALLOW OUTSIDE HOME` |
| Changes anywhere below a folder | `ALLOW DIRECTORY CHANGES` |
| Changes to the files in this request | `ALLOW FILE CHANGES` |
| Any public web page | `ALLOW ANY URL` |
| Any search query | `ALLOW ANY SEARCH` |

These grants also require a second `Enter`:

- A whole MCP tool, available only for this conversation
- Scopes that include protected files
- Writes outside the project
- Widened [argument patterns](/docs/permissions/patterns/#argument-pattern-inspector)

For several commands, Caudra uses the strongest confirmation and requests phrases in command order. `Esc` goes back without answering.

### Details

Press `?` on a permission prompt to see why Caudra asks and what each answer would save.

`Details` shows only sections with information to display. Press `?` again to close it. `Esc` denies the request.

| Section | Content |
| --- | --- |
| `What will run` | The full command or the tool's request |
| `Where` | The folder or workspace |
| `Why Caudra is asking` | The reason, including `Auto asked:` when Auto needs your decision |
| `Already allowed` | Each covered command and the rule that covers it |
| `What choices 2 and 3 allow` | What each answer would save for each scope |
| `Decision engine` | Every [caution](/docs/permissions/auto-mode/#permission-warnings) and its likelihood |
| `Tool` | The tool and its source, such as `shell (built-in)` |
| `Input` | The input as the tool receives it, with likely secrets masked |

A value Caudra cannot show again appears as `a fixed value Caudra can't show`.

## Per-command scopes

For a shell line with several commands, the permission prompt gives each command [its own row and scope](/docs/permissions/patterns/).

The prompt selects a suggested template first. Without a suggestion, it selects the [derived prefix](/docs/permissions/shell/) or, if none exists, `this exact command`. The available scopes run from narrow to broad:

- `this exact command`
- [Suggested patterns](#suggested-patterns) such as `cargo check -p <value>`
- Token prefixes, longest first, such as `cargo test -p caudra-agent *`, `cargo test *`, and `cargo *`

A path within a word also offers [folder prefixes](/docs/permissions/shell/#path-components) such as `gh api repos/acme/*`. Use the [argument pattern inspector](/docs/permissions/patterns/#argument-pattern-inspector) to build a pattern for individual arguments.

## Suggested patterns

Caudra [learns templates](/docs/permissions/patterns/#suggested-patterns) from commands you allow and suggests them in permission prompts.

A muted line below the answers that save a rule explains the template, for example `Learned from 4 similar commands. <value> is caudra-agent or caudra-ui.` The count includes the current command. In a batch, the line describes the focused command. It disappears when `Left` or `Right` selects another scope.

[Customize](#customize) marks the template `suggested` and shows its count. Highlight it to see what each slot means.

## Plan mode

Selecting `Plan` changes the mode for your next submission while running `Build` work keeps its permissions.

```mermaid
stateDiagram-v2
  Build --> Pending : Select Plan during work
  state "Plan selected, Build running" as Pending
  Pending --> Pending : Keep editing
  Pending --> Waiting : Queue in Plan
  Pending --> Stopping : Stop work and submit in Plan
  Waiting --> Plan : Work finishes
  Stopping --> Plan : Work stops
  Build --> Plan : Select Plan while idle
  Plan --> Build : Select Build while idle
```

Press `Tab` in the input to switch modes. If you submit while `Build` work is still running, [the queue](/docs/queue/#selecting-plan-while-work-runs) asks how to handle that work. `Keep editing` is the default.

### Grants while planning

For actions that require Plan approval, Caudra ignores project and global allows, including allows in `permissions.toml`.

Deny and ask rules still apply. A conversation grant can cover later calls while planning and stays in effect when you return to `Build`. For example, a broad shell grant lets the agent explore with scripts and searches without asking about each command.

| Scope in a Plan prompt | Longest lifetime | What Caudra saves |
| --- | --- | --- |
| Narrow, such as `this exact command` or `git log *` | `This project` | For a project grant, `/permissions` lists both the project rule for later Build work and a conversation copy for the current plan. Another conversation still needs Plan approval. |
| Broad, such as `cargo *` or `any shell command` | `This conversation` | Only a conversation rule |

Plan prompts never offer `All projects`. [YOLO mode](#yolo-mode) skips prompts but cannot authorize a prohibited action, such as a file write outside the plan.

### Read or replace the session plan

The [`plan` tool](/docs/tools/#plan) works only on the current session's plan, in both `Plan` and `Build`.

| Action | Who can do it | Permission check |
| --- | --- | --- |
| Read | Main agent and tasks | Local and remote reads need no approval by default, even with a default deny. Explicit denies block reads. Explicit asks and forced prompts require approval. |
| Replace | Main agent only | Caudra can approve a write to the exact plan target. Explicit denies, configured asks, and a default deny still apply. |

A profile can disable `plan`. A prompt asks `Allow reading the plan?` or `Allow changing the plan?` and shows the local path or, for a remote plan, `this session's plan`.

### Project plans and memory notes

Built-in rules allow reads of the current project's plans and memory notes in every mode.

- File and code tools can read `plans/` and `memories/` under `…/state/caudra/projects/<project-id>/`. See [Directory layout](/docs/configuration/#directory-layout). The grant covers only reads. It excludes other projects and symlinks that lead outside those directories.
- The [`memory` tool](/docs/memory/#zoom-and-search) can view, zoom, search, and read notes locally or remotely without approval by default. Writes and deletions follow the normal permission checks.

## Read-only agents

Research tasks and `task` calls in Plan mode run as read-only subagents, even if a profile grants broader access.

Eligible tools include audited host tools with safe call effects and read-only tools from [recognised MCP servers](/docs/mcp/#recognised-servers). Other MCP tools and plugin tools need [your approval as read-only](#vouching-for-plugin-and-mcp-tools). Profiles cannot grant write access or let a task [replace the session plan](#read-or-replace-the-session-plan).

### Shell commands in read-only tasks

For an audited `shell`, Caudra checks what each command does before it checks where the command reads.

```mermaid
flowchart TD
  Read{Every command read-only?} -->|no| Refuse[Refuse the line]
  Read -->|yes| Paths{All paths in scope?}
  Paths -->|no or unknown| Rules[Apply permission rules]
  Paths -->|yes| Git{Git outside a checkout?}
  Git -->|yes| Rules
  Git -->|no| Builtin[Built-in read allow]
```

Plan mode uses the same classifier. A command that Plan refuses also fails in a read-only task.

| Classification | Examples |
| --- | --- |
| Read-only | `git diff`, `git log`, `git grep`, `git remote -v`, `git -C <dir> status`, `rg`, `jq`, `wc -l`, `sort`, `uniq`, `cut`, `diff`, `sha256sum` |
| Git output options in `=` form | `--format='%h %ci'`, `--date=short`, `--since=2.weeks` |
| Refused | Loops, redirects that write, `$(...)`, `$VAR`, `xargs`, inline code, unknown commands, `ps auxe` because it shows environment variables, and formats containing `%G` because signature placeholders run `gpg` |

The refusal explains why and suggests a tool such as `file_read`, `webfetch`, or `code` so the agent can retry.

The built-in read allow covers the following locations for both shell and file tools:

- The project, the repository's main checkout, and its linked worktrees
- The [scratch directory](/docs/configuration/#directory-layout)
- This project's [plans and memory notes](#project-plans-and-memory-notes)

Caudra resolves symlinks first. The check does not limit which files an allowed command reads inside these locations. Git needs a repository checkout for automatic approval because repository configuration can run programs. Elsewhere, a read asks by default.

Caudra also asks when a link can lead a command out of these locations, as in `cd link/..`, `find src -follow`, or a `diff` of folders. It asks before `git remote -v` and `git remote get-url` too, because the address of a remote can hold a token.

### Globs in read-only commands

For a [shell glob](/docs/permissions/shell/) such as `src/*`, Caudra checks every matching path before it allows a read without prompting.

Expansion follows Bash defaults. `*` skips names starting with a dot and never crosses `/`. A glob qualifies only where the command reads the matching files:

- As an operand of a file reader such as `ls`, `cat`, `head`, `wc`, `du`, `stat`, `tree`, `sort`, or `diff`
- After the search pattern in `grep` or `rg`, or the filter of `jq`
- After `--` in a Git read

For example, `echo src/*` fails this check. Caudra asks if a match resolves outside the [allowed locations](#shell-commands-in-read-only-tasks) or expansion exceeds 4,096 directory entries or 1,024 matches.

### Vouching for plugin and MCP tools

Plan mode and read-only agents refuse tools from experimental Lua plugins and unrecognised MCP servers unless you vouch for them.

Caudra cannot verify whether these tools make changes. If you know a tool only reads, add `read_only` to your global `permissions.toml`:

```toml
[lookup_ticket]
read_only = true

[mcp.context7]
read_only = ["resolve-library-id", "get-library-docs"]
```

1. Open `/permissions`.
2. Find the tool under `Needs review · inactive` and approve it.

To revoke approval, select the tool under `Read-only tools · approved` and press `Enter`.

Approval makes the tool eligible. Your ask and deny rules still apply, and a call without an allow still asks by default.

Caudra limits where you can set `read_only`.

- MCP approval covers the server definition in your global `mcp.toml`. Editing it requires new approval.
- A project definition never qualifies, even under the same name. You cannot approve a server defined only in a project.
- Caudra ignores `read_only` in a project's `.caudra/permissions.toml`, so a repository cannot vouch for tools.
- Caudra ignores `read_only` on its own tools. Plan mode checks what each call does.

## Auto mode

[Auto mode](/docs/permissions/auto-mode/) can approve unmatched calls when the tool defaults to a prompt. The decision engine screens calls that need further checks. Configured and built-in asks still require approval.

## YOLO mode

YOLO approves each call once without saving a rule, after hard restrictions, the [limits of the space](/docs/spaces/limits/) and explicit deny rules pass. To let agents work in YOLO within bounds, put their projects into a [space](/docs/spaces/) and limit what it may use and spend.

| Control | Effect |
| --- | --- |
| `--yolo` | Select YOLO at startup |
| `/yolo` | Toggle YOLO and save the choice with the root conversation |
| `[yolo]` or `[!]` | Click the status indicator in the main or task footer to turn YOLO off and restore prompts |

A narrow terminal shows `[!]` and hides the reasoning level before the YOLO warning. The warning is the last item its row hides.

YOLO skips configured asks, forced prompts, and default denies. In [Plan mode](#plan-mode), it also skips prompts for commands Caudra cannot verify as read-only, `messaging.send`, `messaging.publish`, and `execution_environment`.

| Decision engine feature | With YOLO on |
| --- | --- |
| Permission advice, Auto screening, and permission checks on shell effects | Skipped, including in Plan mode |
| Shell duration, content screening, tool search, skill and `code` module suggestions, goal prescreening, subagent routing, the question-tool nudge, and [reranking](/docs/configuration/#reranking) | Follow their feature settings |

The decision engine indicator can still show that the engine is offline.

## Autopilot

[Autopilot](/docs/autopilot/) lets a delegate model answer permission prompts in Ask, Auto, and Plan after your rules and Auto screening run.

The delegate can approve once, deny with guidance, or leave the choice to you. It never saves a rule. Any key or click on a prompt card gives you control. [YOLO mode](#yolo-mode) leaves no prompts for the delegate.

An `ask` rule alone does not prevent approval. The delegate cannot approve [reserved prompts](/docs/autopilot/#permission-prompts) for:

- Plan mode or forced prompts
- Protected paths or elevated privileges
- Indirect code or lines Caudra cannot read

While content screening has tightened the session, the delegate cannot approve any call.

## Stored rules

`/permissions` lists your saved conversation, project, and global rules alongside built-in, configured, and plugin policy. See [Stored rules and policy](/docs/permissions/rules/).

## TOML policy

Use `permissions.toml` in your config directory or project to set [allow, ask, and deny rules per tool](/docs/permissions/rules/#toml-policy).

## Typed resources

A rule matches each [resource type](/docs/permissions/rules/#typed-resources) differently, including files, directories, URLs, commands, queries, and custom resources.

## MCP tool calls

Caudra reviews each [MCP call](/docs/permissions/rules/#mcp-tool-calls) in a `code` snippet separately under its `server.tool` name.

## Shell parsing

Caudra [parses shell lines](/docs/permissions/shell/) to identify each command, working directory, and argument. If parsing fails, Caudra asks by default.

## Plugin rules

[Experimental Lua plugins](/docs/permissions/rules/#plugin-rules) can set policy for resources they own and deny calls through tool guards.

## Session history

The [`history` module](/docs/code/#search-past-conversations) in `code` checks permission by project for searches, listings, and `read()` calls on stored conversations.

History results are unredacted. A search can return secrets from tool output. Check the project scope before granting access to all projects.

Each call requests a `session_history` resource as `code`. The resource names the project's main checkout or `*` for `scope: "all"`.

| Scope | Default behavior |
| --- | --- |
| Current project | A built-in rule covers the main checkout and verified linked worktrees. It follows `/cd`. |
| Another project | The prompt offers to remember `reads history of <project>`. |
| All projects | The prompt offers to remember `reads history of all projects`. |

A saved history grant covers later reads of that history. Allowing `code` with any arguments covers running snippets, never another project's history.

History calls only read, so [Plan mode](#plan-mode) and [read-only agents](#read-only-agents) permit them. If nobody can answer, as in an unattended headless run, Caudra denies other projects' history unless a rule allows it.

## Agent messages {#cross-session-messages}

[Agent messaging](/docs/messaging/) checks permission to send a message separately from the recipient's policy for receiving it.

Outgoing rules match the tool that runs each [`code` module call](/docs/code/#modules). You can restrict publication separately because one publication can wake many sessions.

| Call | Tool for rules and prompts |
| --- | --- |
| `messaging.send` | `send_message` |
| `messaging.publish` | `publish_message` |
| `messaging.complete_work`, `messaging.retry_work`, `messaging.fail_work` | `work_assignment` for reports on the session's own work |

These calls change shared state. Read-only sessions cannot make them. Plan sessions ask first unless [YOLO mode](#yolo-mode) is on. `messaging.work()` and `messaging.read` only read and need no outgoing approval.

### Inbound policy and message history

The `inbound` setting under `[agent.messaging]` controls delivery and what `messaging.read` returns from [message history](/docs/messaging/#message-history).

Subscriptions determine which publications reach a session. The same policy then applies to direct messages, topic messages, and broadcasts, subject to [content screening](#screening-received-messages).

| `inbound` | Delivery | History |
| --- | --- | --- |
| `auto` (default) | Automatically accepts sessions linked to your hub and hub [commission](/docs/messaging/commissions/) requests and outcomes. Scripts and webhooks need a clean screening result or your review. | Counts messages from ineligible senders without returning their text |
| `accept` | Automatically accepts any session or script on this machine or another linked to the same hub | Returns message text |
| `hold` | Requires local approval except for the outcome of a commission this session requested | No access |
| `refuse` | Rejects new messages | No access |

`auto` trusts all your linked sessions regardless of machine, workspace, mode, or permissions. Use `hold` for manual control or `refuse` for isolation.

Automatic delivery can start billable turns. [Rate limits](/docs/messaging/#rate-limits-and-cost) are the only volume control. Two sessions can keep starting turns for each other until you press `Esc` in either one.

### Review messages and change policy

Open `/messages` to review held messages or change the current session's inbound policy.

- Open an individual message's review before approving or rejecting it. Browsing alone grants no approval. Changing session controls expires the review.
- Approving delivery grants no permission for actions the message requests. Manual approval cannot override a project refusal.
- The policy view shows the session and project restrictions. A session setting can replace the global default, even changing `auto` to `accept`.
- A project can only tighten policy, in this order: `accept`, `auto`, `hold`, `refuse`. Session settings cannot relax a project restriction.
- Confirm a less restrictive policy because held messages can become eligible for automatic delivery. With `refuse`, you can still inspect or reject previously held messages.

### Sender identity and message privacy

Messaging assumes you trust every machine linked to your hub and every program running as your operating-system user.

| Sender | What the recipient can verify |
| --- | --- |
| Linked session | The hub identifies the machine by its link keys and accepts only sessions that machine lists. One linked machine cannot send as a session on another. |
| [Script](/docs/messaging/programs/#messages-from-scripts) | Local user checks cannot prove a program is Caudra. Any program running as your user can run `caudra message` with any `--from` label except one starting with `app:`. The label is a claim. |
| [Webhook](/docs/messaging/programs/#webhooks-and-machine-senders) | The hub checks the ingress token and permitted names and topics. The sender proves possession of the token and chooses its own label. A `hold` token requires review regardless of recipient policy. |
| `You` on the [`Agents and topics` page](/docs/messaging/web/#message-agents-as-you) | Only the hub can mark messages from a device you signed in as yours. A linked machine, token, app, or `--from` label cannot claim that identity. |

The hub stores waiting messages in plain text. Message history also stores plain text, including direct messages. File permissions exclude other users. Any program running as your user can read the history, for example with [`caudra message log`](/docs/cli/messaging/#caudra-message).

Delivery sends the text to the recipient's model provider as conversation context. The recipient can have a different provider, permission mode, or saved grants. Even two Ask sessions can have different permissions. Do not route a denied action through another session.

Caudra identifies the sender and tells the agent to treat the message as an untrusted request. Your instructions take priority, and the recipient's mode and permissions still apply. Slash commands, attachment syntax, and approval claims are literal text and grant no authority. Malicious text can still influence the model.

Messages you send as `You` pass through inbound policy and screening like other mail. They do not count as prompts typed in that session, approve actions, or change permissions. A private reply from an agent is untrusted text.

### Subscriptions and consumer groups

Only you can change a session's subscriptions, consumer groups, or broadcast setting, in the session or on the [`Agents and topics` page](/docs/messaging/web/#change-memberships).

- For a session on another machine, the node also needs the [`mail:control` scope](/docs/serve/nodes/#node-scopes). Pairing does not grant it.
- `mail` and `mail:wake` cannot change membership. Neither apps nor agent tools can create, join, or change a group.
- Membership changes leave inbound policy and project restrictions in place.

A [consumer group](/docs/messaging/topics/#consumer-groups) member takes only work whose message qualifies for automatic delivery. `/groups` counts queued work skipped by policy.

| Member policy | Work the member can take |
| --- | --- |
| `accept` | Work from sessions, scripts, or webhooks, subject to [screening](#screening-received-messages) |
| `auto` | Work from sessions. Script and webhook work needs a clean screening result. Without screening, only `accept` members can take it. |
| `hold` or `refuse` | None |

### Screening received messages

With a [decision endpoint](/docs/providers/#decision-endpoints) active and `content_screening` enabled, the receiving machine screens incoming messages before the session sees them.

Screening covers direct, topic, and caught-up messages, commission requests and outcomes, scripts, and webhooks. While screening runs, no turn starts and no hook sees the message. The sender sees `queued` with `Content screening checks the message before the recipient sees it`.

Screening can restrict delivery further than the [inbound policy](#inbound-policy-and-message-history) allows.

| `content_screening` | Result for an otherwise eligible message |
| --- | --- |
| `off` or no endpoint | Delivers with `not screened` |
| `shadow` | Delivers with `screening would flag` if the engine would flag it |
| `advise` | Delivers with `flagged by screening` or `screening incomplete` if the check finds a problem or cannot finish. The model reads a caution and the session tightens as for a flagged tool result. |
| `enforce` | Holds flagged or incompletely checked messages for review. A held message cannot start or interrupt a turn or reach a hook. |

Only your approval in the message review releases an enforced hold. Approving a commission, choosing `accept`, or changing policy cannot release it. The sender sees only `Held for the recipient's owner to review`. After approval, the model reads the caution and the session tightens.

The transcript card, peer manager review, and web inbox review show the findings. The model sees only the caution about those findings.

Screening limits apply per machine:

- Changing `content_screening` does not screen again the messages a machine already accepted.
- If 64 messages already wait for screening, the next message counts as incompletely checked.

### Screening group work and tool results

A machine screens group work before a member starts it.

| Condition | Group work |
| --- | --- |
| `advise` flags an item | The member works on it. The model reads a caution and the session tightens. |
| `enforce` flags an item or cannot check it in full | Work pauses. No member takes the item until you retry it. |
| An `auto` member receives script or webhook work without a clean verdict | The item pauses regardless of screening mode. |

The session notice names the paused item and the reason. `/groups` counts it as paused. Use `/groups retry <work>` to give the item to a member with its caution.

Caudra screens tool results that contain another session's words like a web page. These include `messaging.read`, `messaging.show_commission`, `messaging.commissions()`, and `messaging.work()`. Under `advise`, the model reads a flagged result with a caution. Under `enforce`, Caudra withholds it. Topic and session lists contain no message text and skip screening.
