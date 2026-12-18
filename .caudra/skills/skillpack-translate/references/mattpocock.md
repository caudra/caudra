# mattpocock: from Claude Code to Caudra

mattpocock/skills is written for Claude Code and the harnesses skills.sh installs into. The crate is `caudra-mattpocock`, synced with `make sync-mattpocock ARGS='--source <mattpocock/skills checkout>'`. `caudra-mattpocock/pack.json` lists the skills Caudra ships, each flattened from `skills/<bucket>/<name>` to `skills/<name>`, so a path to `--mark` reads `skills/tdd/SKILL.md`. The term list is `CLAUDE_TERMS` in `caudra-mattpocock/src/lib.rs`. `CODE_MODULES` beside it lists the `code` modules whose `help` the pages read; check a new one against `help()` in Caudra before adding it.

`caudra-mattpocock/caudra/` holds pages Caudra adds, served as `mattpocock/caudra/<file>`. `issue-tracker.md` is the one page `to-spec`, `to-tickets`, `code-review`, and `pr` share for publishing and fetching issues, board cards, and pull requests, in place of upstream's setup skill.

## What ships

Only skills that are high quality and generically useful: the stable `engineering/` and `productivity/` buckets, minus the author's router and setup skills (`ask-matt`, `setup-matt-pocock-skills`), thin or redundant ones (`implement`, `implement-spec`, `research`, `wait-what`), and narrow ones (`prototype`, `wizard`, `triage`, `wayfinder`, `teach`). Never `misc/` (frozen upstream) or `in-progress/` (beta upstream). Adding a skill is a `pack.json` edit, then a sync. Every skill a shipped page loads must ship too; the check fails otherwise.

## Tools

| Claude Code | Caudra |
| --- | --- |
| "Call the Skill tool with X" | load `mattpocock/X` with the `skill` tool and follow it. "Twice, for A and B" loads both. |
| `/x`, the user types it | `/mattpocock:x` |
| a sub-agent, "spawn sub-agents in parallel" | a `task`, with independent parallel calls in `batch`. One that only reads or reviews gets `mode: "plan"`. |
| "with a fresh context window" | a new `task` call, never a resumed `task_id`, so its brief is all it knows |
| a background agent, "don't block on it" | `background: true`; its report arrives by itself |
| `AskUserQuestion`, "ask in one exchange" | one `question` call when available with an answer channel, otherwise plain text |
| session logs on this machine | `history.search` and `history.read` in `code` |
| `disable-model-invocation: true` | keep it in the frontmatter: the index lists the skill under "Skills the user runs" |
| `argument-hint` | keep it: it becomes the `/mattpocock:<name>` command's argument hint |
| a headless browser script (Playwright, Puppeteer) | the `browser` module of `code` when available, which the user watches; `browser.handoff` for a step only the user can do. A script stays the choice for a loop that reruns unattended. |
| the OS temp directory, `$TMPDIR` else `/tmp`, `%TEMP%` | the scratch directory |
| a user-invoked skill (in `writing-for-agents`) | an ordinary project command at `.caudra/commands/<name>.md`, invoked as `/project:<name>`, or a user command as `/user:<name>`. Builtin packs separately expose user-only pages through their namespaced commands and index. |

## Grilling

Upstream deliberately asks grilling rounds in plain chat text. Caudra asks them through `question`, by our choice: one call per round, one question per frontier decision, the recommended answer as the first option ending in "(Recommended)", and other options only for genuine alternatives, since the tool always lets the user type their own answer. Use numbered plain text only when the tool is unavailable or has no answer channel, not merely because the frontend is headless. Every other interview step (seams in `tdd` and `to-spec`, the fixed point in `code-review`, the breakdown in `to-tickets`, the send in `to-questionnaire`) uses this capability rule too.

Deferred, skipped, or dismissed answers leave their decisions unresolved. Continue independent work without guessing or re-asking a pending question. End the turn when only blocked work remains. `grilling` looks up the facts a round needs before asking it, with direct tools, source intelligence, `history`, or a new plan-mode `task` for substantial exploration. As upstream now does, it never asks the rest of the frontier while an exploration runs, because those questions could change while the user answered them.

## The issue tracker

Upstream's `/setup-matt-pocock-skills` prerequisite goes: a line saying the tracker "should have been provided" becomes a link to `caudra/issue-tracker.md`. Project instructions are authoritative; the git remote is only a hint to confirm. Choose transport separately, by what the session can reach, never by frontend: the user's saved integrations (`integrations` in `code`, GitHub, GitLab, Gitea, Forgejo, Codeberg, Jira), MCP capabilities discovered through `code`, the project's CLI, Caudra's board (`board` in `code`, the user's personal kanban, never a team tracker), or authorized persistent local Markdown. Integration writes and board writes ask permission and are refused in Plan mode; a timed-out integration write may have taken effect. Never invent an MCP tool or require a server. Labels upstream applies unconditionally (`ready-for-agent`) apply only when the project names them. Publishing tickets does not authorize implementing them. The page also says how to read, open, and update a pull request; opening one is publication, and pushing its branch is a separate authorization.

## Changes of method

Preserve the user's format and the project's ADR and glossary conventions. Use Mermaid for simple Markdown flows and `drawing` for an editable Excalidraw architecture map or domain model. Route a design presentation to `slide-decks` and a polished report, proposal or printable RFC to `typst`. Neither replaces the tracker entry or authorizes publication.

Beyond vocabulary, these are deliberate. Keep them when upstream changes the surrounding text:

- `tdd`: a **refactor on green** step after each slice, kept to that slice; cross-module restructuring stays with `code-review`.
- `improve-codebase-architecture`: default to Markdown with Mermaid in the reply. Honor requests for an editable map or printable report. Use `HTML-REPORT.md` only for requested HTML.
- `diagnosing-bugs`: a UI loop drives the dev server through `browser` when available, and `browser.handoff` gives the user a tab for a login, 2FA, or captcha. A human in the loop is driven through `question`. Terminal steps run either in a computer terminal shared with the user (`caudra-computers`, `computer.open`) when a clean Linux machine reproduces the bug, or through the HITL script in the user's own terminal, which they run and paste back, since Caudra's shell has no terminal for them. Earlier sessions' attempts found through `history` are leads to re-check, and cleanup closes the tabs, terminals, and computers the loop opened.
- Writing a glossary, an ADR, a questionnaire, a spec, or tickets needs Build mode; in Plan mode it goes into the session plan with the `plan` tool.
- Plan drafts preserve existing content and are written only by the main agent; tasks return drafts. A Plan-mode handoff stays in the reply by default. Publication re-reads the draft and needs authorization, not just a mode switch.
- `grilling` and other interviews respect question deferral and available answer channels. Diagnosis accepts structured user-reported observations, including runs the user already performed, as well as command-based reproduction. Label reported evidence separately from independent verification. A hypothetical assessment does not authorize execution. Load the HITL template as a page before writing a Build-mode copy.
- `code-review` reviews upstream's scope (`git diff --merge-base <fixed-point>` plus untracked files), narrowed to committed or uncommitted work only on request, takes a pull request's base as the fixed point, and supplies the same scope record to both read-only tasks through `batch`. Explicit specs win; the current session plan is a spec source too. Validate findings before reporting, retaining separate Standards and Spec axes.
- Handoffs, retrospectives, specs, and tickets use targeted history recovery only when needed. Read `help("history")`, search, then read returned item references. History establishes prior decisions, not current file state.
- Put current work in the plan/handoff, reusable project-local knowledge in memory, shared conventions in `AGENTS.md`, procedures in skills, and team artifacts in docs or the tracker. Search existing knowledge before proposing duplicates; retro recommends rather than applies changes. Reviewers need enough surrounding source to validate findings, and implementation still follows project standards.
- Use available source intelligence for relevant exploration and seam decisions, with file-search fallback and graph counts treated as lower bounds. Terminal diagrams use supported flowcharts/state diagrams; external PR/HTML renderers keep their own capabilities.
- Verification needs terminal execution results, not admission receipts. Recover truncated evidence through `tool_output` when available. Handoffs preserve running-task ownership and IDs, and never restart pending work blindly.
- `pr` adds where the body goes: the reply, a scratch file, or the session plan, and publication only on request through the issue tracker page. Visual evidence comes from `browser.screenshot` checked with `view_image`, and the blast radius from `source_code_refs` with `depth`.
- `handoff` names the tracker issues or board cards, deferred question IDs, and computers or browser tabs the work uses.
- `to-tickets` publishes to the board as one card per ticket when that is the tracker, and sizes blast radius with `source_code_refs`; `writing-for-agents` lists the tracker or board as the home for work items.
