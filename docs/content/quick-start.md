---
title: "Quick Start"
description: "Install Caudra, connect a provider, and run a first session."
---

Install Caudra, connect a provider, and run a first session. Caudra is in preview. The [Release notes](/docs/release-notes/) name the latest version.

## Install

The installers prefer a stable release. While only previews exist, they select the newest preview and label it as such. Network failures stop installation rather than changing channels. They check downloaded archives against the release SHA-256 manifest before extraction.

To select a channel explicitly after downloading the shell installer, run `sh install.sh --channel preview` or `sh install.sh --channel stable`. To install an exact version, run `sh install.sh v0.2.0-preview.1`. PowerShell accepts the same arguments, for example `./install.ps1 --channel preview`.

### Linux / macOS

```sh
# Download the script and read it before you run it.
curl -fsSL https://caudra.ai/install.sh -o install.sh
cat install.sh

# Then run.
chmod +x install.sh && sh install.sh
```

One-liner:

```sh
curl -fsSL https://caudra.ai/install.sh | sh
```

The script installs to `~/.local/bin`. Set `CAUDRA_INSTALL_DIR` to change it.

### Windows (PowerShell)

```powershell
# Download the script and read it before you run it.
irm https://caudra.ai/install.ps1 -OutFile install.ps1
Get-Content install.ps1

# Then run.
.\install.ps1
```

One-liner:

```powershell
irm https://caudra.ai/install.ps1 | iex
```

### Windows (Git Bash)

```sh
curl -fsSL https://caudra.ai/install.sh | sh
```

Both install to `%LOCALAPPDATA%\caudra` and add it to your user PATH. Set `CAUDRA_INSTALL_DIR`, or `$env:CAUDRA_INSTALL_DIR` in PowerShell, to change it.

### With Homebrew

```sh
brew install caudra/tap/caudra
```

The [tap](https://github.com/caudra/homebrew-tap) installs the newest release on macOS and Linux, previews included, from the same archives and checksums as the installers. Update with `brew upgrade caudra`. `caudra update` leaves Homebrew installations to Homebrew.

### Build from main

```sh
cargo install --locked --git https://github.com/caudra/caudra.git caudra
```

This build has no worker for the [`code`](/docs/code/) tool, because only release builds, Nix, and `make install` from a checkout embed it. Caudra warns at startup, a `code` call fails with an error that says so, and the other tools work as usual.

### With Nix

```sh
nix run github:caudra/caudra
```

Or download a pre-built binary from [GitHub Releases](https://github.com/caudra/caudra/releases).

The interactive UI checks for updates in the background by default. It never installs an update automatically. Set `ui.update_check = false` in your config or `CAUDRA_ENABLE_UPDATE_CHECK=0` for one run to disable the check. See [update settings](/docs/configuration/#ui-update-check) and [manual updates](/docs/cli/subcommands/#caudra-update-caudra-rollback).

After an update, the first interactive start shows what changed since the release you ran before. Read the notes again with `/changelog`, or every release with `/changelog all` and on the [Release notes](/docs/release-notes/) page. Set [`ui.changelog_on_update = false`](/docs/configuration/#ui-changelog-on-update) to keep them from opening on their own.

## Connect a provider

```bash
caudra auth login                           # choose a provider and auth method
caudra auth login anthropic                 # Claude subscription OAuth (experimental)
caudra auth login openai                    # ChatGPT/Codex subscription OAuth
caudra auth login anthropic --method api-key
```

Claude subscription sign-in is experimental. Anthropic's terms limit Pro and Max subscriptions to official clients. See [Anthropic](/docs/providers/#anthropic).

Open `/login` inside the TUI for the same OAuth and API-key choices. You can also set provider environment variables such as `ANTHROPIC_API_KEY`. [Providers](/docs/providers/) lists every environment variable and model catalog. To use more than one subscription or key of a provider, see [Provider accounts](/docs/accounts/).

## First session

From a repo:

```bash
caudra
```

Type what you want done and press Enter. These are worth knowing on day one:

- **Permissions.** File edits inside the repo run freely. `shell` and web tools ask first: `y` allows once, `s` remembers the scope shown between `‹` and `›` for the conversation, and `a` remembers it for the project. `←` broadens that scope and `→` narrows it. Deny rules always win. `/yolo` skips prompts after deny checks. See [Permissions](/docs/permissions/) for details.
- **Plan mode.** Caudra starts in plan mode, so the plan file is the only thing the agent writes until you approve. If you usually skip planning, set `default_mode = "build"` under [`[ui]`](/docs/configuration/#ui) to open new sessions in build mode. `Ctrl+O` opens the plan in the [workbench](/docs/workbench/#plans-memory-notes-and-prompt-drafts) to read or edit before you approve it. The agent reads and searches freely, and runs read-only shell commands like `git log` and `rg`. Anything else asks first. You can approve it for the conversation, or keep a narrow scope such as `git log *` for the project. A broad scope lasts the conversation at most, and nothing allowed while planning applies to all projects. `/yolo` runs such commands without asking and stores no rule. `Tab` toggles plan mode. With nothing running, the switch takes effect at once. Otherwise the status bar reads `[PLAN→BUILD]` until the running work finishes or your next message starts. The toggle also brings back the model that mode was last used with, shown the same way as `[claude-opus-5→claude-sonnet-5]`. A resumed session reopens in the mode you left it in.
- **Models.** `/model` switches the Chat model and assigns models to jobs such as Plan and Subagent. See [Providers](/docs/providers/#model-jobs).
- **Status bar.** The footer has three rows. The top row shows what your next message runs with: the mode, the model, and the reasoning level, plus `[fast]` and `[yolo]` while they are on. The middle row shows what is happening now: running tasks and shells, then the context and cost meters and the account. The bottom row holds messages: an error, a retry, a notice, or `waiting for background work` on the left, and the chips that wait on you, such as `[? 2]` or `[review MCP]`, on the right. It stays empty when there is nothing to say. When the terminal narrows, each row shortens only its own chips, so a long error never hides the model or a meter. A message that does not fit is cut in the middle, and resting the mouse on it shows the whole text. Chips without room fold into `[+N]`, whose tooltip lists them. A terminal shorter than 30 rows has two rows, with the messages between the activity and the meters, and the messages get only the room the meters leave in their short form. A terminal shorter than 20 rows keeps a single row. Clicking a chip changes that setting or opens its view. Rest the mouse on a chip for half a second and a tooltip says what it means and what a click does. The same works on the `⋮` message actions, on a pasted-text token in the composer, and on names, prompts, and todo items that had to be cut short. The `next`, `guide`, and `replace` controls above the composer have tooltips too. So do the queue's mode and `⋮` controls, the todo list header, the `×` on the update notice, and the answers, rows, and controls of a permission prompt. Set `tooltips = false` under `[ui]` to turn them off.
- **Sessions.** `/new` starts a second session while the first keeps working in the background, and `/sessions` jumps between them. Later, `caudra --continue` resumes where you left off.
- **Message actions.** Click `⋮` beside a conversation message to see when it was sent and what its request cost, or to fork or revert there. Right-clicking the message is an optional shortcut when the terminal forwards it. See [Sessions, Forks, and Revert](/docs/sessions/) for history boundaries, file revert, conflicts, and unrevert.
- **Queue and steering.** While Caudra works, `Enter` sends the prompt next, `Ctrl+X g` guides the current run, and `Ctrl+X x` stops and replaces it. See [Queue and Steering](/docs/queue/).
- **Tasks.** Click a task call to inspect its subagent transcript. Send guidance from the task input while it runs, then click `[< Main]` to return. `/tasks`, `Ctrl+X a`, or the task count above the input opens every task. `/shells` or the shell count lists the shell commands the agents ran, where you can stop a running one. See [task navigation](/docs/commands/#tasks), [shell commands](/docs/commands/#shell-commands), and [background tasks](/docs/sessions/background-tasks/).
- **Dismissing a modal.** `Esc` closes the panel or picker in front of you, and so does a press anywhere outside it. Caudra consumes that press, so it does not also act on what is under it. The permission prompt, the question form, the plan form, and the paste editor stay where they are, because each is waiting on an answer or holding text only you have. On the question form, `Esc` answers nothing and the agent carries on. `Ctrl+C` stops the agent that asked, so the run waits for your next message. On the agent's own questions, `F5` opens a note for anything your answers leave out. The note goes with your answers, or with `Esc`, and `Ctrl+C` moves it to the composer to start your next message. On a [deferred question](/docs/sessions/background-tasks/#deferred-questions), the agent is not waiting, so `Esc` hides the form and keeps your draft for later.
- **Your shell.** Prefix input with `!` to run a command yourself (`!cargo test`). `!!` hides the command and its output from the agent.
- **Escape hatch.** `Esc Esc` stops the main run and all session tasks. With no session work left, it opens rewind instead. See [Stop and replace](/docs/queue/#stop-and-replace).
- **Help.** `F1` lists every keybinding, and `/` filters the list. Or see [Keybindings](/docs/keybindings/).
- **These docs.** `/docs` opens this manual inside Caudra, for the version you run, and `/` searches every page. The agent reads the same pages through the [`caudra-docs` skill](/docs/skills/#caudra-docs).

## Use Caudra in your browser

Caudra also runs as a web server on your machine, with the same sessions in a browser:

```bash
cd ~/code/my-app
caudra serve
```

1. The terminal shows a sign-in link and opens it in your browser, which signs in. Over SSH, forward the port with `ssh -L 22837:127.0.0.1:22837 <host>` and open the link on your own computer.
2. The first time, the server adds the folder you started it in as a project. To add another, select **Add a project folder** under **Getting started** on Home and pick a folder.
3. When the default model's provider has no account, select **Connect a model provider** and sign in or paste a key.
4. Type a prompt in the box under the heading and press Enter.

In the TUI, `/web` opens the web UI in your browser, and starts the server first when none runs. See [Caudra Serve](/docs/serve/) for the terminal's keys, other devices, and everything the web UI does.

## Default model (optional)

```toml
# ~/.config/caudra/caudra.toml
[provider]
default_model = "anthropic/claude-sonnet-4-6"
```

Without it, Caudra remembers the last model you used in each mode. Pick a strong model while planning and a cheaper one for building, and `Tab` switches between them along with the mode.

With nothing remembered and no `default_model`, Caudra opens on the default model of the first signed-in built-in provider. When no built-in provider is signed in, it opens on a model of a [custom provider](/docs/providers/#providers-toml) with a usable credential or one that needs no key. Custom providers go in slug order. Within one, Caudra tries its own `default_model` first, then its `models` entries in file order, then the models that `discover_models` found. Among the entries and found models, those that match its `best` prefixes go first. `allowed_models` and `excluded_models` still apply.

Caudra keeps no copy of a provider's model list between runs. So a model that should be the default while its server is down needs a `models` entry. When `caudra acp` or [`caudra serve`](/docs/serve/) started on a model whose provider has no account, and discovery then lists a model whose provider has one, new sessions open on that model, and editors get [`_caudra/models/changed`](/docs/acp/#model-catalog).

Settings live in `caudra.toml` (Windows: `%APPDATA%\caudra\caudra.toml`) and need no Lua. Lua plugins are experimental and stay off until you turn them on in the global file. See [Experimental features](/docs/configuration/#experimental-features).

## Teach it your project

Caudra loads `AGENTS.md` (or `CLAUDE.md`, `.cursorrules`, and similar files) from your repo automatically. Per-project settings live under `.caudra/`:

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
