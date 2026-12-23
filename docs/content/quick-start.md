---
title: "Quick Start"
description: "Install Caudra, connect a provider, and run a first session."
---

Install Caudra, connect a provider, and ask the agent to write a short guide to your repository. Caudra is in preview. See [Release notes](/docs/release-notes/) for the latest version.

## Install

Choose the installer for your system, [Homebrew](#with-homebrew), [Nix](#with-nix), a [prebuilt binary](https://github.com/caudra/caudra/releases), or a [source build](#build-from-main).

The scripts install the latest stable release by default.

- While only previews exist, the scripts select the newest preview and label it as a preview.
- Network failures stop installation without changing channels.
- The scripts check each archive against the release SHA-256 manifest before extraction.

To pick what the downloaded script installs, pass one of these arguments:

| To install | Shell installer | PowerShell installer |
| --- | --- | --- |
| The newest preview | `sh install.sh --channel preview` | `./install.ps1 --channel preview` |
| The newest stable release | `sh install.sh --channel stable` | `./install.ps1 --channel stable` |
| An exact version | `sh install.sh v0.2.0-preview.1` | `./install.ps1 v0.2.0-preview.1` |

### Linux / macOS

Download and inspect the shell installer before running it:

```sh
curl -fsSL https://caudra.ai/install.sh -o install.sh
cat install.sh
chmod +x install.sh && sh install.sh
```

Or run it in one line:

```sh
curl -fsSL https://caudra.ai/install.sh | sh
```

The script installs to `~/.local/bin`. Set `CAUDRA_INSTALL_DIR` to change it.

### Windows (PowerShell)

Download and inspect the PowerShell installer before running it:

```powershell
irm https://caudra.ai/install.ps1 -OutFile install.ps1
Get-Content install.ps1
.\install.ps1
```

Or run it in one line:

```powershell
irm https://caudra.ai/install.ps1 | iex
```

PowerShell adds `%LOCALAPPDATA%\caudra` to your user `PATH`. Set `$env:CAUDRA_INSTALL_DIR` to install elsewhere.

### Windows (Git Bash)

Run the shell installer:

```sh
curl -fsSL https://caudra.ai/install.sh | sh
```

The installer adds `%LOCALAPPDATA%\caudra` to your user `PATH`. Set `CAUDRA_INSTALL_DIR` to install elsewhere.

### With Homebrew

The [tap](https://github.com/caudra/homebrew-tap) installs the newest release on macOS and Linux, previews included, from the same archives and checksums as the installers.

```sh
brew install caudra/tap/caudra
```

Update with `brew upgrade caudra`. `caudra update` leaves Homebrew installations to Homebrew.

### Build from main

To install from `main`, follow the [source build instructions](https://github.com/caudra/caudra#install). Plain `cargo install` cannot build Caudra on its own.

### With Nix

Run Caudra from the flake:

```sh
nix run github:caudra/caudra
```

### Updates and release notes

By default the interactive UI checks for updates in the background. You install them yourself.

| To | Do this |
| --- | --- |
| Turn off the update check | Set [`ui.update_check = false`](/docs/configuration/#ui-update-check), or set `CAUDRA_ENABLE_UPDATE_CHECK=0` for one run |
| Update by hand | See [`caudra update`](/docs/cli/subcommands/#caudra-update-caudra-rollback) |
| Read what changed since your last release | `/changelog`. The first interactive start after an update shows the same notes. |
| Read the notes of every release | `/changelog all`, or the [Release notes](/docs/release-notes/) page |
| Keep the notes from opening after an update | Set [`ui.changelog_on_update = false`](/docs/configuration/#ui-changelog-on-update) |

## Connect a provider

Run `caudra auth login` and choose a provider and sign-in method. To skip the picker, use one of these alternatives:

```bash
caudra auth login anthropic                 # Claude subscription OAuth
caudra auth login openai                    # ChatGPT/Codex subscription OAuth
caudra auth login anthropic --method api-key
```

Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

Run `caudra auth status` to check your sign-in. You can also connect a provider in these ways:

- Open `/login` inside the TUI for the same OAuth and API-key choices.
- Set a provider environment variable such as `ANTHROPIC_API_KEY`. [Providers](/docs/providers/) lists every environment variable and model catalog.
- To use more than one subscription or key of a provider, see [Provider accounts](/docs/accounts/).

## First session

Use a test repository to create a guide you can check against the code.

1. Run `caudra` in the repository. Look for `PLAN` and your model in the [status bar](#status-bar). By default, the agent can write only the plan file without approval.
2. Type `Plan a short GUIDE.md that lists the main directories and explains what each contains.` Press `Enter`.
3. Watch the agent explore. It can read, search, and run read-only commands such as `git log` and `rg`. For other actions, [answer the permission prompt](#answer-a-permission-prompt).
4. When the plan form opens, press `Ctrl+O` to read or edit the plan in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts). If you need more changes, `Refine plan` dismisses the form so you can keep editing.
5. To approve, select `Implement plan`. Caudra switches to build mode. To start a fresh session first, choose `Clear context and implement` instead.
6. When the agent finishes, open `GUIDE.md` and compare the directory names with your checkout.

Press `Tab` to switch modes and recall the model you last used in that mode. The switch takes effect immediately when idle. During a run, the [mode and model chips](/docs/commands/#modes-and-toggles) show a pending switch such as `[PLAN→BUILD]` until work ends or your next message starts.

To start new sessions in build mode, set `default_mode = "build"` under [`[ui]`](/docs/configuration/#ui). The setting also covers sessions you start from the web UI and the app. Resumed sessions keep their mode.

### Answer a permission prompt

In build mode, the agent can edit repository files freely by default. `shell` and web tools ask first.

| Key | Effect |
| --- | --- |
| `y` | Allow once |
| `s` | Remember the scope shown between `‹` and `›` for the conversation |
| `a` | Remember that scope for the project |
| `←` | Broaden the scope |
| `→` | Narrow the scope |

- Deny rules always win.
- `/yolo` skips prompts after deny checks.
- While planning, [only narrow scopes](/docs/permissions/#grants-while-planning) can last for the project. Broad grants last at most one conversation. No grant applies to all projects, and `/yolo` saves no rule.

See [Permissions](/docs/permissions/) for the rest.

### Keys and commands for day one

Use these shortcuts to steer a run or inspect its results.

| Control | What it does | More |
| --- | --- | --- |
| `/model` | Switch the `Chat` model or assign models to jobs such as `Plan` and `Subagent` | [Model jobs](/docs/providers/#model-jobs) |
| `/new`, `/sessions` | Start a second session while the first keeps working in the background, and jump between them | [Sessions](/docs/sessions/) |
| `caudra --continue` | Resume where you left off | [Sessions](/docs/sessions/) |
| `⋮` beside a message | See when the message was sent and what its request cost, or fork or revert there. Right-clicking the message does the same when the terminal forwards it. | [Sessions, Forks, and Revert](/docs/sessions/) |
| `Enter` while Caudra works | Send the prompt next | [Queue and Steering](/docs/queue/) |
| `Ctrl+X g` | Guide the current run | [Queue and Steering](/docs/queue/) |
| `Ctrl+X x` | Stop the current run and replace it | [Queue and Steering](/docs/queue/) |
| `Esc Esc` | Stop the main run and all session tasks. With no session work left, open rewind. | [Stop and replace](/docs/queue/#stop-and-replace) |
| Click a task call | Read its subagent transcript and send guidance from the task input while it runs. Click `[< Main]` to return. | [Task navigation](/docs/commands/#tasks) |
| `/tasks`, `Ctrl+X a` | Open every task. The task count above the input does the same. | [Background tasks](/docs/sessions/background-tasks/) |
| `/shells` | List the shell commands the agents ran, and stop a running one. The shell count does the same. | [Shell commands](/docs/commands/#shell-commands) |
| `!` before a command | Run it yourself, for example `!cargo test`. `!!` hides the command and its output from the agent. | |
| `F1` | List every keybinding. `/` filters the list. | [Keybindings](/docs/keybindings/) |
| `/docs` | Open this manual for the version you run. `/` searches every page. The agent reads the same pages through the [`caudra-docs` skill](/docs/skills/#caudra-docs). | |

### Status bar

The status bar is the footer under the composer. It has three rows.

| Row | Shows |
| --- | --- |
| Top | What your next message runs with: the mode, the model, and the reasoning level, plus `[fast]` and `[yolo]` while they are on |
| Middle | Running tasks and shells, then the context and cost meters and the provider account |
| Bottom | Messages on the left, such as an error, a retry, `Waiting for Anthropic · 6s`, a notice, or `waiting for background work`. Chips that wait on you on the right, such as `[? 2]` or `[review MCP]`. The row stays empty when there is nothing to say. |

Click a retry to end its wait. When a provider is slow to respond, click the message to send the request again. The provider may bill both requests. To move the request to another model, pick one with `/model` before the answer starts.

A short terminal has fewer rows:

| Terminal height | Rows |
| --- | --- |
| 30 rows or more | Three |
| 20 to 29 rows | Two. Messages fit between the activity and the shortened meters. |
| Fewer than 20 rows | One |

When the terminal narrows, these rules apply:

- Each row shortens only its own chips, so a long error never hides the model or a meter.
- A message that does not fit is cut in the middle. Rest the mouse on it to see the whole text.
- Chips without room fold into `[+N]`, whose tooltip lists them.
- Clicking a chip changes that setting or opens its view.

### Tooltips

Rest the mouse on a control for half a second, and a tooltip says what the control means and what a click does. Set `tooltips = false` under `[ui]` to turn tooltips off.

These controls have tooltips:

- Status bar chips
- The `⋮` message actions
- A pasted-text token in the composer
- Names, prompts, and todo items that had to be cut short
- The `next`, `guide`, and `replace` controls above the composer
- The queue's mode and `⋮` controls
- The todo list header
- The `×` on the update notice
- The answers, rows, and controls of a permission prompt

### Dismiss a modal {#dismissing-a-modal}

Press `Esc` or click outside a panel or picker to close it. The click leaves the control underneath alone.

An outside click leaves these modals open to protect your draft or wait for an answer:

- the permission prompt
- the question form
- the plan form
- the paste editor

The agent's question form has its own keys:

| Key | Effect |
| --- | --- |
| `Esc` | Answer nothing. The agent carries on. On a [deferred question](/docs/sessions/background-tasks/#deferred-questions), the agent is not waiting, so `Esc` hides the form and keeps your draft for later. |
| `Ctrl+C` | Stop the agent that asked, so the run waits for your next message |
| `F5` | Open a note for anything your answers leave out. The note goes with your answers or with `Esc`. `Ctrl+C` moves the note to the composer to start your next message. |

## Use Caudra in your browser

Caudra also runs as a web server on your machine, with the same sessions in a browser.

1. Start the server in a project folder:

   ```bash
   cd ~/code/my-app
   caudra serve
   ```

2. The terminal shows a sign-in link and opens it in your browser, which signs in. Over SSH, forward the port with `ssh -L 22837:127.0.0.1:22837 <host>` and open the link on your own computer.
3. On first start, the server adds the current folder as a project. To add another, select `Add a project folder` under `Getting started` on `Home` and pick a folder.
4. If the default model's provider has no account, select `Connect a model provider` and sign in or paste a key.
5. Type a prompt in the box under the heading and press `Enter`.

In the TUI, `/web` opens the web UI in your browser, and starts the server first when none runs. See [Caudra Serve](/docs/serve/) for the terminal's keys, other devices, and everything the web UI does.

## Default model (optional)

Set `default_model` to open every session on one model:

```toml
# ~/.config/caudra/caudra.toml
[provider]
default_model = "anthropic/claude-sonnet-4-6"
```

Without `default_model`, Caudra remembers the last model you used in each mode. Pick a strong model while planning and a cheaper one for building, and `Tab` switches between them along with the mode.

With neither a configured nor a remembered model, Caudra tries the first signed-in built-in provider's default. If no built-in provider is signed in, Caudra checks [custom providers](/docs/providers/#providers-toml) in slug order. Each needs a usable provider account unless it works without a key.

| Within each custom provider | Order, subject to `allowed_models` and `excluded_models` |
| --- | --- |
| First | The provider's `default_model` |
| Next | Models matching `best`, in prefix order, including discovered models |
| Last | Remaining `models` entries in file order, then remaining models from `discover_models` |

A model that should be the default while its server is down needs a `models` entry, because Caudra does not keep a provider's model list between runs.

When `caudra acp` or [`caudra serve`](/docs/serve/) started on a model whose provider has no account, and discovery then lists a model whose provider has one, new sessions open on that model. Editors get [`_caudra/models/changed`](/docs/acp/#model-catalog).

Settings live in `caudra.toml` (Windows: `%APPDATA%\caudra\caudra.toml`) and need no Lua. Lua plugins are experimental and stay off until you turn them on in the global file. See [Experimental features](/docs/configuration/#experimental-features).

## Teach it your project

Caudra loads `AGENTS.md` (or `CLAUDE.md`, `.cursorrules`, and similar files) from your repository automatically. Per-project settings live under `.caudra/`:

```
.caudra/
├── caudra.toml        # overrides global settings
├── permissions.toml   # restrictive project permission policy
├── mcp.toml           # MCP server config
├── commands/          # custom slash commands (.md files)
└── skills/            # project skills (each dir has a SKILL.md)
AGENTS.md              # always in context
AGENTS.local.md        # personal per-project instructions (gitignored)
```

[Context](/docs/context/) explains which instruction file wins, when subdirectory rules load, and how skills and memory fit together. [Configuration](/docs/configuration/) lists all settings.
