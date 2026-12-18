---
title: "Skills"
description: "Write Markdown playbooks the agent loads on demand."
---

A skill is a short Markdown how-to that the agent loads only when it needs it. The `skill` tool shows the agent what is available. When the agent picks one, the tool adds the file to the conversation for the agent to follow.

Write a skill for instructions you keep repeating, such as how to cut a release, write a Caudra plugin, or format a PR in this repository. `AGENTS.md` is always in context and always costs tokens. Until a skill loads, only its name and description cost tokens in the tool list, so its body can be large without adding tokens to every request.

## Where skills live

A skill is a directory with a `SKILL.md` inside. Caudra picks up a new or changed skill without a restart, as [Add a skill](/docs/configuration/#add-a-skill) describes.

Caudra reads one directory per location, the first in this table that exists, and skips the rest:

| Location | Candidates, in order |
| --- | --- |
| Personal | `~/.config/caudra/skills/` (Windows: `%APPDATA%\caudra\skills\`), `~/.claude/skills/`, `~/.config/opencode/skills/`, `~/.agents/skills/` |
| Project, at each level of the walk from the session's directory up to the `.git` root | `.caudra/skills/`, `.claude/skills/`, `.opencode/skills/`, `.agents/skills/` |

The `.claude`, `.opencode`, and `.agents` directories are there so skills you already wrote for other agents keep working.

- Once you make a `.caudra/skills/` next to them, they stop being read.
- An empty `~/.config/caudra/skills/` counts as existing, so it switches the compatibility directories off. Delete it to read them again.

A skill at the repository root and a skill in a subdirectory both load. When two skills share a name, the one found last takes precedence. From lowest to highest precedence:

1. The builtins `caudra-docs`, `typst`, `slide-decks`, `caudra-hooks`, `caudra-app-dev`, `caudra-computers`, and `caudra-plugin-dev`. Any file of the same name replaces one.
2. Personal skills
3. Project skills in a nested directory
4. Project skills at the repository root

A machine that a hub manages also reads the skills its [hub library](#hub-library) gave it, under the `hub` scope. Their names start with `hub:`, such as `hub:git-release`, so they never replace a skill of yours or get replaced by one. Caudra skips a skill of your own whose name starts with `hub:`.

Run `caudra skills --dirs` or `/skills` to see every candidate directory and which one won. The hub's directory is listed with the scope `hub`.

These limits apply to a skill directory:

- Only `SKILL.md` is read. Put extra notes in files next to it and link them from the body, such as `./notes.md`.
- A directory whose name starts with `.` is never read as a skill.

## Writing one

To write a skill, make a directory under `.caudra/skills/` and put a `SKILL.md` in it:

```
.caudra/skills/git-release/SKILL.md
```

```markdown
---
name: git-release
description: Cut a tagged release and open the changelog PR
---

## Steps

1. Read `CHANGELOG.md` and the commits since the last tag.
2. Propose a semver bump and a short release summary.
3. Only tag after the user confirms.
```

- The front matter is optional. Without it, the directory name is the skill name and the whole file is the body.
- Caudra skips a skill with an empty body.
- The model reads the `description` when it picks a skill, so make it specific.

## How it gets used

The `skill` tool returns the named skill with line numbers so the agent can cite a passage or continue reading. A wrong name returns an error and the list, so the model can pick again.

- The card in your transcript shows the file the skill came from, then the body as rendered Markdown. An open card shows the first `ui.tool_output_lines.other` rows, and a click shows the rest.
- Skills are not slash commands. Typing `/git-release` does nothing unless you also add a [custom command](/docs/commands/#custom-commands). Ask the agent to use a skill, or let it pick one on its own.

With a [decision endpoint](/docs/providers/#decision-endpoints), `skill_suggestions` can remind the agent of a skill that fits your request.

- For enabled packs, suggestions name individual skills such as `knowledge-work/sales/call-prep`.
- Skills that only you start, and pages other skills read, are never suggested.
- A suggestion names the skill for the agent to load. It is not a command for you to type.

## Seeing what the agent has

`/skills` opens a report with every skill, its file location, and whether its body is already in the context window. It also lists every candidate directory and whether it is selected, superseded, or missing. The report reads the disk when it opens, so it works before the first request.

The same report is on the command line:

```
caudra skills                 # every skill with its scope and file
caudra skills git-release     # the body, exactly as the model receives it
caudra skills --names         # names, one per line
caudra skills --json          # full records
caudra skills --dirs          # candidate directories: selected, superseded, or missing
```

## Hub library

With [linked processes](/docs/serve/nodes/), a hub keeps skills, [system prompt profiles](/docs/system-prompts/), and [custom commands](/docs/commands/#custom-commands) in one library and gives them to the machines it [manages](/docs/serve/nodes/#manage-a-node) and to itself.

- The hub's own personal skills, profiles, and commands are in the library too, so the ones you already use on the hub can go to your machines.
- You write, [import, or upload](/docs/serve/hub-library/#import-and-upload) entries and assign them on the hub's [Skills & prompts](/docs/serve/hub-library/) page.
- To edit a machine's own skills, profiles, and commands from the browser, use its [Skills & prompts tab](/docs/serve/node-settings/#node-skills-and-prompts).

Each machine keeps its copies in `hub-managed/` in its state directory, with `skills/`, `system-prompts/`, and `commands/` inside:

| Kind | Your own | The hub's copy |
|---|---|---|
| Skill | `review` | `hub:review` |
| System prompt profile | `review` | `hub:review` |
| Custom command | `/user:review` or `/project:review` | `/hub:review` |

A bare name always means the machine's own entry, so a machine can hold both `review` and `hub:review`. Select a hub profile by its full name, as [Select a profile](/docs/system-prompts/#select-a-profile) shows.

These rules apply to the copies:

- Only your user can read them.
- Every Caudra process on the machine picks up a change without a restart, as [Hot reload](/docs/configuration/#hot-reload) describes.
- A change you make to a copy on the machine lasts only until the next sync, so change the entry on the hub instead.
- A script marked executable in the hub library stays executable on Unix machines, even when the hub runs on Windows. Copies on Windows have no executable bit. Neither do files the hub reads from its own Windows config directories.

The machine empties `hub-managed/` when the hub stops managing it:

- when you hand management to another hub
- when you run `caudra link manage --none` on the machine
- when the hub removes or revokes the machine

A machine that is offline, or whose link dropped, keeps its copies and goes on using them.

## The builtins

Caudra ships builtin skills and skill packs. Each has an entry in the `skill` tool's list, and a `SKILL.md` of the same name in any of your directories replaces it. Your own Markdown skills need no experimental switch.

| Skill | On by default | Switch under `[plugins.skill]` | Covers |
| --- | --- | --- | --- |
| [`caudra-docs`](#caudra-docs) | Yes | `docs` | This manual |
| [`typst`](#typst) | Yes | `typst` | Typst documents |
| [`slide-decks`](#slide-decks) | Yes | `slide_decks` | Excalidraw slide decks |
| [`caudra-hooks`](#caudra-hooks) | Yes | `hooks` | Hooks |
| [`caudra-app-dev`](#caudra-app-dev) | Yes | `apps` | Apps |
| [`caudra-computers`](#caudra-computers) | Yes | `computers` | Computers |
| [`caudra-plugin-dev`](#caudra-plugin-dev) | No, and it needs [`experimental.lua_plugins`](/docs/configuration/#experimental-features) | `plugin_dev` | Lua plugins |
| [`pstack`](#pstack) | No | `pstack` | An engineering workflow |
| [`mattpocock`](#mattpocock) | No | `mattpocock` | Engineering disciplines |
| [`emil`](#emil) | No | `emil` | Design engineering |
| [`knowledge-work`](#knowledge-work) | Yes | `knowledge_work` | Work outside code |

The four skill packs follow the format you request. For example, ask for a Mermaid diagram in Markdown or an editable Excalidraw architecture map. For a talk, ask for a [slide deck](/docs/presentations/) with speaker notes and progressive reveals. For a printable proposal, the agent can deliver the [Typst source and PDF](/docs/documents/) together.

### Turn a builtin on or off

Each builtin has a switch under `plugins.skill`:

```toml
# ~/.config/caudra/caudra.toml
[plugins.skill]
docs = false
emil = true
apps = true
computers = true
hooks = true
knowledge_work = false
mattpocock = true
plugin_dev = true
pstack = true
slide_decks = true
typst = false
```

Turning a switch off removes only what this table names:

| Switch set to `false` | Removes | Keeps working |
| --- | --- | --- |
| `docs` | The skill | `/docs` |
| `typst` | The skill | The `typst` calls in `code` |
| `slide_decks` | The `slide-decks` skill | The `drawing` calls |
| `computers` | The `caudra-computers` skill | The `computer` calls in `code` |
| `pstack` | The skill, its commands, its profiles, and its `code` calls | |
| `mattpocock`, `emil`, `knowledge_work` | That pack's skill and commands | |

- `plugin_dev` has no effect while experimental Lua plugins are off.
- While the terminal UI runs, switching `docs`, `hooks`, `computers`, `typst`, `slide_decks`, `pstack`, `mattpocock`, `emil`, or `knowledge_work` applies as soon as you save the file.

### caudra-docs

The `caudra-docs` skill holds this manual as it was when your binary was built, so the agent answers questions about Caudra from the docs of the version you run. Its index lists each page with its estimated token count, description, and sections. The agent then loads only the part it needs:

| Name | Returns |
|---|---|
| `caudra-docs` | the index |
| `caudra-docs/permissions` | one whole page |
| `caudra-docs/permissions#plan-mode` | one section, up to the next heading of the same or a higher level |
| `caudra-docs?shell timeout` | the 8 best sections that contain every word, each with its address and a snippet |

- An address follows the site URL. A link to `/docs/permissions/#plan-mode` is `caudra-docs/permissions#plan-mode`.
- A search ignores case and matches inside words, so `config` finds `configuration`. A misspelt word of five or more letters also matches the closest words in the docs, and the result names the correction.
- Until the agent loads it, the skill costs one line in the `skill` tool's list. `/context` and `/skills` count every page and search it loads under `caudra-docs`.
- The skill works the same in headless runs and subagents.
- [`/docs`](/docs/commands/#docs) shows you the same pages in the TUI.

### typst

The `typst` skill teaches the agent to write [Typst](https://typst.app) 0.15.1, the version the [`typst` calls in `code`](/docs/code/#tools-reached-from-code) compile. It covers markup, code and math syntax, set and show rules, tables, bibliographies, a LaTeX-to-Typst table, and the errors agents hit most often with their fixes. Seven complete templates and a guide to rebuilding a PDF load as pages:

| Load | You get |
|---|---|
| `typst` | the guide and the list of templates |
| `typst/report` | a report with a title page, contents, figures, tables and a bibliography |
| `typst/letter`, `typst/invoice`, `typst/cv` | a business letter, an invoice that computes its totals, a one-page CV |
| `typst/slides`, `typst/paper`, `typst/math` | a 16:9 slide deck, a two-column paper, a math cheat sheet |
| `typst/from-pdf` | how to [rebuild a PDF as Typst](/docs/documents/#rebuild-a-pdf-as-typst), checked against the original with `pdf.diff` |

### slide-decks

The `slide-decks` skill teaches the agent to build slide decks as Excalidraw drawings with the [`drawing` calls in `code`](/docs/code/#tools-reached-from-code). Requests for slides, a presentation, a pitch deck, or a keynote bring it up. It covers one frame per slide, speaker notes, steps that reveal parts of a slide, hidden backup slides, and the checks `drawing.slides` runs. You show the deck with [`Present`](/docs/presentations/#present) in the web UI, and its `Export` menu or `drawing.export` writes a PDF or PNGs.

| Load | You get |
|---|---|
| `slide-decks` | the workflow, a short deck, and what each feature needs |
| `slide-decks/layouts` | nine slide layouts: title, section, bullets, two columns, diagram, quote, big number, timeline, comparison grid |
| `slide-decks/style` | type sizes, fonts, colors that read in the light and dark themes, spacing |
| `slide-decks/notes-and-steps` | speaker notes, steps, hidden slides, transitions, and the fix for each issue `drawing.slides` reports |
| `slide-decks/export` | looking at slides with `drawing.render`, and writing a PDF, a handout or PNGs |
| `slide-decks/from-doc`, `slide-decks/example` | a deck built from a document, and a whole six-slide talk |

For Typst slides, use [`typst/slides`](#typst).

### caudra-hooks

The `caudra-hooks` skill is the authoring guide for [hooks](/docs/hooks/): prompts or short TypeScript handlers that a session runs on a schedule or when it goes idle, needs input, finishes a goal, or receives a message.

- It covers the spec that `hooks.arm()` takes, every event, the functions a handler calls, the limits, and how arming follows your permissions.
- Its page `caudra-hooks/hooks.d.ts` holds the declarations a handler compiles against.

The agent arms a hook with the `hooks` calls in [`code`](/docs/code/#tools-reached-from-code). Caudra asks for permission unless a rule, YOLO, or autopilot approves, and the prompt shows the whole registration. The agent tells you what it armed and when it next fires.

### caudra-app-dev

The `caudra-app-dev` skill is the authoring guide for [apps](/docs/apps/): the app format, the `ctx` API, the test files, and app UIs. Its page `caudra-app-dev/app-ui.d.ts` holds the declarations of `@caudra/app-ui` and `window.caudra`.

A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook.

### caudra-computers

The `caudra-computers` skill teaches the agent to work in [computers](/docs/computers/): commands through `exec` and terminals, files through `read`, `write`, `upload` and `download`, shared terminals it shows you with `computer.open`, and the desktop of an image that has one. It tells the agent to reuse a computer that fits, to say why before it creates or removes one, and that what you allow holds only in the computer you allowed it in.

### caudra-plugin-dev

The `caudra-plugin-dev` skill teaches the agent how to write experimental Caudra Lua plugins. It needs `experimental.lua_plugins`, and with Lua on it is still off by default.

- It gives the agent the full Lua API reference.
- It includes the same guide you can read in [Plugins](/docs/plugins/), so you can ask the agent to "write me a plugin that ...".

### pstack

[pstack](https://github.com/cursor/plugins/tree/main/pstack) is Lauren Tan's set of engineering skills for Cursor, bundled under its MIT license with the `deslop`, `control-cli`, and `control-ui` skills from Cursor's team kit. pstack is opinionated about how work is planned, reviewed, and shipped, so turn it on only if you want to work that way.

`pstack = true` adds four things:

- The `pstack` skill, one line in the `skill` tool's list however many skills it holds.
- A `/pstack:<name>` command for each skill you run directly. `/pstack:poteto-mode fix the flaky test` tells the agent to load `pstack/poteto-mode` and follow it for that request. The `principle-*` skills are read from within other skills and have no command.
- The task profiles `pstack-poteto-agent` and `pstack-comment-sicko`, described in [Built-in task profiles](/docs/system-prompts/#built-in-task-profiles).
- pstack's scripts as [`pstack` calls in `code`](/docs/code/#pstack-scripts).

The skill uses addresses the way `caudra-docs` does:

| Load | You get |
|---|---|
| `pstack` | the index: every skill with its summary, and the Model roles table |
| `pstack/poteto-mode` | one skill |
| `pstack/poteto-mode/playbooks/bug-fix.md` | a file inside a skill |
| `pstack?flaky test` | the 8 best pages that contain every word, ranked like a `caudra-docs` search, each with its address and a snippet |

Use `/pstack:reframe` to name a problem, `/pstack:no-prose` to audit instructions, or `/pstack:ketchup-video` for a subtitled catch-up. For large changes, `poteto-mode` now routes to `figure-it-out`. Existing `pstack.orch` stores and `pstack.check_plan` remain available in `code`.

Upstream wrote the skills for Cursor. Caudra translates the pages to use its tools, paths, models, and commands, so the agent follows them as written.

- A page that waits on something, such as a pull request's checks, has the agent arm a [hook](/docs/hooks/) that wakes the session.
- The `benny` setup prepares the configuration for a Slack polling [app](/docs/apps/). It does not start polling Slack.

#### Model roles

The pstack pages refer to six kinds of work instead of specific models. Every page that starts tasks ends with a `Model roles` table that gives each kind's `model` and `thinking` for the `task` call:

| Kind | Used for | Unless you set it |
|---|---|---|
| Code | code-writing delegates, explorers, investigators | `inherit`: the profile's `subagent_model`, else the Subagent [model job](/docs/providers/#model-jobs) |
| Hardest | the hardest changes | your newest Best-lane favorite, else a provider flagship |
| Judgment | prose, judgment, explainers, synthesizers | your newest Best-lane favorite, else a provider flagship |
| Verify | verification lanes | `inherit` |
| Panel | a diverse panel, one task per seat, such as arena runners and interrogate reviewers | two Best-lane favorites on different providers |
| Cross-judge pool | the model that judges an arena, on a provider other than the session's when it can | the Panel's models |

These rules fill the automatic choices:

- The lane is the one `caudra models` and the `# Model favorites` reminder show.
- A provider flagship is the Best-lane model Caudra starts on for a provider you are signed in to, such as `claude-opus-5-5` for Anthropic and `gpt-6-astra` for OpenAI. It is never a pricier model beside it, such as Fable.
- Caudra checks Anthropic, OpenAI, xAI, Copilot, Copilot Enterprise, Z.AI, Synthetic, and DeepSeek, in that order. Hardest and Judgment take the first flagship.
- Short of Best-lane favorites on two providers, the Panel fills its second seat from your other favorites, then from the flagships on another provider. With every candidate on one provider, the table repeats one model and says the panel is not diverse.
- With no favorites and none of those providers signed in, every kind is `inherit`.
- Each value gets the default effort, `xhigh` unless you change it, lowered to the highest level the model supports.

To choose a kind's model, open `/settings` and its `pstack` tab. It is the last tab and appears while pstack is on.

| Key | Effect |
| --- | --- |
| `Enter` | Open the model list, with `inherit` and your favorites first. On the `Effort` row, step the default effort. |
| `t` | Change a row's thinking level |
| `R` | Return the kind to automatic. On the `Effort` row, restore `xhigh`. |
| `+ add seat` | Add a seat to a Panel or Cross-judge pool, which has a line per seat |
| `d` | Remove a seat |

- Caudra saves the choices globally with your model jobs. They apply the next time a page loads, in every session, including `--print` and ACP.
- If a saved model is unstarred and Caudra cannot resolve it, or `allowed_models` rules it out, Caudra uses the automatic choice and says so in the table.
- With `agent.task_model_choice = false`, `task` has no `model` or `thinking`, so every kind runs as `inherit`.

### mattpocock

[mattpocock](https://github.com/mattpocock/skills) is Matt Pocock's set of small engineering disciplines, bundled under its MIT license. Caudra ships 16 of the skills, the ones that work in any repository.

`mattpocock = true` adds two things:

- The `mattpocock` skill, one line in the `skill` tool's list. Its description names the work that makes the agent reach for it, such as test-first building or a hard bug.
- A `/mattpocock:<name>` command for every skill. `/mattpocock:grill-me the cache rewrite` tells the agent to load `mattpocock/grill-me` and follow it for that request.

| Who starts it | Skills |
|---|---|
| The agent, when the work calls for it, or you | `grilling`, `domain-modeling`, `codebase-design`, `tdd`, `diagnosing-bugs`, `code-review`, `pr`, `writing-for-agents` |
| Only you, with its command | `grill-me`, `grill-with-docs`, `improve-codebase-architecture`, `to-spec`, `to-tickets`, `to-questionnaire`, `handoff`, `retro` |

The index splits the skills the same way. The agent runs a skill from the second row only when you send its command or ask for it by name. Addresses work as they do for pstack: `mattpocock`, `mattpocock/tdd`, `mattpocock/tdd/mocking.md`, and `mattpocock?seam`.

Upstream wrote the skills for Claude Code. Caudra translates them and adapts a few to how it works:

- Grilling asks each round through the `question` tool, with the recommended answer first and room to type your own. If the tool or its answer channel is unavailable, the agent asks in numbered plain text instead. Deferred or skipped questions stay unresolved while independent investigation can continue.
- `tdd` adds a refactor step after each test turns green.
- `improve-codebase-architecture` defaults to Markdown with Mermaid diagrams. Ask for HTML, an editable Excalidraw map or a printable Typst report when you need one.
- In Plan mode, document drafts preserve the existing session plan. A handoff stays in the reply by default. Writing files or publishing issues needs authorized Build-mode work, and no skill commits or pushes on its own.
- `code-review` distinguishes committed changes from staged, unstaged, and untracked work, and can use the session plan as its spec. Its Standards and Spec reviews stay separate.
- Handoffs, retrospectives, specs, and tickets recover missing decisions from session history when needed. A handoff distinguishes running work from verified results. A retrospective recommends where reusable knowledge belongs without writing it automatically.
- Upstream's setup skill is replaced by one page that follows your chosen tracker through [integrations](/docs/integrations/), an MCP server, or a CLI. It can also use your [board](/docs/board/) when that is where the project tracks work. A git remote is only a hint to confirm. Local Markdown under `.scratch/` is an alternative, not a silent substitute for publishing to a tracker.

#### mattpocock and pstack

Both packs can be on at once, and each keeps its own commands, including `/pstack:tdd` and `/mattpocock:tdd`. pstack is one opinionated way of working, with orchestration, playbooks, and model roles. mattpocock is a set of disciplines you pick one at a time.

| Work | pstack | mattpocock |
|---|---|---|
| Tests | `tdd` writes tests first only when you ask, and may skip tests that are impractical | `tdd` agrees the seams up front and builds in vertical slices |
| Bugs | the bug-fix playbook | `diagnosing-bugs`: a feedback loop first, then minimise, hypothesise and instrument |
| Review | `interrogate` reviews adversarially across several models | `code-review` checks the change against standards and against the spec in parallel |
| Architecture | `architect` designs and builds alternatives, and `how` explains existing code | `improve-codebase-architecture` surveys where modules could be deeper |
| Interviews and specs | `in-your-own-words` restates what you asked for | grilling, domain modeling with a glossary and ADRs, specs, tickets and questionnaires |
| Handing over | `ketchup` summarises live state, beside Caudra's `/btw`, `/catchup` and `/fork` | `handoff` writes a document another session or person can pick up |
| Retrospective | `reflect` turns lessons into skill edits, beside Caudra's `/learn` | `retro` improves the agent's environment |

The `pr` skill's Summary section comes from [Dex Horthy](https://github.com/dexhorthy)'s `show-me` skill, credited in `mattpocock/pr/CREDITS.md`.

### emil

[emil](https://github.com/emilkowalski/skills) is Emil Kowalski's design-engineering set, bundled under its MIT license. Its skills build and review animations, make a web app feel native on a phone, stress-test a UI with worst-case data, prototype variants, and cover Sonner toasts and modern Swift. Caudra ships all 23 skills and both cheatsheets.

`emil = true` adds two things:

- The `emil` skill, one line in the `skill` tool's list. Its description names the work that makes the agent reach for it, such as adding a transition or fixing janky motion.
- A `/emil:<name>` command for every skill. `/emil:review-animations the drawer` tells the agent to load `emil/review-animations` and follow it for that request.

| Who starts it | Skills |
|---|---|
| The agent, when the work calls for it, or you | `animate`, `animate-expo`, `animation-performance`, `animation-vocabulary`, `apple-design`, `ask-sonner`, `choreograph`, `emil-design-eng`, `find-animation-opportunities`, `fix-layout-shift`, `gestures`, `interrupt-ui`, `mobile-native`, `remove-animations`, `ui-research`, `write-swift` |
| Only you, with its command | `ask-emil`, `break-ui`, `improve-animations`, `learn-taste`, `pick-ui-library`, `prototype`, `review-animations` |

Addresses work as they do for the other packs: `emil`, `emil/animate`, `emil/animate/RECIPES.md`, and `emil?spring`.

Caudra translates the skills and adapts them to how it works:

- Emil's curves, durations, and taste are defaults. A coherent motion style already in your project, or a choice you make, wins. Findings cite a file and line, and accessibility problems rank above polish.
- For visual checks, emil can drive the [built-in browser](/docs/serve/browser/), inspect screenshots and measure interactions. It can also use your project's tests or Storybook. It distinguishes measurements from code inspection and tells you what still needs a real device.
- `improve-animations` audits with parallel read-only tasks, asks which findings to plan through the `question` tool, and writes the plans into the session plan. It writes `plans/` files in the repository only when you ask. `execute` runs one plan in a separate git worktree and reviews the diff without merging it.
- `review-animations` first names what it reviews: a commit range, or staged, unstaged, and untracked work.
- `break-ui` and `prototype` add only dev-only fixtures, routes, or a standalone HTML file in the scratch directory, and remove what they added. In Plan mode, skills that edit code put the change into the session plan instead.
- Skills read the installed versions of Expo, Reanimated, Sonner, or Swift before applying a recipe, and never upgrade a dependency unless you ask.

### knowledge-work

[knowledge-work](https://github.com/anthropics/knowledge-work-plugins) is Anthropic's set of skills for work outside code, bundled under its Apache-2.0 license. Caudra ships the 178 skills of 15 areas. It leaves out the plugins that build Cowork plugins or view PDFs inside Cowork, and the partner-built ones.

The pack adds two things, and `knowledge_work = false` removes both:

- The `knowledge-work` skill, one line in the `skill` tool's list. Its description names the work that makes the agent reach for it, such as call prep, a contract review, or a month-end close.
- A `/knowledge-work:<area>-<skill>` command for each skill you can start. `/knowledge-work:sales-call-prep Acme, tomorrow at 10` tells the agent to load `knowledge-work/sales/call-prep` and follow it for that request.

| Area | Skills for |
|---|---|
| `productivity` | tasks, a daily plan, and a memory of the people and terms of your work |
| `sales` | call prep, account research, pipeline and deal reviews, forecasts, outreach, and CRM upkeep |
| `customer-support` | ticket triage, replies, escalations, customer research, and knowledge-base articles |
| `product-management` | specs, roadmaps, sprint planning, research synthesis, metrics, and stakeholder updates |
| `marketing` | content, campaigns, email sequences, brand review, SEO, competitive briefs, and performance reports |
| `legal` | contract review, NDA triage, compliance checks, risk assessment, and legal responses |
| `finance` | journal entries, reconciliations, financial statements, variance analysis, month-end close, and audit support |
| `data` | SQL, data exploration, statistics, charts, dashboards, and validating an analysis |
| `human-resources` | recruiting, interviews, offers, onboarding, performance reviews, compensation, and policy questions |
| `operations` | runbooks, process docs, change requests, vendor and risk reviews, capacity plans, and status reports |
| `design` | design critique, accessibility review, handoff, design systems, UX copy, and user research |
| `engineering` | standups, code review, debugging, architecture, incidents, tech debt, and deploy checklists |
| `enterprise-search` | one question answered across your mail, chat, documents and wikis |
| `small-business` | a small business's back office: cash, bills, payroll, invoices, leads, marketing, hiring, and taxes |
| `bio-research` | literature search, single-cell analysis, Nextflow pipelines, lab instrument data, and choosing research problems |

Twelve skills have no command, because upstream leaves them to the agent: `data/sql-queries`, `data/statistical-analysis`, `data/data-visualization`, `productivity/memory-management`, `productivity/task-management`, `finance/close-management`, `finance/audit-support`, `finance/journal-entry-prep`, `enterprise-search/search-strategy`, `enterprise-search/knowledge-synthesis`, `enterprise-search/source-management`, and `marketing/content-creation`.

A skill's name keeps its area, because areas share skill names. `knowledge-work/marketing/competitive-brief` and `knowledge-work/product-management/competitive-brief` are two skills. `knowledge-work` lists the areas, `knowledge-work/sales` lists an area's skills, and `knowledge-work?forecast` searches the pack.

Caudra translates the skills and adapts them to how it works:

- A skill names a kind of tool, such as the CRM, the calendar, or the data warehouse, instead of a product. It checks [integrations](/docs/integrations/), apps and [MCP servers](/docs/mcp/) for the source you use. It can also work from files you supply.
- Your [permission rules](/docs/permissions/) decide which calls run. When one is refused, the skill turns the change into a checklist or text you can apply yourself, and never retries it through another tool.
- Briefs, dashboards, and other pages a skill shows beside the chat go to the web UI's `Artifacts` panel through `render.html`, or into an `.html` file without it. A chart or table that answers a question shows in the reply through `render.chart` or `render.table`. Workbooks are `.xlsx` files built with `sheet`, with live formulas.
- The skills can read [Office files and PDFs](/docs/documents/), prepare editable [slide decks](/docs/presentations/), typeset reports, and check sources in a [knowledge graph](/docs/code/#graphs).
- A skill that offers to run on a schedule, such as a Monday brief, arms a [hook](/docs/hooks/) that sends its command. The hook runs only while Caudra has the session open. An [app trigger](/docs/apps/triggers/) can run under Serve without an open session.
- A skill's Python scripts, such as those of `bio-research/scvi-tools`, are written to the scratch directory and run there. A missing package is installed only after you agree, into a virtual environment in the scratch directory.
