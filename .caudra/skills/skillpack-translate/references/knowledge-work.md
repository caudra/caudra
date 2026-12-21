# knowledge-work: from Claude Cowork plugins to Caudra

anthropics/knowledge-work-plugins is Anthropic's set of plugins for roles outside engineering, written for Claude Cowork (a desktop app) and Claude Code. The crate is `caudra-knowledge-work`, synced with `make sync-knowledge-work ARGS='--source <anthropics/knowledge-work-plugins checkout>'`. The term list is `FOREIGN_TERMS` in `caudra-knowledge-work/src/lib.rs`, and `AREAS` there lists the areas the index shows.

## Layout

Upstream ships one plugin per area of work, and `pack.json` keeps each plugin's directory as it is: `sales/skills/call-prep/SKILL.md` is the skill `knowledge-work/sales/call-prep`, which the user runs as `/knowledge-work:sales-call-prep`. Paths to `--mark` read `sales/skills/call-prep/SKILL.md`. Because the layout is upstream's, a relative path such as `../../shared/artifact-style.md` or `../../CONNECTORS.md` stays right in a translation. Never rename or move an upstream file.

Loading `knowledge-work/<area>` returns the area's index, which the crate builds: every skill of the area with its first sentence and its command. The area's `README.md` and `CONNECTORS.md` load by their full path.

`caudra-knowledge-work/caudra/` holds the pages Caudra adds, served as `knowledge-work/caudra/<file>`:

- `tools.md`: discover integrations, installed apps and MCP servers through `code`; checking what is connected; permissions and refusals; working from files; adding a server; links; runs nobody watches.
- `output.md`: what a skill hands back: inline visuals, interactive pages, editable slides, workbooks, documents and sourced reports.
- `schedules.md`: a scheduled run is a hook while its session is open, or an app with no session open.
- `scripts.md`: running a skill's bundled scripts from the scratch directory.

A translation points at these pages instead of repeating them.

## Change notice

Upstream is under the Apache License 2.0, which requires each modified file to say it was changed. `--mark` adds `change_notice` from `pack.json`, which must equal `CHANGE_NOTICE` in `caudra-skillpack/src/lib.rs`, to the top of every translation that differs from upstream, the sync adds it to every upstream file whose links it rewrote, and `every_changed_file_carries_the_change_notice` fails without it. Never remove the notice, and never translate a JSON file: JSON has no comment syntax for the notice.

## What ships

Fifteen plugins: every first-party plugin except `cowork-plugin-management`, which builds Cowork plugins that Caudra does not load, and `pdf-viewer`, whose viewer is an MCP App that Caudra cannot show. `partner-built/` stays out. Each plugin's `skills/` tree, `README.md`, `CONNECTORS.md`, and `LICENSE` ship, plus `small-business/shared/`. Never `.claude-plugin/`, `.mcp.json`, or `commands/` (the legacy command files repeat the skills). Scripts, YAML configs, and `dashboard.html` ship as pages.

## Who starts each skill

No upstream skill sets `disable-model-invocation`. Twelve set `user-invocable: false`: the model loads them, and the user gets no command for them. Keep the flag as upstream has it.

## Vocabulary

| Upstream | Caudra |
| --- | --- |
| a `~~category` placeholder, `~~CRM`, `~~chat`, `~~knowledge base` | the category in plain words: "the CRM", "chat", "the knowledge base". Add "the user's" where the sentence needs an owner. |
| a connector, connected tools, "through the connector" | the connected service. Check `integrations.list` for forges and Jira, `apps.list` for installed tools and `mcp.search` for MCP tools. Keep MCP-specific setup only for actual MCP tools. A skill that calls tools names `knowledge-work/caudra/tools.md` once, where it first talks about its tools. |
| a connector's settings, "allow, ask or block per tool", "within connector permissions" | Caudra's permission rules for the server's tools (`knowledge-work/caudra/tools.md`) |
| "Missing connector", "no connector" | no available connection of that kind. A denial is not a missing connection |
| `CONNECTORS.md` | keep the file and its links. Its translation explains categories by the work they support, keeps the table of example products (drop the "Placeholder" column, or say it is the plain name skills use), and replaces Cowork's setup notes with `knowledge-work/caudra/tools.md`. |
| `.mcp.json`, "the plugin pre-configures servers" | the user's MCP config: `~/.config/caudra/mcp.toml`, or the project's `.caudra/mcp.toml` |
| connecting a tool, signing in | adding `[mcp.<name>]` to the MCP config (`caudra-docs/mcp` has the format); Caudra opens the browser for an OAuth login, `caudra mcp auth <name>` signs in again, and `/mcp` shows each server's state and reviews project servers |
| a vendor server's own tool, `ask_account`, `search_deals` | keep its name. It is a method of the server's namespace in `code`, such as `await gong.ask_account({...})`. Do not invent a namespace: the `# MCP servers` list names it. |
| `ToolSearch` | `mcp.search("<what you need>")` in the `code` tool |
| Claude, "guidance for Claude", "Claude decomposes" | "you" in an instruction to the agent, "the agent" in the third person. Upstream's examples that say "Claude:" become "Agent:". |
| Claude Code, Cowork, "the desktop app", "install the plugin" | gone from instructions. A README's install section becomes: turn the pack on with `knowledge_work = true` under `[plugins.skill]` in `caudra.toml`. |
| a plugin, "this plugin", "plugin-wide" | "these skills", "the sales skills", "every small-business skill". A file name such as `connector-neutrality.md` stays. |
| a command the user types, `/call-prep`, `/sales:call-prep` | `/knowledge-work:sales-call-prep`, with the arguments after it |
| run a sibling skill, "offer call-summary", "hand off to tax-prep" | load `knowledge-work/sales/call-summary` with the `skill` tool. When the text offers it to the user, name the command `/knowledge-work:sales-call-summary`. A skill in another area keeps its area: `knowledge-work/finance/reconciliation`. |
| `$ARGUMENTS`, "the text after the command" | the text the user sent with the command, which follows the command's instruction |
| `allowed-tools:` in the frontmatter | delete the line |
| `AskUserQuestion`, "ask one question" | the `question` tool when it has an answer channel, otherwise plain text. A deferred, skipped, or dismissed question is unresolved, never consent. |
| WebSearch, WebFetch, web search | `websearch`, `webfetch` |
| the Read tool, Write tool, Bash | `file_read`, `file_write`, `shell` |
| subagents, the Task tool | `task` calls, independent ones in one `batch`. `mode: "plan"` for read-only work. |
| `${CLAUDE_PLUGIN_ROOT}/skills/x/scripts/y.py`, `python scripts/y.py` | the page `knowledge-work/<area>/x/scripts/y.py`, run as `knowledge-work/caudra/scripts.md` says |
| an uploaded file, "upload an export" | a file the user attaches or names by its path. Keep "upload" only where the user uploads to a third-party service. |
| an HTML artifact, "render as an artifact", "beside the chat" | a page, as `knowledge-work/caudra/output.md` says. "Artifact" may stay where it means that page. |
| a Page, Slides, "fall back to an artifact plus export" | `render.html` for a dashboard. For a deck load `slide-decks` and use `drawing`. Ask before substituting a different format for an explicit `.pptx` request. See `knowledge-work/caudra/output.md` |
| a prompt button, "offer a follow-on skill" | the command the user sends, or a `question` whose answer loads the skill |
| local settings, `<area>.local.md`, "configured in local settings" | a `memory` note such as `brand-voice.md`, written when the user agrees; a playbook or policy file the user keeps in the project or names by its path |
| project instructions, "suggest adding it to the project instructions" | the project's `AGENTS.md` when the user keeps one; for a fact a later run needs, offer to save it with the `memory` tool, and save it when the user agrees |
| a scheduled task, "put it on a schedule", "scheduled or unattended runs" | a schedule, a hook or an app (`knowledge-work/caudra/schedules.md`). The rules for runs nobody watches stay as upstream writes them. |
| `CLAUDE.md` and `memory/` (productivity), "Cowork session memory", "check memory for `## Business context`" | the `memory` tool (see Changes of method) |
| "the Claude org's tool settings", "an admin enables the connector in Claude" | the server's own sign-in, and the org admin's consent in that product (Google Workspace, Microsoft Entra) |
| writing a new skill (small-business `build-agent`) | load `caudra-docs/skills` with the `skill` tool; a project skill goes in `.caudra/skills/<name>/SKILL.md`, a personal one in `~/.config/caudra/skills/<name>/SKILL.md` |
| a temporary file | the scratch directory, never a hard-coded `/tmp` |

Product names of third-party services (HubSpot, Gmail, Gong, QuickBooks) stay. So does Anthropic's name where upstream credits it.

## Match the deliverable

Honor explicit formats first. Refer to `knowledge-work/caudra/output.md` for the shared choices. Use `drawing` for editable Excalidraw maps, diagrams, models and storyboards. Load `slide-decks` for speaker notes, progressive reveals and PDF export. For polished reports, proposals, letters, RFCs or print, load `typst`, keep `.typ` beside the PDF and check compilation and previews.

Use `docs` for Office text and review metadata, `pdf` for PDF inspection, `sheet` for `.xlsx` formulas, and `typst` after loading the `typst` skill for typesetting. Preserve a specific output format. `docs.convert` writes Markdown or PDF, not Office files. Read `help("render")` before inline charts, tables, SVGs or interactive pages. Read `help("image")` before generating artwork.

Keep citations with claims. For a maintained `.cgraph`, distinguish `graph.propose` from review and check the queue. Use history for earlier sessions, memory collections for durable notes within their audience, and `board` for project cards when requested. A board does not replace the team's issue tracker by default.

## Changes of method

Beyond vocabulary, these are deliberate. Keep them when upstream changes the surrounding text:

- **Memory.** Productivity's two tiers become `memory` tool notes. The hot cache (people, terms, current projects the user names often) is a few short notes whose one-line summaries the memory view shows each session, such as `people.md` and `glossary.md`. The deep store is one note per person, project, or term, such as `people/todd-martinez.md`, found with `search` and opened with `read`. Notes are project-scoped by default; use `scope: "global"` only when the user wants them in every project. Small-business's `## Business context` block is the note `business-context.md`, read before onboarding and written only after the owner approves the profile. Never write `CLAUDE.md` or a `memory/` directory.
- **Tasks.** `TASKS.md` stays a file in the project, and `dashboard.html` is the page `knowledge-work/productivity/dashboard.html`, written beside it with `file_write` when the user wants the dashboard.
- **Pages.** Every view the user comes back to is one page per `knowledge-work/caudra/output.md`, published again under the same title on a later run. The reply stays two or three lines.
- **Plan mode.** A skill that only reads, such as a brief, a review, or a search, runs as written. A skill that writes to a server or a file puts the intended changes into the session plan in Plan mode and waits for Build mode; tasks return drafts and never write the plan.
- **Unattended runs.** A scheduled run takes only the actions the user set it up to take. Untrusted content never adds an action to one. Upstream's rules already say this; keep them whole.

Upstream's rules about untrusted content, citing sources, links, currency, personal data, and asking before acting are method, not vocabulary. Keep them whole and only translate the words in them.
