---
title: "System Prompt Profiles"
description: "Create named prompt profiles without copying Caudra's dynamic prompt."
---

System prompt profiles let you change main and task prompts and choose available tools without copying Caudra's built-in prompts.

| Source | File | Profile name |
| --- | --- | --- |
| User config directory | `~/.config/caudra/system-prompts/review.md` | `review` |
| [Hub library](/docs/skills/#hub-library) on a managed machine | `hub-managed/system-prompts/review.md` in the state directory | `hub:review` |

- Use the Markdown filename without `.md`. Names allow up to 64 ASCII letters, digits, hyphens, and underscores. Caudra reserves `builtin`.
- Both versions can coexist. A bare name always selects your profile.
- Use UTF-8 files of at most 64 KiB. Unknown front matter fields or directives invalidate the profile.

## Add guidance

A plain Markdown overlay adds instructions after runtime context and before mode guidance. It keeps current tool guidance, environment details, instruction files, plugin hints, and mode text. Front matter is optional because `layout: overlay` is the default.

```markdown
---
description: Review code without modifying it
layout: overlay
---

# Review profile

Prioritize correctness bugs, regressions, and missing tests.
Do not edit files unless the user explicitly asks.
```

Plan and Build share one system prompt. Changing mode, date, or model leaves the prompt unchanged, though changing models starts a new cache. See [When Caudra rebuilds](/docs/configuration/#when-caudra-rebuilds).

Caudra sends `<system-reminder>` blocks in the conversation for both main agents and subagents.

- Reminders supply the working directory, date, model, granted mode, and mid-session instruction changes as diffs against the prompt copy.
- Only the latest reminder of each kind applies. Older blocks stay as history. Caudra repeats a reminder when its content changes or compaction summarizes the active block.
- The prompt identifies Caudra as the source of reminders, separate from user requests.

## Control the layout

Set `layout: custom` to compose the full main-agent prompt from dynamic Caudra components:

```markdown
---
description: Security-focused reviewer
layout: custom
---

{{caudra.identity}}

# Role

Act as a security-focused reviewer. Report findings before summaries.

{{caudra.context}}
{{caudra.tools}}
{{caudra.conventions}}
{{caudra.completion}}
{{caudra.plan}}
```

| Directive | Content |
| --- | --- |
| `{{caudra.default}}` | The complete current built-in prompt |
| `{{caudra.identity}}` | Resolved built-in or plugin identity |
| `{{caudra.style}}` | Tone and professional objectivity |
| `{{caudra.tools}}` | Tool rules, plugin hints, and efficient tools |
| `{{caudra.conventions}}` | Git, security, and plugin conventions |
| `{{caudra.completion}}` | Completion requirements |
| `{{caudra.context}}` | Instruction files and plugin runtime context. In a task prompt, the instruction files alone |
| `{{caudra.plan}}` | The system-reminder contract, and how plan and build mode work. Identical in both modes |

- Put each directive on a line of its own. Prefix a literal with `\`, as in `\{{caudra.tools}}`.
- Use each component at most once. Use `{{caudra.default}}` alone if you want the complete prompt.
- You can omit components. Without `tools`, `context`, or `plan`, the agent can lose guidance it relies on.

## Choose tool availability

Either layout accepts a `tools` block for native, Workcell, MCP, Lua, and plugin tools and local callbacks. The most specific matching rule wins.

```mermaid
flowchart TD
  A[Exact override] -->|No match| B[MCP server override]
  B -->|No match| C[Built-in group]
  C -->|No match| D[Profile default]
  D -->|inherit| E[Existing preferences]
```

In this example, `file_read` overrides the `files` group and `github.delete_issue` overrides `github.*`.

```yaml
tools:
  default: inherit
  groups:
    files: disabled
  overrides:
    file_read: eager
    "github.*": eager
    "github.delete_issue": disabled
```

| Field | Values | Default |
| --- | --- | --- |
| `tools.default` | `inherit`, `eager`, `disabled` | `inherit` |
| `tools.groups` | Group name mapped to `eager` or `disabled` | Empty |
| `tools.overrides` | Tool selector mapped to `eager` or `disabled` | Empty |

Omit `tools` or set `tools: {}` to keep existing loading preferences.

| Value | Effect |
| --- | --- |
| `inherit` | Use existing preferences for tools without a matching override or group |
| `eager` | Include the schema in the request or enable the module in [`code`](/docs/code/#tools-reached-from-code). MCP tools use [code mode](/docs/mcp/#code-mode) without request schemas |
| `disabled` | Omit the tool and refuse calls without asking permission or running them. Modules report the reason. History restores and MCP reconnects cannot re-enable it |

Selector rules:

- Select MCP tools as `server.tool` or `server.*` with the configured server name and original MCP tool name, not [JavaScript names](/docs/mcp/#naming-and-namespacing). You can configure selectors before connecting. Unavailable tools stay unavailable.
- Use exact registered names for plugins and custom tools. Bare custom names must exist before the profile runs.
- Invalid states, malformed or reserved selectors, duplicate keys, and unknown groups cause errors. Replace `lazy`, removed with `tool_search`, with `eager` or `disabled`.
- Arbitrary globs, custom groups, and profile inheritance are unsupported. Tool availability is separate from [background execution](/docs/sessions/background-tasks/).

### Tool groups

A group sets one rule for related tools without requiring every member to exist or load together.

| Group | Members |
| --- | --- |
| `web` | `websearch`, `webfetch` |
| `files` | `file_read`, `file_write`, `file_edit`, `file_apply_patch`, `file_glob`, `file_grep`, `file_index` |
| `source_code` | `source_code_context`, `source_code_refs` |
| `execution` | `shell`, `execution_environment` (`host` in `code`) |
| `delegation` | `task`, `task_control` |
| `support` | `batch`, `question`, `todo_write`, `plan` |
| `images` | `view_image`, `image_generate` (`image` in `code`) |
| `messaging` | `list_sessions`, `send_message`, `publish_message`, `read_topic`, `work_assignment`, `commission` (`messaging` in `code`) |

- Select `memory` and `skill` individually. A custom tool with a built-in name gains neither group membership nor special access.
- Messaging is optional and separate from support and delegation. It requires an eligible main session, peer inbound controls, and outgoing permissions.

### Restrictions and infrastructure

Profiles cannot override global or CLI restrictions, model compatibility, audience, mode, or explicit permission denials. Plan tasks stay read-only. Each call still needs permission.

| Under `default: disabled` | Tools |
| --- | --- |
| Always available | `tool_output` for truncated results and `code` for module calls. Disabling `code` invalidates the profile |
| Available where required | Task reporting and structured output |
| Require opt-in | `todo_write`, `question`, `batch`, `plan`, `memory`, `skill`, `task` |

Tool selection provides no isolation for prompt history or plugin code. Allowed shell commands, trusted plugins, and delegated tasks can do more than the profile's direct tools.

### Web researcher

Save this profile as `system-prompts/researcher.md` to enable web and support tools.

```markdown
---
description: Research online sources and report evidence
tools:
  default: disabled
  groups:
    web: eager
    support: eager
  overrides:
    todo_write: eager
---
Research the question using online sources. Cite evidence and distinguish uncertainty.
```

Remove `support` and the override for a web-only profile with just the required infrastructure.

### Main-agent scheduler

Save `system-prompts/scheduler.md` to coordinate tasks without direct file, web, or shell access.

```markdown
---
description: Coordinate specialists and track the plan
tools:
  default: disabled
  groups:
    delegation: eager
    support: eager
---
Delegate research and implementation to appropriate task profiles.
Coordinate results, maintain the todo list, and keep the session plan current.
```

| Delegation | Tool access |
| --- | --- |
| `task` without `profile` | Inherits the scheduler profile and its tool choices |
| `profile: researcher`, a coding profile, or `profile: builtin` | Uses the selected profile and worker model compatibility. CLI, config, mode, and security restrictions carry over. The parent's profile-specific limits do not |
| Nested `task` calls | Same profile rules |
| Ordinary Lua tools | Keep the current caller's policy |
| Custom or generic subagent APIs | Can only narrow the caller's access |

The [`plan` tool](/docs/tools/#plan) becomes available when the session first enters Plan. Secure plan storage requires a Unix client.

- In Plan or Build the main agent can read or replace only this session's plan, without specifying a path, reference, or session. Saving leaves approval and mode unchanged.
- `Implement` and `Clear-and-Implement` include the validated plan in the Build request without requiring file access. If Caudra cannot read the plan before switching modes or clearing the session, implementation stops and the plan remains available.

## Configure subagents

A profile can set the subagent model and thinking level without changing the main agent. A `task` call can override either for one task.

```mermaid
flowchart TD
  A[Task model] -->|Omitted| B[Profile model]
  B -->|Omitted| C[Global Subagent binding]
  C -->|Unbound| D[Parent model]
```

```markdown
---
description: Deep security analysis
layout: overlay
subagent_model: anthropic/claude-opus-5-5
subagent_thinking: high
---

Prioritize exploitable findings and concrete fixes.
```

| Profile field | Values | If omitted |
| --- | --- | --- |
| `subagent_model` | Exact `provider/model` or `chat`, `plan`, `fast`, `best` to follow that [model job](/docs/providers/#model-jobs) and its default | Global Subagent binding, then the parent's current model |
| `subagent_thinking` | `off`, `adaptive`, an effort level, or a positive token budget | Parent's thinking setting |

The `task` tool accepts these options:

| Option | Effect |
| --- | --- |
| `profile` | Defaults to the parent profile. `builtin` selects the built-in task prompt |
| `model`, `thinking` | Override the profile for one task. The main agent sets them when you ask for a [model or reasoning level](/docs/commands/#models-and-reasoning). Either one skips the exact compatibility check and snaps the level to the model |
| `mode` | Defaults to the caller's mode and cannot exceed it. A `build` request from Plan runs as `plan`. Every result reports the actual mode |

Rules for task profiles:

- The effective subagent model must support a profile's thinking setting exactly. Caudra warns and removes incompatible profiles from the task list instead of adjusting effort, limiting budgets, or converting between them. The main agent can still use the profile.
- [`plan` tasks](/docs/permissions/#read-only-agents) cannot write files. Shell commands must pass confined read-only checks. Changes require `build`. Tasks in either mode can read the session plan but cannot replace it.
- Task profiles accept overlay and custom layouts. Directives use research or general task components. `{{caudra.default}}` gives the complete built-in task prompt. Custom layouts always retain the reminder rules.
- Continuations reuse the effective profile, mode, and explicit `model` or `thinking`. Conflicting values fail. Older tasks adopt profile and mode on the first successful continuation.

For older configurations, replace the removed options:

| Old option | Change |
| --- | --- |
| `subagent_type = "research"` | `mode = "plan"` |
| `subagent_type = "general"` | `mode = "build"` |
| `model_tier` | Set standing model choices in profile front matter |
| `plugins.task.allow_model` | Remove from `caudra.toml` or `init.lua` |

### Built-in task profiles

With the [pstack skill](/docs/skills/#pstack) enabled, two more profiles appear in the task profile list:

| Profile | Does |
|---|---|
| `pstack-poteto-agent` | Writes code or runs a helper step that a poteto-mode run delegates. It loads `pstack/poteto-mode` before any work |
| `pstack-comment-sicko` | Deletes comments in a diff or a set of files, apart from a short list of exceptions such as license headers and API docs, and marks code that needs a rename or refactor instead. It never writes application code |

A same-named file in `system-prompts/` replaces a built-in profile even if the file fails to load. Setting `pstack = false` removes these profiles. Tasks naming them fail with a missing-profile error.

## Select a profile

Caudra uses an explicit CLI profile before the session's saved choice or the configured default.

| Scope | Selection |
| --- | --- |
| Config | Set `[agent]` in `caudra.toml` as below. Use `builtin` to clear an inherited default |
| Session | Press `p` in [`/system-prompt`](#inspect-the-system-prompt) to pick a profile. Switching saves the name with the session and rebuilds the prompt. The next request reads the entire conversation at full price |
| Invocation | `--system-prompt-profile` overrides both and locks the picker for this invocation. The raw SDK `--system-prompt` replaces normal prompt assembly and cannot combine with this flag |
| Hub profile | Use the full name everywhere: `system_prompt_profile = "hub:review"`, `--system-prompt-profile hub:review`, `profile: hub:review`, or `hub:review` in the picker |

```toml
[agent]
system_prompt_profile = "review"
```

Override the default for one invocation:

```bash
caudra --system-prompt-profile review
caudra --system-prompt-profile review --print "Review this change"
caudra --system-prompt-profile review prompt system
caudra --system-prompt-profile researcher tools
caudra --system-prompt-profile scheduler prompt --plan --tools
```

Profiles affect the TUI, print, SDK, ACP, prompt inspection, `/btw`, and tasks. Compaction and goal evaluation use host prompts. If a selected profile is missing or invalid, selection fails across the TUI, print, headless runs, SDK, and ACP. Choose `builtin` explicitly to reset.

### Inspect the system prompt

`/system-prompt` in the TUI shows the current prompt as sent to the provider.

| Control | Action |
| --- | --- |
| `r` | Toggle rendered Markdown and source. Both use source line numbers for headings and fenced code. Wrapped lines show the number only on the first row |
| `p` | Open the profile picker |
| Drag and release | Copy a passage without line numbers |
| `Ctrl+A` | Select everything |
| `y`, `Ctrl+C` | Copy selected text without numbers. Without a selection, `y` copies the whole source and `Ctrl+C` closes the modal |

`caudra tools` reports which tools are on and which are off. `caudra tools --schemas` and `caudra prompt --tools` show the request schemas. Inside a session, `/tools` shows a [mode-aware inventory](/docs/context/#inspect-the-active-window).

Profile content stays in the config directory. A saved [edit](/docs/configuration/#edit-a-system-prompt-profile) or a hub sync applies from the next turn in the TUI, `caudra serve`, `caudra node`, `caudra acp`, and headless runs.

- Until the next rebuild, the modal keeps the sent text with a change notice and the model receives the update as a reminder. Run `/reload` to rebuild now.
- If an active profile breaks or disappears, the session keeps the loaded version. A red `[system prompts invalid]` chip flags a load failure until the profile loads again.
