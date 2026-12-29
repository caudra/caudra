---
title: "Limits"
description: "What a space can limit, how the limits of several levels combine, and what an agent sees when something is blocked."
---

Limits say what the agents of a [space](/docs/spaces/) may use and what they may spend. A limit only takes something away. It never grants what a setting or a [permission rule](/docs/permissions/) refuses.

## How limits combine

Something is allowed only if every level above the agent allows it. The baseline of all spaces comes first and a single agent last.

```mermaid
flowchart TD
  A[Baseline of all spaces] --> B[Space]
  B --> C[Inner space]
  C --> D[Persistent agent or subagent with limits of its own]
```

- An inner space can tighten what the space around it allows. It cannot loosen it.
- The baseline holds for every space, `General` included.
- A change applies at once. A turn that is already running follows it from its next tool call and its next model request. A turn [in a computer](/docs/spaces/computers/#sessions-in-a-computer-of-a-space) may stop instead.
- In the web UI and the Android app, an open chat keeps the list of models it was opened with. Reload the page or open the chat again to pick a model that you have allowed since.

Only you change limits. Choose [`Limits and budget`](/docs/spaces/web/#change-a-limit) in the sidebar or run [`caudra space`](/docs/cli/spaces/). You can also [check access in settings](/docs/spaces/web/#check-access-in-settings) or [allow something a chat blocked](#allow-something-from-a-chat).

An agent that runs `caudra space` in its shell is refused. Once you have a second space, `caudra acp`, `agents`, `browser`, `commissions`, `computer`, `decisions`, `memory`, `permissions`, `project`, `serve sessions`, `skills` and `storage` are refused there too, because they reach what every space has. Of `caudra message`, only `send`, `publish` and `broadcast` still work there.

## Write limits in a file

`caudra space set <space> --limits <file>` replaces the limits of a space with those in a TOML file. `caudra space export` prints the limits you have with the same keys, below `[space.limits]`. Leave out that prefix when you copy them into a file for `--limits`. A file without any limits is refused. To remove all limits of a space, run `caudra space set <space> --limits none`.

```toml
effort = "high"
blocked = [
  { tool = "shell", scope = "git push *" },
  { tool = "shell", scope = "npm publish *" },
]

[tools]
except = ["browser", "image:generate"]

[websites]
only = ["docs.rs", "github.com"]

[models.chat]
only = ["anthropic/*"]

[budget]
usd = 20
per = "day"
```

Most parts hold a list of names, in one of two forms:

- `only` allows the names in the list. Everything else is blocked, including what is added later.
- `except` blocks the names in the list. Everything else is allowed.

A part you leave out adds no limit at this level. Caudra refuses a file with a part it does not know, so a misspelt limit is never ignored.

| Part | Names | Example |
| --- | --- | --- |
| `tools` | [Tools](/docs/tools/), calls of the `code` tool, MCP servers and apps | `webfetch`, `computer:exec`, `mcp:github` |
| `websites` | Hosts | `docs.rs` |
| `models.chat`, `models.decisions`, `models.embeddings`, `models.images` | Models, with `*` for any text | `anthropic/*` |
| `provider_accounts` | Provider and account name | `anthropic:work` |
| `profiles` | [System prompt profiles](/docs/system-prompts/), with `builtin` for the one Caudra comes with | `review` |
| `skills` | [Skills](/docs/skills/) | `pstack` |
| `mcp_servers` | [MCP servers](/docs/mcp/) | `github` |
| `connections` | [Integrations](/docs/integrations/) you connected | `github:alice on github.com` |
| `repositories` | Repositories and Jira projects | `caudra/*`, `PROJ` |

On a machine that a hub manages, the name of a profile or a skill also covers the copy from the [hub library](/docs/skills/#hub-library), so `review` covers `hub:review`.

Five parts are not lists: [`read_only_commands`](#allow-only-commands-that-read), [`changes_only_in_projects`](#allow-file-changes-only-in-projects), [`blocked`](#block-single-commands-and-files), [`effort`](#limit-models-and-effort) and [`budget`](#set-a-budget).

## Limit tools

The name of a tool covers everything below it. `computer` covers `computer:exec`, and `mcp:github` covers every tool of that MCP server. A blocked tool is not offered to agents. Modules of `code` stay listed, and a call of a blocked one is refused.

- A tool that agents [reach through `code`](/docs/tools/#reached-from-code) has the name of its module call. Write `image:generate` for `image.generate(...)`, or `image` for the whole module. A tool of an [app](/docs/apps/) also has the name of the app, so write `apps:standup.add_note` for `standup.add_note(...)`.
- `decisions`, `embeddings` and `models:structured` cover calls in snippets. An [app](/docs/apps/#models) that asks a model keeps to `models.decisions`, `models.embeddings` and `models.chat` instead.
- `batch`, `code` and `tool_output` only carry other calls. They are always available, even if a list under `except` names them, and the calls inside them are checked one by one.
- Blocking `shell` also blocks `host` and `pstack`, because they start programs on this machine. A list under `only` has to name each of them.
- Blocking `shell` also keeps every tool from changing Git folders, Git's global settings, Caudra's config folder and the files directly in a folder of `PATH`, because Caudra itself starts programs that are named or kept there.
- With a list under `only`, name each MCP tool, such as `mcp:github.list_issues`, or every tool of a server with `mcp:github`. `mcp:search`, `mcp:servers`, `mcp:resources` and `mcp:read_resource` need entries of their own. If you also limit `mcp_servers`, the server has to be allowed there.
- A tool that a plugin adds later is blocked under `only` and allowed under `except`.
- Caudra warns about a name that has no effect, such as one that no tool has.

## Allow only commands that read

With `read_only_commands`, `shell` runs only commands that read files and Git history. Every other command is refused, such as a build, a test or a script. Set it at the top of the [limits file](#write-limits-in-a-file):

```toml
read_only_commands = true
```

These are the main commands that run:

| For | Commands |
| --- | --- |
| Files | `ls`, `cat`, `head`, `tail`, `stat`, `file`, `wc`, `du`, `df`, `tree`, `readlink` |
| Search | `rg`, `grep`, and `find` without `-exec` and `-delete` |
| Text | `sort`, `uniq`, `cut`, `tr`, `diff`, `cmp`, `jq`, and `sed -n` with line numbers |
| Git | `git status`, `log`, `show`, `diff`, `blame`, `grep`, `ls-files`, and the lists of branches, tags, stashes, worktrees and remotes |
| Other | `cd`, `pwd`, `echo`, `printf`, `test`, `which`, `date`, `uname`, `realpath`, `md5sum`, `sha1sum`, `sha256sum` |

- Pipes and several commands in a line run when each of them only reads.
- Caudra refuses flags that write, start a program or follow links, such as `find -L`. It also refuses harmless flags that it does not know, such as `diff -w`.
- `jq` runs with a filter that reads only its input. Caudra refuses the words `env`, `ENV`, `import`, `include` and `modulemeta` in it, except as a field such as `.env`. It also refuses `jq` where `~/.jq` or `~/jq/main.jq` exists, because `jq` runs such a file first.
- You cannot add commands. `awk`, `xargs`, `find -exec` and loops do not run, so agents read with the file tools and compute with [`code`](/docs/code/).
- To refuse some of the commands that run, write them under [`blocked`](#block-single-commands-and-files).
- The commands open only what the file tools may open in the space. When Caudra cannot tell which file a command opens, as in `cat "$FILE"`, it refuses the command.
- A refusal says why, so that the agent can choose another command or a file tool.
- Git does not run in a repository whose own settings name a program that these commands could start, such as `filter.<name>.clean` or `diff.external`, or include another file. The refusal names the setting. For example, `git lfs install --local` writes such a setting.
- No tool can change files that name such programs or hold them. These are Git folders, Git's global settings, Caudra's config folder and the files directly in a folder of `PATH`.
- Of your global and system Git settings, only `safe.directory`, `core.autocrlf`, `core.eol` and `core.longpaths` count. `git status` then also lists files that you ignore through `core.excludesFile`.
- A command that already runs when you set the limit goes on until it ends. Every later one is checked, also when it waited for your permission.
- The modules `host` and `pstack` of [`code`](/docs/code/) are refused too, because they start programs on this machine.
- Agents that have to build or test can do so in a [computer](/docs/spaces/computers/#sessions-in-a-computer-of-a-space), where the limit does not hold. It does not hold for the tools of MCP servers and plugins either.
- On Windows, every command is refused.
- `false` in an inner space does not lift the limit of the space around it.

Caudra checks each command before it runs, but does not sandbox it. Agents that can also change files on this machine can still get around the limit. Where that matters, choose one of these:

- [Allow file changes only in projects](#allow-file-changes-only-in-projects). Agents can then still change the files of projects.
- Block `file_write`, `file_edit`, `file_apply_patch`, `browser:save` and `computer:download`. Agents can then still [make documents and images](#block-single-commands-and-files) on this machine.

## Allow file changes only in projects

With `changes_only_in_projects`, agents change files only in the [projects](/docs/projects/) of their space. What they can read stays the same. Set it at the top of the [limits file](#write-limits-in-a-file):

```toml
changes_only_in_projects = true
```

Agents can still change files in these places:

- Projects of the space and projects [shared with it for use](/docs/spaces/#share-something-with-another-space), with their worktrees wherever they are
- The scratch directory of the space
- The notes, plans and private [graphs](/docs/code/#graphs) that Caudra keeps for the agent, and the [memory collections](/docs/memory/global/#collections-and-spaces) that it can write to

Every other place is refused, such as your documents, settings in your home directory, folders of `PATH`, Caudra's own settings and your global skills. The limit holds for every tool that names the file it changes. That includes tools that make a document or an image or save a download.

- A new repository becomes a project when a session starts in it, so agents can change files there from the first message on.
- In any other folder, agents only read until you [make it a project](/docs/projects/#make-a-folder-a-project), also in a session that you started there. The refusal then names the folder and the `Projects` page.
- Your home directory never counts as a project, even after you choose `Split off` for it. Start the session in a folder below it instead.
- You can start a session in any folder and move one there with `/cd`. An [app](/docs/apps/triggers/#sessions-from-a-trigger) can start sessions only in projects.
- `false` in an inner space does not lift the limit of the space around it.

The limit does not hold for:

- Commands in the host shell, and the `git` and `gh` commands that [`pstack`](/docs/code/#pstack-scripts) runs. [Allow only commands that read](#allow-only-commands-that-read) or block the `shell` tool where that matters. Both also refuse `pstack`.
- Tools of MCP servers and plugins
- Files in a [computer](/docs/spaces/computers/)
- Agents of another space that are shared with this one. They work under their own limits.

Agents can still change project files that you or your CI run later, such as a script or a build file.

## Block single commands and files

`blocked` refuses calls of a tool that match a scope. Tool and scope are written as in a [permission rule](/docs/permissions/patterns/), and no mode and no approval lets such a call through.

- A scope for `shell` also holds for commands that run in a computer, and for a program named by its path. `rm *` covers `/bin/rm`.
- A scope for a file tool also holds for other tools that read or write the same files. A search that starts in a folder above them still finds them.
- An agent that may run a shell can often reach the same result with another command. Block the `shell` tool where that matters, or [allow only commands that read](#allow-only-commands-that-read).
- An agent that may write files can change a script that you run later. The choice [`Commands only in computers`](/docs/spaces/web/#create-a-space-on-the-page) blocks the shell and the file tools that change files. Agents can still make documents and images on this machine. To keep those in projects, [allow file changes only in projects](#allow-file-changes-only-in-projects).

## Limit websites

A host covers itself and all its subdomains, so `github.com` covers `api.github.com`. Write the host alone, without `https://`, a path, a port or `*.`.

The limit holds for:

- `webfetch`, with every redirect it follows
- Pages in the browser and pages drawn with `render.screenshot`
- Requests that apps send themselves
- Packages that Typst downloads
- The address of a remote MCP server that a project brings
- Pages from `render.html`, which load nothing from the web while a limit on websites holds

Computers that agents of the space create get the list as their [firewall](/docs/spaces/computers/#websites-a-computer-can-reach).

The limit does not hold for:

- `websearch`, which sends the query to a search service. To block it, name it in `tools` under `except`.
- MCP servers in your global `mcp.toml`, and servers that a project starts as a program on this machine. Limit them with `mcp_servers`.
- Requests of apps through a connection. Limit them with `connections`.
- Commands in the host shell, such as `curl`. Block the `shell` tool where that matters.
- Connections that an HTML page opens without loading anything, by WebRTC or by a link such as `preconnect`. The web UI shows a page as soon as an agent publishes it with `render.html` or writes an `.html` file in the project. Browsers offer no way to stop these connections. Where that matters, block `render:html` and every tool that can write files.

## Limit models and effort

`models.chat` covers every request an agent sends to a chat model, including titles, compaction, side questions and [structured answers](/docs/headless/structured/). `models.decisions`, `models.embeddings` and `models.images` cover decision models, embedding models and image generation. `effort` is the highest reasoning effort, such as `medium`. A request that asks for more goes out with that level, or with the lowest one the model has if that is higher.

- Under `except`, the name of a model blocks every other name of the same model: its releases, such as `-latest` or a date, its long context window (`-1m`) and variants such as `:free`. Where a provider has several names for a model, such as `openai/gpt-5.6` and `openai/gpt-5.6-sol`, each one blocks them all. Under `only`, a name allows itself and no other. Case does not matter. The same model at another provider, such as OpenRouter, needs its own entry.
- Each version of a decision model, such as `typesafe/jev-latest` and `typesafe/jev-1.16`, counts as a model of its own. To block them all, name `typesafe/jev-*`.
- A model such as `opencode/groq/openai/gpt-oss-120b` runs at Groq with your Groq account. The space has to allow this name, `groq/openai/gpt-oss-120b` and the account. The [budget](#set-a-budget) counts the price at Groq.
- ChatGPT draws an image with the help of a chat model. `models.images` decides about that request, and the tokens of the chat model count towards the [budget](#set-a-budget).
- If the space blocks the [image model](/docs/providers/#image-endpoints) you selected, Caudra uses the first allowed model of a signed-in backend. If there is none, the call is refused.
- A session that has no model of its own starts on your default model. If the space blocks that one, Caudra picks the recommended model of a signed-in provider that the space allows, or else one that the space names in full. If there is none, the first message is refused until you choose an allowed model.
- A model that you assigned to a [job](/docs/providers/#model-jobs) in `/model` never stops a session. When the space blocks the model or all its accounts, or has a [budget](#set-a-budget) in dollars and the price of the model is unknown, Caudra uses the model that does the job without your assignment, or turns the feature off. A blocked model that a task or a prompt profile names is refused.
- A blocked decision model turns off the features that need it. [Auto mode](/docs/permissions/auto-mode/) then asks about the calls that the model would have checked. [Content screening](/docs/permissions/auto-mode/#content-screening) is off in the space. If only the limits of a subagent or a persistent agent block the model, enforced content screening stays on and withholds what it cannot check.
- The name of an embedding model starts with the name of its [endpoint](/docs/providers/#embedding-endpoints), such as `openai/text-embedding-3-small`.

## Limit provider accounts

`provider_accounts` names accounts as `provider:name`. When the account Caudra would use is blocked, it takes another allowed account of that provider. Without one, requests to that provider are refused.

A key that only [image generation](/docs/tools/) uses has the account name `images`, such as `openai:images` or `fal:images`.

## Limit skills, prompt profiles and MCP servers

- A blocked skill is neither offered nor loaded. The files of the skill stay readable for agents that may read their folder.
- A session whose default prompt profile is blocked starts on the first allowed one. A session that was set to a blocked profile is refused until you choose another. A profile you block during a turn is refused from the next turn on.
- A blocked MCP server does not start for the space, and its tools, prompts and resources are not offered. After you allow it again, turn it on in `/mcp`, choose `Reconnect` in the server's menu in the web UI, or start a new session.

## Limit connections and repositories

`connections` limits which connected services agents and their apps may use. A connection is named `service:label` as on the `Integrations` page, and `github:*` covers all connections of a service. `repositories` limits what they reach there.

While repositories are limited, a request has to name one:

| Service | Allowed form |
| --- | --- |
| GitHub, Gitea, Forgejo, Codeberg | Requests under `repos/<owner>/<name>/` |
| Jira | Requests for an issue, whose key names the project |
| GitLab | None. Every request is refused. Apps can still use `issue` and `search`. |

GraphQL and searches over all repositories are refused, because their answers can hold any repository. So are requests that name a repository by its number, or by a name it had before it moved. Jira still answers for an issue under the key it had in another project, so an agent that knows the old key can reach it. Case does not matter in names. When the [issue search of an app](/docs/apps/#call-a-connection) names no repository, its results leave out the issues of blocked ones.

These two limits do not cover MCP servers, `pstack`, pages that `webfetch` or the browser opens, or `git` and `gh` in a shell.

## Set a budget

A budget is the most that a space and every space inside it may spend in a day, a week or a month. It is an amount in US dollars, a number of tokens, or both. Days start at midnight UTC, weeks on Monday.

```bash
caudra space set Release --budget 20/day
caudra space set Release --budget "5000000 tokens/week"
```

When a budget is spent, running replies finish and the next request is refused. Goals, messages and results of background work start no turn until the budget starts over or you raise it. Then the refused turn goes on by itself, unless you set [`resume_interrupted`](/docs/sessions/#agent-resume-interrupted) to `ask` or `off`. A turn [in a computer](/docs/spaces/computers/#sessions-in-a-computer-of-a-space) never goes on by itself. The [inbox](/docs/messaging/web/#the-inbox-in-the-web-ui) asks you once whether to raise the budget or to wait.

- Everything counts that a session of the space asks a model for: chat, titles, side questions, compaction, subagents, structured answers, decision models, embedding models and images. The requests of [`--bare` and `caudra batch`](/docs/headless/structured/) count too.
- Dollars are list prices, also when a subscription covers the request.
- What you spent before you updated to a version with spaces does not count. The [usage page](/docs/serve/usage/) still shows it.
- An image whose provider names no tokens counts with an estimate from its size.
- Caudra checks the budget before each request, so spending can pass the amount by what the running replies cost.
- Under a budget in dollars, a model without a known price is refused. Models of the built-in Ollama and llama.cpp providers count as free, and so does a decision or embedding model on your own network that has no known price. They go on after the amount is spent. For a chat model on another server of your own, set `pricing_input = 0` and `pricing_output = 0` in [`providers.toml`](/docs/providers/).
- A reply that was stopped counts with an estimate once the provider started to answer.
- A budget of $0 allows only models that cost nothing, and a budget of 0 tokens allows none. The inbox does not ask about either.

## Limit one subagent

An agent can pass `limits` to the [`task` tool](/docs/tools/). They hold for that subagent and for the subagents it starts, on top of everything the space says. A budget given this way counts from the start of the run, and starts over with its period while the run goes on.

## Limit one persistent agent

The definition of a [persistent agent](/docs/messaging/#persistent-agents) can hold limits of its own, on top of everything its space says. They are written in the same file format:

```bash
caudra agents edit release --limits release.toml
```

The limits hold for the conversation of the agent however it is opened, also when you continue it yourself with `caudra --session`. New limits hold at once, also while the conversation is open. For an agent on another machine they hold from the next message that wakes it. `caudra agents edit release --no-limits` removes them. Caudra refuses a `budget` in this file. Set `daily_usd` in the [definition](/docs/messaging/#chains-and-budgets) instead, or give the space of the agent a budget.

## What an agent sees

Agents are told their limits at the start of a session, and again when the limits change. Once you have a second space, they are also told the name of theirs. A refused call names what was refused and who refuses it:

| Message | What to do |
| --- | --- |
| `The space "Release" blocks the tool webfetch` | Allow the tool in the space named there. |
| `The space "Release" allows only commands that read` | Let the agent follow the advice after this sentence, or remove [`read_only_commands`](#allow-only-commands-that-read) from the limits of the space. |
| `The space "Release" lets agents change files only in the projects of their space` | Let the agent follow the advice after this sentence, [make the folder a project](/docs/projects/#make-a-folder-a-project), or remove [`changes_only_in_projects`](#allow-file-changes-only-in-projects) from the limits of the space. |
| `The space "Release" has spent its budget of $20 a day` | Raise the budget, or wait until it starts over. |
| `The space "Release" is paused` | Resume the space. |
| `The space "Release" does not allow every repository, and this call does not say which one it uses` | Name a repository in the request, or lift the limit. |
| `The baseline of all spaces blocks ...` | Change the baseline. It applies to every space. |

## Allow something from a chat

When a space blocks a call or a message, the chat shows how to lift that limit:

| Where | What to do |
| --- | --- |
| Web UI | Select `Allow in Release` on the card `Blocked by Release`. |
| Android app | Tap `Allow in Release` on the card of the call. |
| Terminal | Copy the [`caudra space allow`](/docs/cli/spaces/#allow-what-a-space-blocks) command below the refused call, and run it in a terminal outside Caudra. On a machine that a hub manages, run it on the hub. |

- The limit changes for every session in that space and in the spaces inside it. The web UI and the app show you what changes before they save it.
- When that space alone blocks `shell` and the refused command only reads, the web UI and the Android app also offer `Allow read-only commands in Release`. The command in the terminal then allows only [commands that read](#allow-only-commands-that-read).
- Caudra does not repeat the call. Ask the agent to try again. If the space refused your own message, send it again.
- In the web UI, `Open Release` replaces the button when no single name can be allowed, such as for a spent budget, a request that names no repository or a file outside the projects.
- A limit of one persistent agent has no button. [Change its definition](#limit-one-persistent-agent) instead.

## Block a tool from a permission prompt

Once you use spaces, you can answer a permission prompt by blocking its tool in the whole space. No session there asks about that tool again.

| Where | What to do |
| --- | --- |
| Web UI | Select `Block in Release`. A dialog such as `Block shell in Release?` lists the [open sessions that lose the tool](/docs/spaces/web/#see-who-a-change-affects). `Block` saves the limit and rejects the call. |
| Terminal | Choose `No, and tell the agent what to do instead`. Copy the [`caudra space block`](/docs/cli/spaces/#block-something-in-a-space) command below the text field, and run it in a terminal outside Caudra. On a machine that a hub manages, run it on the hub. |

- The limit covers every call of the tool. Blocking `shell` refuses all commands, also the ones you would allow. To refuse single commands, [write them under `blocked`](#block-single-commands-and-files).
- If you close the dialog without saving, the prompt still waits for your answer.
- `Undo` in the message that confirms the limit allows the tool again. The rejected call stays rejected.
- [Incognito chats](/docs/sessions/#incognito-sessions) do not offer `Block in Release`.
