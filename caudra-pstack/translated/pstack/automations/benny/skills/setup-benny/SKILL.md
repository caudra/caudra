---
name: setup-benny
description: Configure Benny and install its triage and repro automations as pstack's `benny` app. Use when setting up Benny or changing its Slack, tracker, repository, routing, control, model, or budget settings.
disable-model-invocation: true
---

# Set up Benny

Benny ships inside pstack as setup pages and an app. Its files are pages of the `pstack` skill, not skills of their own; this file and the two operational files have no slash command.

The human enters setup by pointing Caudra at the pack's `FOR_AGENTS.md`, the page `pstack/automations/benny/FOR_AGENTS.md`, which leads here. The pack is never copied into the target repository: its skills, references, and templates stay pages at `pstack/automations/benny/...`, loaded with the `skill` tool.

Benny needs external configuration and pstack's `benny` app. The app's `triage` and `reproduce` triggers poll Slack while `caudra serve` runs, and open a session for each report to work. Setup prepares and validates the configuration, installs the app, and tests it on a harmless report.

Never put a secret value in a prompt or configuration.

## 1. Check the prerequisites

Do this before asking for Benny configuration and before you install the app.

Ask which repository Benny works in. Setup, and every session Benny opens, works in that repository: each session reads the configuration under the repository's `.caudra/benny/`.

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

Every session Benny opens gets the configuration path in its prompt, from the `config_path` that `benny.configure` takes, `.caudra/benny/configuration.yaml` by default. The session reads it and the maps it names from the project's working tree. Keep every value in them secret-free.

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

Use only models the session can run: its model favorites, in the `# Model favorites` system reminder, or a model the user picks in `/model`. `caudra models` lists every model Caudra knows, not only usable ones, so do not pick from it. Triage and repro sessions run on the models `benny.configure` takes as `triage_model` and `reproduce_model`, else on the default model. Do not guess a model and do not carry over a private default.

Polling has fixed limits. `triage` reads up to five pages of 100 posts per poll. When more arrive between polls, it reads back through them over the next polls and then triages them oldest first, so it skips no report. It opens at most three sessions a run and leaves further reports to the next poll. `reproduce` looks at the newest 500 posts in its lookback and reads at most four threads a run. When Slack answers that the token hit its rate limit, both triggers wait as long as Slack asks before they read again. At most four sessions that Benny opened can be on their first turn at once. Tell the user when the source channel is busy enough to hit these limits.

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

Both triggers poll Slack with `BENNY_SLACK_BOT_TOKEN`, so its bot needs `channels:history` on a public source channel, or `groups:history` on a private one, and must be a member of it. A trigger looks the token up in `[agent.shell_env] set` of the global `caudra.toml`, then in the environment `caudra serve` started in. Have the user add `set = { BENNY_SLACK_BOT_TOKEN = "{env:BENNY_SLACK_BOT_TOKEN}" }` under `[agent.shell_env]` in the global `caudra.toml`, with the value in their environment or the global `.env`, `~/.config/caudra/.env`. That also gives the token to shell commands. A project `.env` cannot set it. Never store the value in YAML.

Slack reads, posts, reactions, and file downloads use a Slack MCP server's tools when one is enabled, else the Slack Web API with `curl` and the same token, which the `set` entry above gives to shell commands. With `curl`, the bot also needs the scopes for what the session does, such as `chat:write`, `reactions:write`, and `files:read`.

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

If any capability is missing, do not configure Benny for the source channel until the user adds it. The `reproduce` trigger runs whenever Benny is configured, and the repro workflow must fail closed rather than claim a reproduction it did not perform.

## 7. Install the app

Benny's two automations are the triggers of pstack's `benny` app. They run only while the user runs `caudra serve` with `experimental.apps` on. Load `caudra-app-dev` with the `skill` tool before you work on the app, and read `../../FOR_AGENTS.md` as the primary user-intent source.

1. If `apps.list()` in `code` shows `benny` installed, run `const { dir, revision } = await apps.checkout("benny")` to keep the user's earlier edits. Otherwise run `const { dir, revision } = await apps.checkout("pstack/benny")`.
2. If the draft still holds the placeholder `/path/to/repository`, replace it with the target repository's absolute path in the header's `uses.sessions.cwd` and in every test under `tests/`. Change nothing else in the app.
3. Run `apps.validate(dir)` and `apps.test(dir)`. If either fails, stop and tell the user. Do not edit the app to make it pass.
4. Publish with `await apps.publish(dir, { expected: revision })`. The prompt shows the user what the app may reach: Slack with `BENNY_SLACK_BOT_TOKEN`, sessions in the repository, and both triggers.

The app does nothing until `benny.configure` names a channel:

```js
await benny.configure({
  channel: "<source channel ID>",
  triage_user: "<triage identity's Slack user ID>",
  cwd: "<target repository's absolute path>",
  config_path: ".caudra/benny/configuration.yaml",
  triage_model: "<model>",
  reproduce_model: "<model>",
});
```

`config_path`, the models, and `lookback_hours` (24 by default) are optional. Configuring a channel starts Benny from that moment, so earlier posts are never triaged. Configure the test channel of step 8 first.

`triage` polls the channel every minute. For each new top-level report that is neither a bot's nor the triage identity's, it opens a session in the repository whose prompt names the report's channel and `ts` and tells it to load `pstack/automations/benny/skills/triage-issue-reports/SKILL.md` with the configuration at `config_path`.

`reproduce` polls the channel's recent threads every two minutes. For each thread where the triage identity's reply carries `[benny:bug]` or `[benny:performance]`, it opens a session whose prompt tells it to load `pstack/automations/benny/skills/reproduce-and-fix-issues/SKILL.md` for that thread.

Neither prompt carries Slack text. Each session reads the report from Slack itself. The templates `../../templates/triage-automation-prompt.md` and `../../templates/reproduce-automation-prompt.md` say what each prompt asks. Each session asks before every call the user's permission rules do not allow, whatever the user's default mode, and the call waits in the web UI until the user answers. Benny runs unattended only once those rules cover what its sessions do: `[shell] allow` patterns in the global `~/.config/caudra/permissions.toml` for the Slack `curl` commands, the `git` commands, and `gh pr create --draft *`, or an allow for the Slack MCP server's tools when Slack goes through one, which waits in `/permissions` for review. For file edits in the repository, the user answers the first prompt of a step 8 test session with an answer kept for the project. Tell the user this before step 8. Until the rules are in place, Benny's sessions get work done only while someone answers their prompts. When one ends failed or cancelled, Benny pushes a notification to the user's devices. `benny.status()` shows the configuration and the sessions still at work, and `apps.logs("benny")` shows every run.

For an existing setup, finish configuration, routing, control-adapter, and feature-map validation, and never install a second copy under another name.

## 8. Test thread safety

Use a test channel or a harmless test report.

Before testing, confirm that the configuration and every file it names exist under the target repository's `.caudra/benny/`, that `BENNY_SLACK_BOT_TOKEN` is set, that `/env` shows it reaching shell commands when Slack goes through `curl`, and that `caudra serve` runs. If any check fails, stop. Tell the user that Benny cannot run yet.

Configure Benny for the test channel, post a harmless test report there, and follow the sessions it opens.

Verify:

1. Triage stores the report's root `ts` and posts exactly one verdict as a reply.
2. The verdict contains one configured marker.
3. Repro accepts the marker only from the configured triage identity.
4. Repro keeps the same immutable source coordinates.
5. No source-channel root message appears.
6. A delegated worker cannot use any Slack write action.
7. Missing coordinates, a deleted parent, or a failed preflight produces no post and no tracker issue.

Configure Benny for the source channel only after all seven checks pass.
