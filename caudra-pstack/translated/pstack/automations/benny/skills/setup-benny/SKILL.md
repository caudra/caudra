---
name: setup-benny
description: Configure Benny and prepare its triage and repro automations. Use when setting up Benny or changing its Slack, tracker, repository, routing, control, model, or budget settings.
disable-model-invocation: true
---

# Set up Benny

Benny ships as a dormant automation pack inside pstack. Its files are pages of the `pstack` skill, not skills of their own; this file and the two operational files have no slash command.

The human enters setup by pointing Caudra at the pack's `FOR_AGENTS.md`, the page `pstack/automations/benny/FOR_AGENTS.md`, which leads here. The pack is never copied into the target repository: its skills, references, and templates stay pages at `pstack/automations/benny/...`, loaded with the `skill` tool.

Benny needs external configuration and two automations, `benny-triage` and `benny-reproduce`, that poll Slack. Caudra does not ship them yet: they are coming as a bundled pstack app. Until then, setup prepares and validates the configuration, and nothing polls Slack.

Never put a secret value in a prompt or configuration.

## 1. Check the prerequisites

Do this before asking for Benny configuration and before the user turns either automation on.

Ask which repository will run the automations. Setup, and every session an automation messages, works in that repository: that session reads the configuration under the repository's `.caudra/benny/`.

The shared pstack skills Benny uses are built in. Load each with the `skill` tool when a Benny file names it:

- `pstack/how`
- `pstack/why`
- `pstack/tdd`
- `pstack/unslop`
- `pstack/principle-separate-before-serializing-shared-state`
- `pstack/principle-minimize-reader-load`
- `pstack/principle-guard-the-context-window`
- `pstack/principle-sequence-verifiable-units`
- `pstack/principle-fix-root-causes`
- `pstack/principle-prove-it-works`

## 2. Adapt the configuration

Open these examples:

- `../../templates/configuration.example.yaml`
- `../reproduce-and-fix-issues/references/feature-map.example.md`

Create user-owned copies in the target repository's `.caudra/benny/`. These are configuration files, not pack files:

- Configuration: `.caudra/benny/configuration.yaml`
- Feature map: `.caudra/benny/feature-map.md`
- Routing map: `.caudra/benny/routing.md`

Fill one feature-map section for every user-facing feature the automation may reproduce. Keep it at the user point of view. Do not freeze implementation details or current code paths in the map.

Both automations pass the configuration path to their session with every firing, from their `config_path` arg, which defaults to `.caudra/benny/configuration.yaml`. The session reads it and the maps it names from the project's working tree. Keep every value in them secret-free.

Use stable repository-relative paths for configuration files. Name the pack's files by their page addresses, never by a path on disk.

## 3. Fill the required choices

Ask for or confirm:

- Source Slack channel ID
- Optional operations or status channel ID
- Repository URL and default branch
- Triage identity's Slack user ID: the user the triage session posts as
- Issue tracker type, team, project, labels, and intake status
- Tracker adapter skill or MCP actions
- Optional routing map path
- Required control skill name
- Required user-facing feature-map path
- Status emoji strings
- Pull request URL format
- Polling and effort budgets
- Model and thinking level for triage, repro, code work, and media review, as `<model> <thinking>`

Use only models the session can run: its model favorites, in the `# Model favorites` system reminder, or a model the user picks in `/model`. `caudra models` lists every model Caudra knows, not only usable ones, so do not pick from it. Triage and repro run on the model of the session each automation messages. Do not guess a model and do not carry over a private default.

Polling has fixed limits. `benny-triage` reads one page of channel history per poll; when more than a page arrives between polls, it skips the older posts and logs that it did. `benny-reproduce` looks at the first 100 thread roots in its lookback. Tell the user when the source channel is busy enough to hit either.

The source channel, triage identity, repository, tracker adapter, control skill, and feature map must be explicit. Fail setup if any required value stays ambiguous.

## 4. Check integration capabilities

The triage automation needs:

- Read access to the configured source Slack channel and its threads
- Thread-reply access in that channel
- Attachment metadata and file download access when reports include media
- Search, read, create, and update access through the configured issue-tracker adapter

The repro automation needs:

- Read access to the source thread
- Thread-reply access in the source channel
- Optional post and edit access in the configured operations channel
- Repository read and history access
- A pull request action that can open a draft pull request, such as `gh pr create --draft`
- The configured control-adapter skill

Both automations poll Slack with `BENNY_SLACK_BOT_TOKEN`, so its bot needs `channels:history` on the source channel and must be a member of it. The user sets the variable in the environment Caudra starts from or in the global `.env`, `~/.config/caudra/.env`; a project `.env` cannot set it. Never store the value in YAML.

Slack reads, posts, reactions, and file downloads use a Slack MCP server's tools when one is enabled, else the Slack Web API with `curl` and the same token. Shell commands start from a cleared environment, so for `curl` the user also forwards the token to commands with `pass = ["BENNY_SLACK_BOT_TOKEN"]` under `[agent.shell_env]` in the global `caudra.toml`, or with `/env`. With `curl`, the bot also needs the scopes for what the session does, such as `chat:write`, `reactions:write`, and `files:read`.

Do not use undocumented integration endpoints.

## 5. Prepare the routing map

If the user wants reroutes or owner pings:

1. Copy `../triage-issue-reports/references/routing.example.md` to `.caudra/benny/routing.md`.
2. Replace every placeholder with public or organization-local values.
3. Keep owner pings off by default.
4. Allow a ping only for a configured feature owner or a confirmed likely regression author.

If no routing map is configured, triage may classify a report but must not guess a destination or owner.

## 6. Verify the control adapter

Read `../reproduce-and-fix-issues/references/control-adapter.md` and the user's completed feature map.

Confirm that the named skill can:

- Bring up the target app
- Navigate every mapped feature through the real UI
- Exercise mapped states through declared adapter actions
- Inspect state without forcing the result
- Capture screenshots
- Start and stop a recording
- Clean up its processes and temporary data

If any capability is missing, leave the repro automation disarmed. It must fail closed rather than claim a reproduction it did not perform.

## 7. Hand over

`benny-triage` and `benny-reproduce` are coming to Caudra as a bundled pstack app, so there is nothing to arm yet. Never write a hook or an app that stands in for either.

Read `../../FOR_AGENTS.md` as the primary user-intent source. Use it to understand the two triggers, tools, instructions, outcomes, and shared rules. The templates `../../templates/triage-automation-prompt.md` and `../../templates/reproduce-automation-prompt.md` say what each automation's message asks of its session.

`benny-triage` polls the source channel every minute and messages its session with each new top-level report that is neither a bot's nor the triage identity's. Its message tells the session to load `pstack/automations/benny/skills/triage-issue-reports/SKILL.md` and follow it for each report, with the configuration at `config_path`, `.caudra/benny/configuration.yaml` by default. It starts watching when it is turned on, so earlier messages are never triaged.

`benny-reproduce` polls the channel's recent threads every two minutes and messages its session with each thread where the triage identity's reply carries `[benny:bug]` or `[benny:performance]`. Its message tells the session to load `pstack/automations/benny/skills/reproduce-and-fix-issues/SKILL.md` and follow it for each thread.

Tell the user the configuration is ready, that `BENNY_SLACK_BOT_TOKEN` must be set as in step 4, and that nothing polls Slack until the pstack app ships. For an existing setup, finish configuration, routing, control-adapter, and feature-map validation, and do not install a copy under any name.

## 8. Test thread safety

Use a test channel or a harmless test report.

Before testing, confirm that the configuration and every file it names exist under the target repository's `.caudra/benny/`, that `BENNY_SLACK_BOT_TOKEN` is set, and, when Slack goes through `curl`, that `/env` shows it reaching shell commands. If any check fails, stop. Tell the user that the automations cannot run yet.

Verify:

1. Triage stores the report's root `ts` and posts exactly one verdict as a reply.
2. The verdict contains one configured marker.
3. Repro accepts the marker only from the configured triage identity.
4. Repro keeps the same immutable source coordinates.
5. No source-channel root message appears.
6. A delegated worker cannot use any Slack write action.
7. Missing coordinates, a deleted parent, or a failed preflight produces no post and no tracker issue.

Turn both on for the source channel's normal traffic only after all seven checks pass.
