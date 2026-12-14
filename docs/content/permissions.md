---
title: "Permissions"
description: "What runs freely, what asks first, TOML rules."
---

Caudra reviews a tool's action before it sends the call to the tool. Reusable decisions bind to a host-generated authority, the tool implementation, validated input, typed resources, and execution type.

Permissions control consent. They do not sandbox shell commands or external MCP processes.

## Resolution order

Caudra resolves a tool call in this order:

1. [Plugin tool guards](/docs/permissions/rules/#tool-guards) can deny the call. Their denial wins over every later step.
2. Plan-mode and executor restrictions reject prohibited operations.
3. A matching deny blocks the call.
4. A winning configured ask requires confirmation, using the shell specificity rules below.
5. Stored and configured allows cover resources independently. Every unresolved resource needs coverage.
6. Builtin command-family asks apply when no stored or configured allow covers the command.
7. Builtin and trusted-plugin policy can allow known operations.
8. Auto mode can skip an unmatched default prompt. YOLO mode can skip an ask or prompt. Neither overrides a deny rule.
9. The effective default allows, denies, or prompts.

Allows can combine across resources. A shell chain can use separate grants for `git diff *` and `git status *`. Exact-input rules still apply only to their original complete input.

## Lifetimes and authorities

Authority controls what a rule covers. Lifetime controls how long the rule remains active. The prompt and permission manager select them independently.

The default authority is narrow: an exact call, exact paths for eligible reads, or an exact shell command in its reviewed working directory. Trusted tool profiles can also offer names-only browsing, a filesystem subtree, URL prefix, command pattern, shell workdir, search provider, or whole MCP tool. Caudra does not infer these choices from names in an external tool schema.

Prompt decisions use four lifetimes:

| Lifetime | Behavior |
|---|---|
| Once | Allows only the current bound invocation |
| Conversation | Survives resume and applies to subtasks in the same root conversation |
| Project | Applies in the same canonical project directory |
| Global | Applies in every project |

Project and global rules bind to the native tool contract or MCP server authority and tool contract. A native tool's contract is its name, effect and input schema, so a reworded description keeps its approvals. Explicit filesystem family grants cover the trusted native tools described under [Typed resources](/docs/permissions/rules/#typed-resources). Replacing a tool, changing an MCP endpoint, or changing an MCP schema does not silently transfer authority.

A user-created fork starts with no conversation grants and no inherited explicit permission mode. Subtasks share the root conversation's grants and mode. `/new` also starts clean.

## Agent messages {#cross-session-messages}

The [agent messaging](/docs/messaging/) calls `messaging.send` and `messaging.publish` in the [`code`](/docs/code/#modules) tool are side effects subject to outgoing authorization. They ask, and rules match them, as the `send_message` and `publish_message` tools that run them. Rules can treat them differently, because one publication can reach many sessions and wake each of them. ReadOnly sessions cannot send or publish. Plan sessions ask before either unless [YOLO mode](#yolo-mode) is on.

Receiving has a separate policy under `[agent.messaging]`:

| `inbound` | Behavior |
|---|---|
| `auto` (default) | Automatic delivery from every agent session linked to your hub, on this machine or another one, whatever its workspace, mode, or permissions. The hub's [commission](/docs/messaging/commissions/) requests and outcomes arrive the same way. A message from a [script](/docs/messaging/programs/#messages-from-scripts) or a [webhook](/docs/messaging/programs/#webhooks-and-machine-senders) arrives only once [content screening](#screening-received-messages) finds it clean, and otherwise waits for review |
| `accept` | Automatic delivery from any session or script, on this machine or another one linked to the same hub, subject to [rate limits](/docs/messaging/#rate-limits-and-cost). Messages can start billable turns |
| `hold` | Requires local approval before delivery. The outcome of a commission this session requested still arrives on its own |
| `refuse` | Rejects incoming messages |

Project configuration may only tighten the effective policy, in the order `accept < auto < hold < refuse`. A user-controlled session setting can replace a global default, including choosing `accept` over `auto`, but cannot relax an explicit project restriction. `/messages` provides review and session policy controls. Approving held content does not approve tool actions it requests, and manual approval cannot override project refusal.

The policy treats direct messages, topic messages, and broadcasts alike. Subscriptions decide which publications reach a session at all, and the policy then decides whether each one waits for review. Rate limits are the only volume control. Two sessions that deliver to each other automatically can keep starting billable turns until you press Esc in either one. See [rate limits and cost](/docs/messaging/#rate-limits-and-cost).

The same policy limits what `messaging.read` returns from the [message history](/docs/messaging/#message-history). Under `auto`, stored messages from senders that do not qualify for automatic delivery are counted without their text. Under `hold` or `refuse`, the agent cannot read the history. Reading has no side effects, so it needs no outgoing authorization.

A [consumer group](/docs/messaging/topics/#consumer-groups) member takes only work whose message its policy would deliver automatically. Under `auto` it takes work from a script or webhook only once [content screening](#screening-received-messages) finds it clean, and without screening it leaves that work to members with `accept`. Under `hold` or `refuse` it takes none. `/groups` counts the queued work the policy skips. `messaging.complete_work`, `messaging.retry_work`, and `messaging.fail_work` report on the session's own work, and ask as the `work_assignment` tool. `messaging.work()` only reads. The reports change shared work state, so ReadOnly sessions cannot report, and Plan sessions ask first unless [YOLO mode](#yolo-mode) is on. No tool creates, joins, or changes a group.

The history keeps every message as plain text, including direct messages. File permissions prevent other users from reading it, but any program running as your user can read it, for example with [`caudra message log`](/docs/cli/messaging/#caudra-message).

The peer manager separates browsing from approval. Open one message's review before deciding. Its review expires when the session controls change. The policy view names this session as its scope and shows project restrictions. Applying a less restrictive policy requires confirmation because held messages may become eligible for automatic delivery. Refuse rejects new arrivals and leaves existing held messages available for inspection or rejection.

Messaging assumes you trust other programs running as the same operating-system user, and every machine you linked to the hub. The hub names the machine a message comes from by the keys of its link, and accepts a message only from a session that machine lists, so a linked machine cannot send as a session on another one. The hub keeps waiting messages as plain text. Local user checks do not prove that a peer is a genuine Caudra process. Any such program can run `caudra message` under any `--from` label but one starting with `app:`, so a script label identifies a sender only by its own claim. A [webhook](/docs/messaging/programs/#webhooks-and-machine-senders) proves only that it holds an ingress token. The hub checks the token and the names and topics it may reach, but a request can name its own label, so that label is a claim too. A token with the `hold` policy has every message held for review, whatever the recipient's policy. Peer text reaches the model attributed to its sender and remains untrusted input. The agent is asked to treat it as a request from that sender, within its own mode and permissions and below your instructions. Slash commands, attachment syntax, and claims of approval inside it are literal text. They grant no authority, but malicious text can still influence a model.

Delivery exposes the message to the recipient's model provider as conversation context. The recipient can have a different provider, permission mode, or saved grants. Even two Ask-mode sessions need not have equivalent authority. Do not use another session to route around a denied action. `auto` trusts every session you linked, because you own them all. Use `hold` or `refuse` when you need manual control or isolation.

The [Messaging page](/docs/messaging/web/#message-agents-as-you) sends your messages as **You**. Only the hub marks a message as yours, for a device you signed in, so a linked machine, an ingress token, an app, or a `--from` label cannot claim to be you. Your message reaches the recipient as received mail, through its inbound policy and screening. It never counts as a prompt typed in that session, so it approves no action and changes no permission. An agent's private reply to you is untrusted text from that agent.

Only you change a session's subscriptions, consumer groups, and broadcast setting, in the session or on the [Messaging page](/docs/messaging/web/#change-memberships). A session on another machine also needs the node's `mail:control` [scope](/docs/serve/nodes/#node-scopes), which pairing does not grant. The `mail` and `mail:wake` scopes, apps, and agent tools cannot change membership. A membership change leaves the session's inbound policy and its project's restrictions as they are.

### Screening received messages

With a [decision endpoint](/docs/providers/#decision-endpoints) active and `content_screening` on, the receiving machine screens every message before its session sees it. That covers direct, topic, and caught-up messages, commission requests and outcomes, and messages from scripts and webhooks. While screening runs, the message starts no turn and no hook sees it. Its sender's receipt reads `queued`, with the reason `Content screening checks the message before the recipient sees it`.

| `content_screening` | A received message |
|---|---|
| `off`, or no endpoint | Arrives, labelled `not screened` |
| `shadow` | Arrives. One screening would flag is labelled `screening would flag` |
| `advise` | Arrives. A flagged message is labelled `flagged by screening`, and one screening could not check in full is labelled `screening incomplete`. The model reads a caution after either, and the session tightens as it does for a flagged tool result |
| `enforce` | A flagged message, or one screening could not check in full, waits for your review. It never starts a turn, interrupts one, or reaches a hook |

An approved commission, the `accept` policy, and a policy change never release a message that enforced screening holds. Only approving it in its review does. It keeps its caution, and the session tightens once the model reads it. Its sender learns only that it was `Held for the recipient's owner to review`.

Under `advise` and `enforce`, a clean message from a script, a webhook, or an app that screening judges to need nothing, such as a delivery test, goes to the message history without a turn. Under `shadow` it arrives. See [Messages that need nothing](/docs/messaging/#messages-that-need-nothing).

The transcript card, the peer manager's review, and the web inbox's review show what screening found. The model reads only the caution. A machine screens each message once: a redelivery, a topic message that reaches several of its sessions, and a restart reuse the first verdict, judged under the mode in force when the message is admitted. Received messages use at most two of the engine's four screening slots. When 64 messages already wait for screening on one machine, a new one counts as not checked in full.

Group work is screened the same way before a member works on it. A machine that screened a message as mail reuses that verdict for the work it became. Under `advise`, the member works on a flagged item, the model reads the caution, and the session tightens. Under `enforce`, an item that screening flags or could not check in full is paused instead, and no member takes it until you retry it. A member under `auto` pauses work from a script or webhook the same way, in any mode, unless screening finds it clean. The session shows a notice that names the item and the reason, and `/groups` counts it as paused. `/groups retry <work>` hands it to a member with its caution.

Results of the messaging tools that carry another session's words are screened like a web page: `messaging.read` history, `messaging.show_commission` and `messaging.commissions()`, and `messaging.work()`. Under `advise` the model reads a flagged result with a caution, and under `enforce` it is withheld from the model. The topic list and session list carry no message text and are not screened.

## Permission prompts

A prompt asks one question, such as `Allow shell command?` or `Allow fetching a web page?`, and offers numbered answers. Above them it shows the request as the tool receives it. Likely secret values and URL query values are masked, and terminal controls are escaped. Commands are coloured as shell code, with the body of a heredoc in the language of the program that reads it, as described under [Markdown](/docs/markdown/#shell-code). The folder a command starts in appears when it is not the project root, and a path outside the project is marked `⚠ Outside this project`. The right edge of the title names the subagent that asks, the place in the queue, such as `1 of 3`, and how many commands of a batch need an answer.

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

The phrase between `‹` and `›` is the scope a remembered answer covers. A command offers `this exact command`, any suggested templates such as `cargo check -p <value>`, and its token prefixes from the longest to the shortest, such as `cargo test -p caudra-agent *`, `cargo test *`, and `cargo *`. A word that holds a path also offers its [folders](/docs/permissions/shell/#path-components), such as `gh api repos/acme/*`. It starts on a suggested template, else on the [derived prefix](/docs/permissions/shell/), else on the exact command. A web page starts on `this page and below`, and a file read on `this file`. `Left` broadens the scope and `Right` narrows it before you answer, and the answers change with it. Blanket grants such as `any shell command` are offered only in [Customize](#customize).

A scope that is a template [learned from earlier commands](/docs/permissions/patterns/#suggested-patterns) adds a muted line under the answers that remember it, such as `Learned from 4 similar commands. <value> is caudra-agent or caudra-ui.` The count includes the command being asked about. In a batch the line describes the focused command, and it disappears when `Left` or `Right` moves the scope off the template.

Warnings appear above the answers as `⚠` lines. They name a protected path, a line Caudra cannot check command by command, the reach of the selected scope, or a [decision engine](/docs/permissions/auto-mode/#decision-engine-advice) caution such as `⚠ May delete files (88%)`. A muted line explains an unusual reason for asking, such as `Plan mode asks before anything it can't prove read-only.` or a line starting with `Auto asked:`. Details gives the usual reason.

The answers depend on what can be remembered:

| Request | Answers |
|---|---|
| Most requests | `Yes`, `Yes, and allow ‹scope› for this conversation`, `Yes, and always allow ‹scope› in this project`, `No, and tell the agent what to do instead` |
| A broad scope while planning, or no project to bind a rule to | The same without the project answer, renumbered |
| A line Caudra cannot check command by command, such as an inline script | `Yes, run it once`, `No, and tell the agent what to do instead` |

The `No` answer opens a one-line field for guidance. `Enter` sends the guidance to the agent, and an empty field denies without it. `Esc` leaves the field without answering.

| Key | Action |
|---|---|
| `1` to `4` | Choose that answer |
| `y` / `s` / `a` / `n` | Yes, allow for this conversation, allow in this project, or No with guidance. A letter does nothing when its answer is not offered |
| `Up` / `Down`, `k` / `j` | Move the highlight |
| `Enter` | Choose the highlighted answer |
| `Left` / `Right` | Broaden or narrow the scope of the focused command |
| `Tab` / `Shift-Tab` | Focus the next or previous new command of a [batch](/docs/permissions/patterns/#per-command-scopes) |
| `<` / `>` | Broaden or narrow every new command of a batch |
| `e` | Open [Customize](#customize), or the [step-through](/docs/permissions/patterns/#step-through) when several commands need an answer |
| `?` | Open or close [Details](#details) |
| `PageUp` / `PageDown` | Scroll a prompt that does not fit |
| `Esc` | Deny from the answers or Details. Elsewhere, go back without answering |
| `Ctrl-C` | Deny |

Answers and footer keys also take mouse clicks. A click counts when the press and the release land on the same answer. An answer needs a key press made after the prompt was drawn, so a held or repeated key cannot answer a prompt you have not seen. Terminals that report key releases rearm on release, and the footer reads `Let go of the key, then press it again.` while you hold it. Some terminals never report releases. There a key rearms once it has been quiet for a second, and a held key keeps repeating, so it stays blocked. After a press too soon, the footer reads `Wait a moment, then press the key again.` Pressing a different key rearms at once on any terminal.

Hold the mouse pointer over part of a prompt for half a second and a [tooltip](/docs/quick-start/) explains it. Answers show their letter keys and what they remember. Command rows show their status and the full command when the column is too narrow to show it. Badges, tabs, Customize fields, inspector controls, and the parts of the Advanced view work the same way. A footer key shows its description when the footer had to omit it. Set `tooltips = false` under `[ui]` to turn tooltips off.

For eligible reads, the scope starts on `this file` or `these files`. This remembers the resource rather than the full input, so reading the same file with another `offset` or `limit` does not need a new grant. Exact-path search grants still constrain the search expression. The exact-call authority continues to require the complete original input. Protected paths, remote requests, plan restrictions, and unavailable persistence can limit the offered scopes and lifetimes.

The narrowest filesystem scope covers the directories the request touched. Each broader scope covers the directory above, as far as the filesystem root. `Left` selects the directory above and `Right` returns to the narrower scope. Widening changes the scope named in the answers rather than adding answers to scroll through. A scope reaching outside the repository adds `⚠ Outside this repository`. A scope that includes your home directory adds a red `⚠ Outside your home directory` and needs [confirmation](#confirming-broad-grants).

A URL scope changes one path segment at a time, so you can grant access to the section containing a page. A request for `https://example.com/path/to/sub/page` starts on `this page and below`, which covers `https://example.com/path/to/sub/page/**`. `Left` widens it through `pages under example.com/path/to/sub/` and `pages under example.com/path/` to `any page on example.com`, and `Right` narrows it toward the page. The scheme is shown only when it is not `https`. A path deeper than eight segments offers its eight deepest prefixes and the origin. A URL with no path offers the origin alone. `any public web page` reaches other origins, is offered only in Customize, and needs [confirmation](#confirming-broad-grants).

Multiple requests are queued by request ID. A subtask request cannot replace a prompt from the main agent or another subtask. `Yes` resolves only the selected request.

When policy changes, each pending request rechecks its own current policy and refreshes partial coverage. Separate grants for A and B can cumulatively settle a request needing both. Automatic settlement requires complete coverage under the current deny, ask, lifetime, and workspace restrictions. Policy is checked again before execution, so stale displayed coverage cannot authorize a call. Conversation, project, and global lifetimes limit which waiting requests can share approval.

### Customize

`e` opens Customize in place of the answers, with every scope and lifetime the request offers. On a batch, `e` opens the [step-through](/docs/permissions/patterns/#step-through) instead, and Customize opens from its Review page. `Esc` returns to where Customize was opened without answering.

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

| Field | Choices |
|---|---|
| Effect | Allow, or Deny to refuse the request once, for this project, or for all projects |
| Remember | Once, This conversation, This project, or All projects, limited to the lifetimes the chosen scope allows |
| Scope | The ladder from the main view, then `your own pattern…` and the blanket grants. A suggested template is marked `suggested` with how often it was seen, and while highlighted it adds a line saying what each slot stands for. A scope that needs [confirmation](#confirming-broad-grants) is marked `⚠ broad` |

Opened from the step-through's Review, Customize lists scopes for the whole line: these commands exactly and the blanket grants. Under Deny it offers `this exact script`.

While planning, Remember offers This project only for a scope that is not broad, and never All projects. A broad scope adds the line `While planning, broad scopes last for this conversation.` See [Plan mode](#plan-mode).

| Key | Customize action |
|---|---|
| `Tab` / `Shift-Tab` | Focus the next or previous field |
| `Up` / `Down` | Choose a scope |
| `Left` / `Right` | Switch the effect while Effect is focused, otherwise change how long |
| `Enter` | Apply, or open the field for [your own pattern](/docs/permissions/patterns/#writing-your-own-pattern) |
| `i` | Open the [argument pattern inspector](/docs/permissions/patterns/#argument-pattern-inspector) on a template |
| `v` | Show or hide the full rule the chosen scope would store |
| `?` | Open [Details](#details) |
| `Esc` | Go back without answering |

### Confirming broad grants

Some scopes reach far enough that Caudra asks again before it stores them. Choosing one adds a red line naming what the agent could then do, such as `⚠ The agent could run any shell command without asking.` For this conversation, press `Enter` again to confirm. A project or global rule needs its phrase typed exactly:

| Phrase | Scope |
|---|---|
| `ALLOW BROAD SHELL ACCESS` | Any shell command, any command in a folder, a whole program such as `cargo *`, or a pattern of your own [graded as a whole program](/docs/permissions/patterns/#writing-your-own-pattern) |
| `ALLOW OUTSIDE HOME` | A folder that takes in your home directory |
| `ALLOW DIRECTORY CHANGES` | Changes anywhere below a folder |
| `ALLOW FILE CHANGES` | Changes to the files of this request |
| `ALLOW ANY URL` | Any public web page |
| `ALLOW ANY SEARCH` | Any search query |

A whole MCP tool can be allowed for this conversation only, so it needs the second `Enter`. Scopes that reach protected files, writes outside the project, and widened [argument patterns](/docs/permissions/patterns/#argument-pattern-inspector) also need the second `Enter`. When several remembered commands need confirmation, the strongest one applies, and phrases are asked in command order. `Esc` goes back without answering.

### Details

`?` opens Details over the prompt, and `?` again closes it. `Esc` in Details denies the request. Details shows only the sections that have information to display:

| Section | Content |
|---|---|
| What will run | The full command, or what the tool asks for |
| Where | The folder or workspace it applies to |
| Why Caudra is asking | The reason, and the `Auto asked:` line when Auto left it to you |
| Already allowed | Each covered command and the rule that covers it |
| What choices 2 and 3 allow | What each remembering answer would store, scope by scope |
| Decision engine | Every [caution](/docs/permissions/auto-mode/#decision-engine-advice) with its likelihood |
| Tool | The tool and where it comes from, such as `shell (built-in)` |
| Input | The input as the tool receives it, with likely secrets masked |

A value that Caudra stores only as a fingerprint reads `a fixed value Caudra can't show`.

## Per-command scopes

When a shell line runs several commands, the prompt gives each command its own row and its own scope, and an inspector builds argument patterns. See [Command scopes and patterns](/docs/permissions/patterns/).

## Suggested patterns

Caudra learns permission suggestions from the commands you allow, and offers them as patterns in the prompt. See [Command scopes and patterns](/docs/permissions/patterns/#suggested-patterns).

## Plan mode

Selecting Plan while Build work runs does not change that work. A conflicting submission offers a choice to keep editing, queue in Plan, or stop the work first. See [Selecting Plan while work runs](/docs/queue/#selecting-plan-while-work-runs).

The [`plan` tool](/docs/tools/#plan) works only on the session's own plan. The main agent can replace it in Plan and Build, and tasks can only read it. Exact-target writes can receive scoped plan approval in either mode, but explicit denies, configured asks, and a default Deny still apply. Reading the plan needs no approval in any mode, local or remote, and a default Deny does not block it. An explicit deny rule still refuses the read, and an explicit ask rule or a forced prompt still asks. A profile can disable the tool.

A plan prompt asks `Allow reading the plan?` or `Allow changing the plan?`. It shows the path of a local plan and names a remote plan `this session's plan`.

While plan mode is active, Caudra withholds the authority that would outlive the plan. Remembered project and global rules do not apply, and allows from `permissions.toml` do not apply. Deny and ask rules still apply, because they only restrict access.

A conversation grant made while planning does apply for the rest of the plan. Approving broad shell authority for the conversation lets the agent keep exploring with scripts and searches instead of asking about each command. The grant stays with the conversation after you leave plan mode. `Yes` covers only the current call.

A narrow scope, such as this exact command or `git log *`, can also be kept for this project. Caudra stores the project rule together with a copy for this conversation, so the grant covers the rest of the plan as well as later Build work, and `/permissions` lists both. A plan in another conversation still asks, because project rules never apply while planning. A broad scope, such as `cargo *` or `any shell command`, lasts this conversation at most, and no grant made while planning lasts for all projects.

With [YOLO mode](#yolo-mode) on, plan mode skips these prompts too. YOLO approves each call once and stores no rule. Plan mode still refuses what it always refuses, such as file writes outside the plan.

Reading this project's plans and memory notes never asks, in plan mode or any other mode. The file and code tools may read the `plans/` and `memories/` directories under `…/state/caudra/projects/<project-id>/` (see [Directory layout](/docs/configuration/#directory-layout)). The allowance covers reads only, and another project's documents still ask. A symlink inside those directories cannot carry a read outside them.

Viewing, zooming, searching, and reading notes with the [`memory` tool](/docs/memory/#zoom-and-search) needs no approval either, local or remote. Writing or deleting a note goes through the normal checks.

## Read-only agents

Research tasks and `task` calls in plan mode run as read-only subagents. Only audited host tools with safe call effects are eligible, and the read-only tools of a [recognised MCP server](/docs/mcp/#recognised-servers). Other MCP and plugin tools are excluded unless you [vouch for them](#vouching-for-plugin-and-mcp-tools). When an audited `shell` is available, Caudra judges each command line rather than the tool as a whole.

A line is admitted when the classifier rules every command in it a read. `git diff`, `git log`, `git grep`, `git -C <dir> status`, `rg`, `wc -l`, `sort`, `uniq`, `cut`, `diff`, and `sha256sum` pass. Git options that only shape what is printed pass in their `=` form, such as `--format='%h %ci'`, `--date=short`, and `--since=2.weeks`. A format holding `%G` does not, because signature placeholders run gpg. The same classifier answers here and in plan mode, so a command plan mode would refuse is refused here too.

A line that does more than read is refused, and the refusal says why: a loop, a redirect that writes, `$(...)` or `$VAR`, `xargs`, inline code, or a command Caudra does not know. It also names the tool to use instead, such as `file_read`, `webfetch`, or `code`, so the agent can retry.

Where an admitted line reads decides whether it asks. It runs without asking when every path it touches resolves inside the project, the repository's main checkout and its linked worktrees, the [scratch directory](/docs/configuration/#directory-layout), or this project's plans and memory notes. Git runs without asking only inside a repository checkout, because a repository's config can run programs. A line that reads anywhere else goes through your permission rules like any other call, so it asks unless a rule allows it.

The check resolves symlinks first, so a link checked into the repository cannot carry a read outside those places without a prompt. It does not restrict which files an allowed command reads inside them.

A glob that [shell parsing](/docs/permissions/shell/) can check, such as `src/*`, is expanded the way Bash does by default before the check: `*` never crosses `/` and skips names that start with a dot. Every match must resolve inside those places, or the line asks. A glob counts only where its matches are paths to read: an operand of a file reader such as `ls`, `cat`, `head`, `wc`, `du`, `stat`, `tree`, `sort`, or `diff`, an operand after the pattern of `grep` or `rg`, or a path after `--` in a Git read, so `echo src/*` is not admitted. Expansion stops after 4096 directory entries or 1024 matches, and a glob past either limit asks.

A read-only agent's file tools read the same places without asking. A task can read the session plan with the `plan` tool but cannot replace it.

Profiles cannot relax this restriction or grant write access or the main agent's right to replace the plan.

### Vouching for plugin and MCP tools

Caudra cannot tell whether a plugin tool or the tool of an unrecognised MCP server changes anything, so plan mode and read-only agents refuse it. When you know a tool only reads, list it under `read_only` in your global `permissions.toml`:

```toml
[lookup_ticket]
read_only = true

[mcp.context7]
read_only = ["resolve-library-id", "get-library-docs"]
```

A vouch waits in `/permissions` under `Needs review · inactive` until you approve it there. After that the tool runs in plan mode and in read-only agents. It still goes through your rules: ask and deny rules apply, and a call that no rule allows still asks. `/permissions` lists approved vouches under `Read-only tools · approved`, where `Enter` revokes one.

An MCP approval covers the server as your global `mcp.toml` defines it. Editing that definition leaves the vouch inactive until you approve it again. A server that a project's `mcp.toml` defines never counts, even under the same name, and a server that only a project defines cannot be approved.

Caudra ignores `read_only` in a project's `.caudra/permissions.toml`, so a repository cannot vouch for a tool. It also ignores `read_only` on Caudra's own tools, which plan mode judges by what each call does.

## Stored rules

`/permissions` lists the conversation, project, and global rules you saved, beside builtin, configured, and plugin policy. See [Stored rules and policy](/docs/permissions/rules/).

## TOML policy

`permissions.toml` files in your config directory and in a project set allow, ask, and deny rules per tool. See [Stored rules and policy](/docs/permissions/rules/#toml-policy).

## Typed resources

Rules match files, directories, URLs, commands, queries, and custom resources, each in its own way. See [Stored rules and policy](/docs/permissions/rules/#typed-resources).

## MCP tool calls

Each MCP server call a `code` snippet makes is reviewed on its own, by its `server.tool` name. See [Stored rules and policy](/docs/permissions/rules/#mcp-tool-calls).

## Session history

A snippet in the [`code` tool](/docs/code/#search-past-conversations) can search and read stored conversations through its `history` module. Each call asks as the `code` tool to read a `session_history` resource, named by its project: the main checkout of the project, or `*` for `scope: "all"`.

- **The current project.** A built-in rule allows reading the history of the session's own project: its main checkout and verified linked worktrees. It follows `/cd`. Only the `history` module marks a read as the current project's, and the rule allows nothing else.
- **Other projects.** A search, listing, or `read()` that reaches another project, or every project, asks. The prompt offers to always allow `reads history of <project>`, or `reads history of all projects`, so later reads of that history do not ask.
- **Broad grants.** An allow for `code` with any arguments covers running snippets and never covers another project's history.
- **Modes.** History calls only read, so they are allowed in [plan mode](#plan-mode) and in [read-only agents](#read-only-agents). Where nobody can answer a prompt, such as an unattended headless run, a read of another project is denied unless a rule allows it.

History results are not redacted, so a search can return tool output that contained a secret. Consider this risk before allowing access to all projects.

## Shell parsing

Caudra parses shell lines to find each command, its working directory, and its arguments, and falls back to asking when it cannot. See [Shell parsing](/docs/permissions/shell/).

## Plugin rules

Lua plugins can declare policy for the resources they own, and tool guards can deny a call. See [Stored rules and policy](/docs/permissions/rules/#plugin-rules).

## Auto mode

Auto mode skips the prompt for calls that no rule covers, and leaves lines that need screening to the decision engine. See [Auto mode](/docs/permissions/auto-mode/).

## YOLO mode

`/yolo` and `--yolo` skip prompts after deny rules and hard restrictions have run. The status bar shows `[yolo]` while enabled, or `[!]` when the terminal is too narrow for the full label. The warning is the last chip its row hides, so a narrow terminal hides the reasoning level before it. Clicking it turns YOLO off and brings prompts back, from a task footer as well as the main one.

An explicit `/yolo` choice is stored with the root conversation. A user-created fork and `/new` start without that explicit state. `--yolo` selects YOLO at startup.

YOLO approves each call once and stores no rule, so turning it off brings back the prompts your rules do not cover. In plan mode it also skips the prompts for commands plan mode cannot prove read-only, for `messaging.send` and `messaging.publish`, and for `execution_environment`. Plan mode still refuses what it always refuses, such as file writes outside the plan.

YOLO bypasses decision-engine permission advice, Auto screening, and permission-related shell-effect checks, including in plan mode. Shell duration, content screening, tool search, skill and `code` module suggestions, goal prescreening, subagent routing, the question-tool nudge, and the [reranking features](/docs/configuration/#reranking) still follow their feature settings. An unreachable engine can still show its chip as offline. Deterministic denies and hard capability restrictions still apply.

## Autopilot

While [autopilot](/docs/autopilot/) is engaged, a delegate model decides the prompts that reach you, in Ask, Auto, and plan mode. Your rules and Auto screening run first, unchanged, and YOLO leaves nothing to decide.

The delegate may allow a call once, deny it with guidance, or leave it to you. It never stores a rule. It never allows prompts from plan mode, forced prompts, protected paths, privilege, indirect code, or lines Caudra cannot read, and it allows nothing while content screening has tightened the session. A prompt from an ask rule is not reserved, so the delegate may allow that call once. Any key or click on a card makes it yours. See [Permission prompts](/docs/autopilot/#permission-prompts) for the full table.
