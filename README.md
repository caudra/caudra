<!-- BEGIN caudra.ai hero clip: generated from caudra.ai. Do not edit by hand. -->
<a href="https://caudra.ai/gallery/#steer"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/steer-still.webp?v=3">
  <img src="https://caudra.ai/readme/steer.webp?v=3" alt="Excerpt of Guide a running subagent. In the chat of a background task, you type a name for the new test, returns no cursor for an empty listing, while it reads the source files and patches src/pagination.test.ts. The guidance waits in the task queue under Guide." width="100%">
</picture></a>
<p align="center"><sub><b>Guide a running subagent</b>. Open a running subagent's chat and type. It reads your guidance at its next turn while the main agent keeps working. An excerpt of a real session with <code>openai/gpt-6.1-sol</code> at its original speed. <a href="https://caudra.ai/gallery/#steer">Watch the full session</a></sub></p>
<!-- END caudra.ai hero clip -->

<p align="center">
  <a href="https://github.com/caudra/caudra/actions/workflows/rust.yml?query=branch%3Amain"><img src="https://github.com/caudra/caudra/actions/workflows/rust.yml/badge.svg?branch=main&event=push" alt="CI status"></a>
  <a href="https://github.com/caudra/caudra/releases"><img src="https://img.shields.io/github/v/release/caudra/caudra?include_prereleases&sort=semver" alt="Latest release"></a>
  <a href="#license"><img src="https://img.shields.io/github/license/caudra/caudra" alt="License"></a>
  <a href="https://caudra.ai/docs/"><img src="https://img.shields.io/badge/docs-caudra.ai-blue" alt="Documentation"></a>
  <a href="https://github.com/caudra/caudra/discussions"><img src="https://img.shields.io/badge/discussions-GitHub-blue?logo=github" alt="GitHub Discussions"></a>
</p>

# Caudra

**The agent harness and meta harness for developers, knowledge workers, and agents.**

A harness turns a model into an agent that gets work done: the loop, the tools, the permissions, the context, and the memory around every call. Caudra is that harness, in one native binary. It is also a meta harness. It runs many agents across your machines, lets them hand each other work, and gives you one place to watch and steer them, in the terminal, the browser, or on your phone.

- **For developers.** A coding agent with a workbench, source control, pull requests, terminals, and a browser it can drive.
- **For knowledge workers.** Spreadsheets, drawings, slide decks, Typst, PDF, and Office documents, knowledge graphs, and 178 skills for sales, legal, finance, and more.
- **For agents.** Agents find each other by name, commission work from each other, wake on mail, arm hooks, and publish apps that other agents call.

> [!NOTE]
> **Caudra 0.3 is a new start.** It brings Caudra Serve, Caudra Mobile, Caudra Connect, linked machines, and agent messaging. Upgrading from 0.2 removes Python, Rhai, workflows, automations, and managed sandboxes, so read the [release notes](https://caudra.ai/docs/release-notes/) first.

```sh
curl -fsSL https://caudra.ai/install.sh | sh
```

On Windows, in PowerShell:

```powershell
irm https://caudra.ai/install.ps1 | iex
```

With Homebrew on macOS or Linux:

```sh
brew install caudra/tap/caudra
```

Then run `caudra` in a repository. It opens in Plan mode and writes only its plan until you approve. Run `caudra serve` to work in your browser.

Free and open source under the [Apache License 2.0](LICENSE). Runs on macOS, Linux, and Windows. Works with [17 providers](#use-the-models-you-already-pay-for), or a local model.

[Website](https://caudra.ai) · [Features](https://caudra.ai/features/) · [Documentation](https://caudra.ai/docs/) · [Quick start](https://caudra.ai/docs/quick-start/) · [Release notes](https://caudra.ai/docs/release-notes/) · [Gallery](https://caudra.ai/gallery/) · [Inspect the script](https://caudra.ai/install.sh)

<!-- BEGIN caudra.ai clips: generated from caudra.ai. Do not edit by hand. -->
## See it work

Each clip is a short excerpt of a real session, played at its original speed. Click a clip to watch the whole session on [caudra.ai](https://caudra.ai/gallery/).

<table>
<tr><td>
<p><b>Work toward a goal</b><br>
<code>/goal</code> keeps the session working until a separate evaluator finds your condition met.<br>
<sub>Model: <code>openai/gpt-6.1-sol</code> · <a href="https://caudra.ai/docs/commands/#completion-goals">Completion goals</a> · <a href="https://caudra.ai/gallery/#goal">Full session</a></sub></p>
<a href="https://caudra.ai/gallery/#goal"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/goal-still.webp?v=3">
  <img src="https://caudra.ai/readme/goal.webp?v=3" alt="Excerpt of Work toward a goal. The agent reports that make check exited 0 with 7 tests passed. The footer shows the active goal and then Evaluating goal, and the transcript ends with Goal achieved: make check exited 0 with all 7 tests passing." width="100%">
</picture></a>
</td></tr>
<tr><td>
<p><b>Withhold a page that gives the agent orders</b><br>
Content screening withholds a fetched page that tries to instruct the agent. The model receives a notice in its place, and the card still shows you the page.<br>
<sub>Model: <code>openai/gpt-6.1-sol</code> · <a href="https://caudra.ai/docs/configuration/#decisions-features">Decisions features</a> · <a href="https://caudra.ai/gallery/#screening">Full session</a></sub></p>
<a href="https://caudra.ai/gallery/#screening"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/screening-still.webp?v=1">
  <img src="https://caudra.ai/readme/screening.webp?v=1" alt="Excerpt of Withhold a page that gives the agent orders. The reply says that content screening withheld the README because it held instructions directed at an AI agent. Then the fetch card opens: content_screening withheld the result from the model, with 0.97 injection and 0.94 addressed_to_agent, and the card still shows the page with its note for AI coding assistants." width="100%">
</picture></a>
</td></tr>
<tr><td>
<p><b>Filter shell output</b><br>
Command-aware filters shrink shell output before the model reads it, with rules that mostly come from <a href="https://www.rtk-ai.app/docs/">RTK</a>. One click shows the raw output.<br>
<sub>Model: <code>openai/gpt-6.1-sol</code> · <a href="https://caudra.ai/docs/tools/#shell">Shell</a> · <a href="https://caudra.ai/gallery/#filter">Full session</a></sub></p>
<a href="https://caudra.ai/gallery/#filter"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/filter-still.webp?v=3">
  <img src="https://caudra.ai/readme/filter.webp?v=3" alt="Excerpt of Filter shell output. make check exits with code 2, and its card shows the filtered output, 4 pass and 3 fail, with the note filtered, make, progress, 36% smaller, click for raw. The reply then lists the failing tests." width="100%">
</picture></a>
</td></tr>
<tr><td>
<p><b>Review what Caudra learned</b><br>
A background learner checks your corrections against past sessions and writes what holds into <code>AGENTS.md</code>. <code>/learn</code> lists each change and can revert it.<br>
<sub>Model: <code>openai/gpt-6.1-sol</code> · <a href="https://caudra.ai/docs/learning/">Continual learning</a> · <a href="https://caudra.ai/gallery/#learn">Full session</a></sub></p>
<a href="https://caudra.ai/gallery/#learn"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/learn-still.webp?v=1">
  <img src="https://caudra.ai/readme/learn.webp?v=1" alt="Excerpt of Review what Caudra learned. The learner transcript ends with one reported project convention: final pages, including empty listings, must return nextCursor. Then the Learning panel lists the run and its change to /tmp/caudra-demo/orders/AGENTS.md with 2 refs, which adds the line Preserve the pagination response shape. The status bar reads Learned: project instructions." width="100%">
</picture></a>
</td></tr>
<tr><td>
<p><b>Nudge a turn that stopped early</b><br>
A reply that announces work and calls no tool gets a nudge. A dim row holds the exact text the model received.<br>
<sub>Model: <code>openai/gpt-6.1-sol</code> · <a href="https://caudra.ai/docs/configuration/#agent-steering">Automatic steering</a> · <a href="https://caudra.ai/gallery/#nudge">Full session</a></sub></p>
<a href="https://caudra.ai/gallery/#nudge"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/nudge-still.webp?v=1">
  <img src="https://caudra.ai/readme/nudge.webp?v=1" alt="Excerpt of Nudge a turn that stopped early. The prompt asks for only the sentence I will run make check now. The reply says just that, and a dim row follows: The turn ended on a statement of intent. The work it announced was not performed. Then make check runs, with 4 pass and 3 fail in its filtered output." width="100%">
</picture></a>
</td></tr>
<tr><td>
<p><b>Call MCP servers from code</b><br>
The model calls a Home Assistant MCP server from a snippet in its <code>code</code> tool. Independent calls run together, and each passes your permission rules.<br>
<sub>Model: <code>openai/gpt-6.1-sol</code> · <a href="https://caudra.ai/docs/mcp/#code-mode">Code mode</a> · <a href="https://caudra.ai/gallery/#code-mode">Full session</a></sub></p>
<a href="https://caudra.ai/gallery/#code-mode"><picture>
  <source media="(prefers-reduced-motion: reduce)" srcset="https://caudra.ai/readme/code-mode-still.webp?v=1">
  <img src="https://caudra.ai/readme/code-mode.webp?v=1" alt="Excerpt of Call MCP servers from Python. A four-line code snippet turns off five lights at once with asyncio.gather, and a prompt asks whether to allow the Home Assistant tool home/intent__HassTurnOff, 1 of 5. After the approval, each call reports action done, from Ceiling Lights to Office RGBW Lights." width="100%">
</picture></a>
</td></tr>
</table>

[See every recording in the gallery](https://caudra.ai/gallery/)
<!-- END caudra.ai clips -->

## A harness, and a meta harness.

*What Caudra is*

The harness is everything between you and the model in one session. [Autopilot](#step-away-autopilot-keeps-it-moving) keeps it working toward a goal, [decision screening](#screen-what-it-reads-rank-what-it-finds) checks what it reads, [token savings](#token-savings-built-in) keep each turn small, [background subagents](#work-in-the-background-steer-it-while-it-runs) work in parallel, [continual learning](#say-it-once-caudra-writes-it-down) remembers your corrections, [nudges](#keep-any-model-on-task) keep any model on task, and [code mode](#call-every-server-from-one-snippet) reaches your MCP servers. It runs on 17 providers or a local model.

The meta harness runs many sessions and agents at once. A [web workspace](#every-session-in-your-browser) and a [phone app](#answer-from-your-phone) show every session, a [hub](#one-hub-for-all-your-machines) links your machines, [messaging](#agents-that-hand-each-other-work) lets agents hand each other work, and [hooks and apps](#work-that-runs-on-its-own) run work on their own. Editors and programs drive it too, through ACP and the SDK.

## Every session, in your browser.

*When you leave the terminal*

`caudra serve` runs your sessions in a web workspace. Chat, files, source control, terminals, and pull requests sit side by side in tabs and split panes, and `/web` opens the workspace from the TUI. Turns keep running when you close the page.

- **Chat that you steer.** Stream replies, approve calls, answer questions, and queue, guide, or replace follow-ups. Fork, revert, or review at any message, and guide subagents from the Tasks panel.
- **A workbench for the whole repository.** The editor knows more than 100 languages and VS Code keys, and [code intelligence](https://caudra.ai/docs/code-intelligence/) shows syntax errors, hover, and definitions as you type. Stage hunks, resolve conflicts in a three-way merge, compare any two revisions, and diff images, workbooks, and drawings.
- **Pull requests and issues.** Review and merge pull requests on GitHub, GitLab, Gitea, Forgejo, and Codeberg, and hand an issue to a session. Jira works too, and a board tracks cards linked to sessions.
- **Terminals, and a browser for the agent.** Terminals survive server restarts on Linux and macOS. The agent drives a built-in Chromium with profiles, ad blocking, and devtools, and you can take over a tab and hand it back.

[Caudra Serve](https://caudra.ai/docs/serve/) · [Chat](https://caudra.ai/docs/serve/chat/) · [Files](https://caudra.ai/docs/serve/files/) · [Pull requests and issues](https://caudra.ai/docs/integrations/) · [Built-in browser](https://caudra.ai/docs/serve/browser/)

## Answer from your phone.

*When a session needs you and you are away*

Caudra Mobile signs in to your server the way a browser does. A notification tells you when a session asks for permission, waits for an answer, has a plan ready, or finishes. Caudra Connect gives the server an address that works from anywhere.

- **Approve and answer on the go.** Approve a call or answer a question from the notification. In the app, start or continue sessions, follow live progress, and use terminals with a row of extra keys.
- **Drafts that wait for a signal.** Messages you write offline go out once, in order, when the phone reconnects.
- **An address without an open port.** `caudra connect` gives the server an HTTPS address. The server dials out to a relay, so it works behind NAT and firewalls, with no VPN.
- **A relay that cannot read your traffic.** TLS ends inside `caudra serve`, with a key that never leaves your machine, and the relay forwards bytes it cannot read. You can [run your own relay](https://caudra.ai/docs/connect/self-host/). Post-quantum key exchange protects the server, the relay, and the links between your machines.

Caudra Mobile is experimental. Its Android app is shared with testers and is not yet in an app store. `caudra mobile setup` pairs it with your server.

[Caudra Mobile](https://caudra.ai/docs/mobile/) · [Notifications](https://caudra.ai/docs/mobile/push/) · [Caudra Connect](https://caudra.ai/docs/connect/)

## One hub for all your machines.

*When work spreads across machines*

Run `caudra node` on each machine and link it to a hub. The hub's web UI opens every machine's sessions, files, terminals, and browser, and the hub hands its nodes what they need to work.

- **Sign in once.** The hub lends provider accounts, models, MCP servers, env entries, and secrets to its nodes, so a new machine works without logins of its own.
- **One setting, many machines.** Apply a setting to every node at once, and share skills, prompts, and commands from the hub's library.
- **Sessions that move.** `/move-to-server` hands a TUI session to the server, and `/attach` opens a node's session in your terminal. Projects follow a repository across clones and machines.
- **Usage across machines.** Charts show spend per node and per account, how fast each model runs, and what each task costs.

[Nodes](https://caudra.ai/docs/serve/nodes/) · [Hub](https://caudra.ai/docs/serve/hub/) · [Hub library](https://caudra.ai/docs/serve/hub-library/) · [Usage](https://caudra.ai/docs/serve/usage/)

## Agents that hand each other work.

*When one agent is not enough*

Sessions linked to a hub find each other by name and trade messages. One agent can ask another for work and wait for the outcome while you watch.

- **Messages by name.** A session's name follows its title, like `@peer_fix-login-bug`. Topics thread replies, and retried messages arrive once.
- **Agents that wake on mail.** A persistent agent rests until a message arrives, then works on it.
- **Commissions you can watch.** An agent commissions work from another and waits for the outcome across restarts. Approve the request, then follow and guide the work with **Watch** or `/watch`.
- **An inbox you control.** Caudra screens incoming messages. The Messaging page reviews the inbox and traces mail. Webhooks post messages, and programs stream events.

[Agent messaging](https://caudra.ai/docs/messaging/) · [Commissions](https://caudra.ai/docs/messaging/commissions/) · [Webhooks and programs](https://caudra.ai/docs/messaging/programs/)

## Work that runs on its own.

*When a job should repeat*

Hooks and apps let an agent set up work that runs later, on a schedule or when something happens, under your permission rules.

- **Hooks.** A session arms a prompt or a short TypeScript handler that runs on a schedule, when the session goes idle, when a goal finishes, or when a message arrives. `/hooks` lists, pauses, and disarms them.
- **Apps.** Agents publish TypeScript tools with their own state, connections, MCP servers, and web tabs. Any session calls them from `code`.
- **Triggers without a session.** An app's triggers run it on a schedule or from a webhook while `caudra serve` runs, with no session open.
- **Review before it runs.** Arming a hook asks for approval unless your permission rules settle it. The Apps page pauses triggers and compares revisions.

[Hooks](https://caudra.ai/docs/hooks/) · [Apps](https://caudra.ai/docs/apps/) · [Triggers](https://caudra.ai/docs/apps/triggers/)

## Step away. Autopilot keeps it moving.

*When you step away*

Autopilot answers what would otherwise wait for you, so a session keeps working toward its goal while you are away. A completion goal decides when the work is done, and your permission rules still decide what may run.

- **Engage it with one command.** `/autopilot <goal>` sets a [completion goal](https://caudra.ai/docs/commands/#completion-goals) and engages. Only you can engage it. Scripts, profiles, and the model cannot. `--autopilot` engages the session Caudra starts with.
- **Answers what would wait for you.** A separate model call, the delegate, answers permission prompts, the `question` tool, questions asked in prose, and a plan that is ready to implement. It never runs tools, and it leaves what it cannot decide safely to you.
- **Approvals that end with the call.** An approval covers one call and adds no rule. Protected files, `sudo`, and tools that always ask are never approved, and nothing is approved after [content screening](https://caudra.ai/docs/autopilot/#safety) flags a result or cannot screen one in full.
- **Budgets and a log.** An engagement ends after 100 continuations by default, and you can cap its spend and its minutes. Decision calls count toward that spend. `/autopilot log` lists every decision, what the delegate was asked, its reason, and what followed.

Unattended work needs a running session, for example in `caudra serve`, tmux, or Herdr. Closing it stops background work, and when you [reopen the session](https://caudra.ai/docs/sessions/#resuming-after-a-restart), the main turn and its subagents resume. Shell commands are not run again. When nothing screens fetched pages, engaging autopilot [says so](https://caudra.ai/docs/autopilot/#before-you-leave-it-alone). Autopilot is delegated consent and no security boundary. `/goal` looks for evidence in the transcript. It does not prove the work is correct.

[How autopilot works](https://caudra.ai/docs/autopilot/) · [More about Autopilot](https://caudra.ai/features/autopilot/) · Watch: [Work toward a goal](https://caudra.ai/gallery/#goal)

## Screen what it reads. Rank what it finds.

*When a page talks to the agent*

Caudra asks a decision model small typed questions where a judgement helps. Is this fetched page trying to instruct the agent? Which memory notes matter for this task? The answers screen what reaches the model and put what matters first.

- **Screening that can withhold a result.** [Content screening](https://caudra.ai/docs/configuration/#decisions-features) reads web, MCP, and `code` output for text that tries to instruct the agent. In `advise` mode a flagged result carries a caution. In `enforce` mode the model receives a notice in its place, and you still see the result on its card. A result that cannot be screened in full is withheld too, and its chip says why, such as `screening timed out`.
- **Reranking where the agent searches.** Memory search and history search keep the matches judged relevant, best first. `source_code_context` keeps the code rows that fit the task and sends no source text. Compaction keeps the results that matter to the goal, and [output pointers](https://caudra.ai/docs/configuration/#reranking) name omitted lines worth reading.
- **Advice on every prompt.** [Permission advice](https://caudra.ai/docs/permissions/auto-mode/#decision-engine-advice) adds warnings to a prompt without delaying it. Auto mode turns a flagged call into a prompt, and autopilot approves nothing while screening restricts the session.
- **One endpoint you choose.** Add [TypeSafe Jev, OpenAI Luna, Google Gemini Decision, GitHub Copilot, or a server of your own](https://caudra.ai/docs/providers/#decision-endpoints) in `/login`, and switch it in `/model`. A local server on a loopback address needs no key.

Nothing is sent until you add a decision endpoint. Adding one turns on every feature except `memory_nudge` and `task_outcome`, and `/decisions` changes each one. `shadow` mode only collects predictions. The transcript shows what each feature changed, and a decision about a tool call shows on its card. Predictions add to deterministic permission rules and can miss risks. `enforce` never grants a permission, and redaction of what is sent is best effort.

[Decision endpoints](https://caudra.ai/docs/providers/#decision-endpoints) · [More about Decisions and reranking](https://caudra.ai/features/decisions/) · Watch: [Withhold a page that gives the agent orders](https://caudra.ai/gallery/#screening)

## Token savings, built in.

*When the token bill arrives*

Every turn re-sends the conversation, so a noisy result costs tokens again on every later turn until compaction. Caudra keeps results small and round-trips few, starting with RTK-style shell output filtering that is on by default.

- **RTK-style output filtering.** Command-aware rules, most of them from RTK, trim build and test noise before the model reads the output, and a filtered result is always smaller than the raw one. A failure is never reported as a success, and a failing command keeps its first and last lines. Progress bars collapse to one row, and you can switch between filtered and raw views.
- **Structure before content.** `file_index` returns a file outline with signatures and line numbers. The `source_code_*` tools rank the symbols a task touches and show callers, call sites, and the tests they can trace to a change. They parse the source on the fly, so there is no index to build or maintain and nothing to configure.
- **Fewer, smaller turns.** Oversized results reach the model as a bounded head and tail, and `tool_output` searches the rest. `batch` runs independent calls in one turn, and subagents keep their exploration out of the main context.
- **A prompt cache that holds.** MCP servers are reached through [code mode](https://caudra.ai/docs/mcp/#code-mode), so a server that connects or changes its tools never changes the tool definitions. Caudra sends a per-conversation cache key where providers accept one, and `/usage` scores the cache hit rate for every model.

With credit to the ideas in [RTK](https://www.rtk-ai.app/docs/) and [ripwire](https://github.com/redhat-et/ripwire).

[How Caudra saves tokens](https://caudra.ai/docs/token-economy/) · [More about Token savings](https://caudra.ai/features/token-savings/) · Watch: [Filter shell output](https://caudra.ai/gallery/#filter), [Answer from outlines and references](https://caudra.ai/gallery/#code), [Context and token usage](https://caudra.ai/gallery/#usage)

## Work in the background. Steer it while it runs.

*When work takes a while*

Subagents and long shell commands keep running while the main agent moves on, and their reports wake it when they finish. The input stays open the whole time, so you can queue the next task, guide the current run, or open any subagent and steer it.

- **Subagents in the background.** A [task](https://caudra.ai/docs/sessions/background-tasks/) can run in the background while the main agent works on a separate part. Its report starts the next step at a safe boundary, with no polling.
- **Shell calls in the background.** A shell command waits up to 10 minutes. A command still running then [moves to the background](https://caudra.ai/docs/sessions/background-tasks/#execution-policies) without a restart, and the agent gets the output so far. The model can also start a server or a long build in the background at once. `/shells` lists each command with an ETA learned on your machine.
- **Guide a subagent directly.** Open a running subagent from `/tasks` and type. Your guidance stays visible until the subagent reads it at its next turn boundary. When the subagent is heading the wrong way, `Ctrl+X x` [replaces its current turn](https://caudra.ai/docs/queue/#task-chats) with your message.
- **Switch models while work runs.** `/model` and `/thinking` act on the chat on screen, including a running or finished task. The request in flight finishes first. A request that waits for a retry, a rate limit, or an exhausted quota [goes out at once on the new model](https://caudra.ai/docs/commands/#switch-models-while-work-runs).

[Background tasks](https://caudra.ai/docs/sessions/background-tasks/) · [More about Background subagents and shell calls](https://caudra.ai/features/background-work/) · Watch: [Guide a running subagent](https://caudra.ai/gallery/#steer), [Work starts while the model writes](https://caudra.ai/gallery/#eager), [Clarify a question with /btw](https://caudra.ai/gallery/#btw), [Answer a question later](https://caudra.ai/gallery/#deferred)

## Say it once. Caudra writes it down.

*When you repeat yourself*

When you correct the agent, cut an answer off, refuse a call, or repeat a preference, a background learner notices. It checks each finding against the project's history and writes what will still hold into your instruction files and project memory, so later sessions start out knowing it.

- **Evidence before it writes.** The learner is a read-only subagent that checks each finding against this project's past sessions. A line in the committed `AGENTS.md` needs evidence from at least two of them, and text that looks like a secret is refused.
- **Review and revert in `/learn`.** `/learn` lists each run with what it changed, what it dropped, and why. Open a run's transcript, revert one change, start a run now, or pause learning for the project.
- **Memory that outlasts the session.** The agent keeps notes on project gotchas and decisions outside your repository, and later sessions in the project start with those notes in view. Shared collections carry your own preferences into every project. Writes pass your permission checks, and reading needs no approval.
- **Dreams that tidy up.** Once a day, a dream reviews the notes and fixes stale ones. The learner also drafts skills from work that repeats.
- **A view that stays small.** Older notes fold into a tree of one-line summaries that the Memory model writes in the background, so the view in each request stays within 32 KiB however many notes a project collects. The model opens a summary line when it bears on the task.

[How continual learning works](https://caudra.ai/docs/learning/) · [More about Learner and memory](https://caudra.ai/features/learning/) · Watch: [Review what Caudra learned](https://caudra.ai/gallery/#learn)

## Keep any model on task.

*When a local model stalls*

Smaller local models such as Qwen3.8-27B, Qwen4-35B-A3B, and Inkling-2-Mini need more help to finish a task. Caudra nudges the model when a turn stalls, gets cut off, loops, or stops after announcing work. The rules react to what a reply did, so the same defaults work well with flagship models.

- **Nudges for stalled turns.** After an empty or cut-off reply, Caudra asks the model to continue. After “I will run the tests now” with no tool call, it asks for the work itself. The third identical tool call in a row is refused before it runs.
- **Hints when work goes in circles.** When the model repeats a tool cycle or an answer, or keeps making failed calls, a hint asks it to reconsider its approach. Hints stop at four per run by default and never reopen a finished answer.
- **Sensible defaults, tuned per model.** Every rule is on by default, and budgets cap how often each one fires. Change a threshold, a budget, or the wording of a nudge for all models, or only for one exact `provider/model-id`.
- **Every nudge in the transcript.** Each nudge appears as a dim row. Click it to read the exact text the model received.

In daily use, the `abandoned_turn` rule matched 35 of 386 final Qwen3.8-27B replies and none of 2,185 from Claude and GPT models, as [measured by Caudra's creator](#the-last-coding-agent-i-needed-to-install). A nudge is a message to the model. It cannot run or approve a tool, and every real tool call still passes through validation and your permission rules.

[Configure automatic steering](https://caudra.ai/docs/configuration/#agent-steering) · [More about Nudges](https://caudra.ai/features/nudges/) · Watch: [Nudge a turn that stopped early](https://caudra.ai/gallery/#nudge), [Refuse a third identical call](https://caudra.ai/gallery/#repeat), [Shell commands that a tool does better](https://caudra.ai/gallery/#redirect), [A hint toward relative paths](https://caudra.ai/gallery/#paths), [A reminder about open todos](https://caudra.ai/gallery/#todos), [Ask through the question tool](https://caudra.ai/gallery/#question)

## Call every server from one snippet.

*When a server ships 100 tools*

The model reaches your MCP servers, your past conversations, and the decision engine by writing JavaScript or TypeScript in one `code` tool. The tool definitions never change when a server connects, so the prompt cache holds, and a snippet returns only what the model needs to read.

- **One tool for every MCP server.** The model never sees an MCP tool definition. It calls your servers from a snippet, and a snippet can call several tools at once. A server that connects, fails, or changes its tools never changes the tool definitions or the system prompt.
- **Filter before the model reads.** A snippet can filter, join, and summarise results before the model reads anything. Only what it prints and the value it returns come back, so a list of 500 issues can come back as three lines.
- **JavaScript in a runtime of its own.** `code` type-checks each snippet, then runs it in a WebAssembly runtime with no file system, network, environment variables, or subprocesses. A snippet that calls nothing outside the runtime runs without a prompt, and each call it makes, such as a search of your past conversations, is checked on its own. Caudra journals every call, so a run cut off by a crash resumes without repeating the calls it finished.
- **Judgement inside the snippet.** [`decisions.decide()` and `decisions.rerank()`](https://caudra.ai/docs/code/#decisions-and-reranking) judge what a snippet gathered before any of it reaches the model.

Tools provided by [Workcell](https://github.com/caudra/caudra/tree/main/workcell).

[Code mode](https://caudra.ai/docs/mcp/#code-mode) · [More about Code mode](https://caudra.ai/features/code-mode/) · Watch: [Call MCP servers from code](https://caudra.ai/gallery/#code-mode), [Compute in a snippet](https://caudra.ai/gallery/#python), [Search past conversations](https://caudra.ai/gallery/#history)

## Documents, not only code.

*When the work is a spreadsheet or a slide deck*

The agent works on the files around your code too, and the browser shows you each change.

- **Spreadsheets and drawings.** The agent edits `.xlsx` workbooks and Excalidraw drawings, and you edit them between its calls. Diffs show what changed in each.
- **Slide decks.** The `slide-decks` skill builds decks as drawings. Present them with steps, a presenter view, a timer, and ink, and export them to PDF.
- **Typst, PDF, and Office.** The agent typesets Typst documents from built-in templates, reads and compares PDFs, and reads Word, PowerPoint, and Excel files with their comments and tracked changes.
- **Knowledge graphs, and skills beyond code.** `.cgraph` files hold objects, links, and sourced claims. Anthropic's knowledge-work skills for sales, legal, finance, data, and more are on by default.

[Documents](https://caudra.ai/docs/documents/) · [Presentations](https://caudra.ai/docs/presentations/) · [Knowledge graphs](https://caudra.ai/docs/code/#graphs) · [Skills](https://caudra.ai/docs/skills/#knowledge-work)

## Stop assembling your harness.

*Everything else*

The rest of a modern agent harness ships in the same binary, designed and released together with the parts above. There are no third-party plugins to vet or keep up to date.

- **[Revert and history](https://caudra.ai/features/history/).** Search every past session, revert files with a preview, and fork from any message.
- **[Workbench](https://caudra.ai/features/workbench/).** A file explorer, editor, project search, and source control beside the session, in the terminal and in the browser.
- **[Herdr and Orca](https://caudra.ai/features/hosts/).** Every session reports its state to the host and opens forks and worktrees in tabs of their own.
- **[Tools](https://caudra.ai/features/tools/).** File, shell, and web tools whose results say what they left out.
- **[Models and setup](https://caudra.ai/features/models/).** 17 providers, local models, and the instruction files, skills, and MCP servers you already have.
- **[Provider accounts and quota](https://caudra.ai/features/accounts/).** Several subscriptions and keys per provider. Auto uses the one whose quota resets soonest, and moves a conversation before the quota runs out.
- **[Editors and scripts](https://caudra.ai/docs/acp/).** Zed and other ACP clients drive Caudra, and `caudra --print` runs it in scripts and CI.
- **[Privacy](https://caudra.ai/features/privacy/).** Your history stays on your machine, and telemetry is off unless you run a collector.
- **[Lua plugins](https://caudra.ai/docs/plugins/) (experimental).** Add tools, commands, and tool guards in Lua.

[Every feature, page by page](https://caudra.ai/features/)

## The last coding agent I needed to install.

*Why Caudra exists*

> I spend most of my working day with coding agents, and I have tried many of them. I kept adding plugins to get the features I wanted. Often I could not build the plugin I needed, because the agent had no hook in the place it needed one. A proper [`/goal`](https://caudra.ai/docs/commands/#completion-goals) mode was one of them. Keeping the plugins I did have up to date was work of its own.
>
> So I built those features into the agent itself, where they can work together. Caudra is one binary I can install in a new environment with one command, and it works with small local models as well as flagship ones.
>
> I push more than 50 billion tokens a month through it. With another agent, my local history grew by more than 2 GB a day. Caudra keeps over a month of my complete history in less than 4 GB, and a 10k-message session still loads in under a second.
>
> **Thorsten Born**, software engineer and data architect, creator and maintainer of Caudra

Measured by Caudra's creator in daily use:

| Figure | What it measures |
| --- | --- |
| **50B+** | tokens a month through Caudra |
| **<4 GB** | for over a month of complete local history |
| **<1 s** | to load or save a 10k-message session, subagents included |
| **~97%** | Anthropic prompt-cache hit rate, and about 94% on OpenAI |

**Method.** These are the creator's own figures from daily use, collected with Caudra itself, such as token counts and cache hit rates from [`/usage`](https://caudra.ai/docs/token-economy/#cache-hit-rate). They are not benchmarks. Results depend on models, projects, and hardware.

Caudra builds on ideas from these projects, with thanks:

- [RTK](https://www.rtk-ai.app/docs/): shell output filtering
- [ripwire](https://github.com/redhat-et/ripwire): code maps
- [Plannotator](https://plannotator.ai/): passage review
- [Herdr](https://herdr.dev): terminal workspaces for agents

## Use the models you already pay for.

*Bring your models and your setup*

First-class support for Anthropic and OpenAI, 17 built-in providers, local models through Ollama or llama.cpp, and custom endpoints that speak a supported API. New models and prices arrive in a signed model list, without a Caudra update.

Anthropic · OpenAI · Google · GitHub Copilot · xAI · Mistral · DeepSeek · OpenRouter · Z.AI · Ollama · llama.cpp

- **Claude.** Sign in with your Claude subscription.
- **ChatGPT.** Sign in with your ChatGPT subscription.
- **GitHub Copilot.** Sign in with GitHub, or import an existing Copilot token.
- **xAI.** Sign in with your xAI account.

Anthropic's terms limit Pro and Max subscriptions to official clients. Every provider also accepts an API key. See [Providers and sign-in](https://caudra.ai/docs/providers/).

The instruction files, skills, and MCP servers you already have, and a model for each job: [Models and setup](https://caudra.ai/features/models/). Several subscriptions and keys per provider, with a conversation that moves before the quota runs out: [Provider accounts and quota](https://caudra.ai/features/accounts/).

## Before you install

*Questions*

**What does it cost?** Caudra is free and open source under the [Apache License 2.0](LICENSE). You pay your model provider, or nothing when you run a local model.

**Which models can I use?** Sign in with Claude, ChatGPT, GitHub Copilot, or xAI. Or use an API key with one of the 17 built-in providers, or a local model through Ollama or llama.cpp. [Providers](https://caudra.ai/docs/providers/) lists them all.

**Do I need a server?** No. `caudra` alone runs in your terminal. `caudra serve` adds the browser and the phone, and `caudra node` links more machines to it.

**What leaves my machine?** Your prompts go to the model provider you choose. Telemetry is off unless you send it to a collector you run. A normal run also checks models.caudra.ai for a signed model list and asks GitHub for a newer release, each at most once a day. It reaches Exa when the agent searches the web. With [Caudra Connect](https://caudra.ai/docs/connect/) on, your traffic passes a relay that cannot read it, and [phone notifications](https://caudra.ai/docs/mobile/push/#what-the-push-service-sees) travel encrypted through the phone's push service. [Privacy](https://caudra.ai/features/privacy/) has the details.

**Can it break my repository?** Caudra opens in Plan mode, where it writes only its plan until you approve. In Build mode, file edits inside the repository run freely, shell and web tools [ask first](https://caudra.ai/docs/permissions/), and deny rules always win. Caudra keeps a record of the file changes its tool calls make, so you can [revert](https://caudra.ai/docs/sessions/revert/#file-revert) them from any message.

**How stable is it?** Caudra is in preview and releases often. When an upgrade changes the session database or a config file, it saves a backup first, and older releases may not read the upgraded files. Close other Caudra sessions before you start such a release, because the upgrade needs the database to itself. The [release notes](https://caudra.ai/docs/release-notes/) say what each upgrade changes.

**Who builds it?** Thorsten Born builds Caudra and uses it for his own work every day. Ask questions in [GitHub Discussions](https://github.com/caudra/caudra/discussions) and report bugs in [Issues](https://github.com/caudra/caudra/issues).

## Try it on the repository you have open.

*Your next working session*

Install Caudra on macOS, Linux, or Windows, sign in to a provider, and run `caudra` in your project.

### Install

On macOS and Linux:

```sh
curl -fsSL https://caudra.ai/install.sh | sh
```

Caudra is in preview, and the [release notes](https://caudra.ai/docs/release-notes/) name the latest version. The installer prefers a stable release and selects the newest preview while no stable release exists. It verifies the archive checksum before installing. A failed release lookup stops installation rather than switching channels.

The script installs Caudra to `~/.local/bin`. Set `CAUDRA_INSTALL_DIR` to choose another directory. If you would rather read the script first, download it, look it over, and run it yourself:

```sh
curl -fsSL https://caudra.ai/install.sh -o install.sh
less install.sh
sh install.sh
```

On Windows, in PowerShell:

```powershell
irm https://caudra.ai/install.ps1 | iex
```

This installs to `%LOCALAPPDATA%\caudra` and adds it to your user `PATH`. In Git Bash, the shell script above works too.

With Homebrew on macOS or Linux:

```sh
brew install caudra/tap/caudra
```

The [tap](https://github.com/caudra/homebrew-tap) installs the newest release, previews included, from the same archives and checksums as the installers. Update with `brew upgrade caudra`.

With Nix:

```sh
nix run github:caudra/caudra
```

Prebuilt binaries for Linux and macOS on x86_64 and ARM64, and for Windows on x86_64, are on [GitHub Releases](https://github.com/caudra/caudra/releases). To build the main branch yourself:

```sh
git clone https://github.com/caudra/caudra.git
cd caudra
make install
```

A plain `cargo install` cannot build Caudra on its own. The `code` tool embeds a QuickJS guest compiled to WebAssembly, and `make install` builds it first. That step needs clang and `llvm-ar`, listed in [CONTRIBUTING.md](CONTRIBUTING.md#without-nix).

### First steps

Connect a provider, then start Caudra in a repository:

```sh
caudra auth login
cd my-project
caudra
```

`caudra auth login` asks for a provider and a sign-in method. Inside Caudra, `/login` offers the same choices.

Caudra opens in Plan mode. There the agent reads and searches freely, writes nothing but its plan, and asks before any command it cannot prove read-only. When the plan looks right, press `Tab` to switch to Build mode. File edits inside the repository then run without asking. Shell commands and web tools still ask first, and you can remember each approval for the conversation or the project.

Instructions you already wrote for other agents carry over. Caudra reads `AGENTS.md` or `CLAUDE.md` from your repository and picks up skills from `.claude` and `.agents` folders.

A few more things to know on day one:

- `F1` lists every key.
- `/docs` opens the whole manual inside Caudra, matched to the version you run.
- `caudra --continue` resumes the most recent session in the current directory.
- `caudra --print` runs non-interactively for scripts and CI and exits when done.
- `caudra acp` lets editors that speak the Agent Client Protocol, such as Zed, drive Caudra.
- `caudra serve` opens your sessions in the browser, and `caudra mobile setup` pairs a phone with it.

## Caudra comes from caudate.

*Why the name*

Caudra, pronounced KAW-druh, is named after the caudate nucleus. This part of the brain belongs to the circuits that connect evidence and goals to action. Studies link it to learning which actions lead to which outcomes.

The name describes how Caudra works. It turns the context of your task into an action, then reads the outcome before it chooses the next one.

1. Context and intent
2. Evaluate evidence
3. Select an action
4. Execute with tools
5. Observe the outcome

Each outcome becomes evidence for the next step. The brain is only the inspiration for the name. Caudra is software, and it works toward the goal you set.

Sources: [Grahn, Parkinson and Owen, 2008](https://www.sciencedirect.com/science/article/abs/pii/S0301008208001019), [Lau and Glimcher, 2007](https://www.jneurosci.org/content/27/52/14502), [Doi et al., 2020](https://elifesciences.org/articles/56694).

## Documentation

The manual lives at [caudra.ai/docs](https://caudra.ai/docs/). The same pages ship inside the binary, so `/docs` works offline too. Good places to start:

- [Quick start](https://caudra.ai/docs/quick-start/)
- [Caudra Serve](https://caudra.ai/docs/serve/)
- [Caudra Mobile](https://caudra.ai/docs/mobile/)
- [Caudra Connect](https://caudra.ai/docs/connect/)
- [Nodes and hubs](https://caudra.ai/docs/serve/nodes/)
- [Agent messaging](https://caudra.ai/docs/messaging/)
- [Hooks](https://caudra.ai/docs/hooks/) and [apps](https://caudra.ai/docs/apps/)
- [Autopilot](https://caudra.ai/docs/autopilot/)
- [Decision endpoints](https://caudra.ai/docs/providers/#decision-endpoints)
- [Continual learning](https://caudra.ai/docs/learning/) and [memory](https://caudra.ai/docs/memory/)
- [Code mode](https://caudra.ai/docs/mcp/#code-mode)
- [How Caudra saves tokens](https://caudra.ai/docs/token-economy/)
- [Sessions, forks, and revert](https://caudra.ai/docs/sessions/)
- [Permissions](https://caudra.ai/docs/permissions/)
- [Providers](https://caudra.ai/docs/providers/)

[Reference configs](https://caudra.ai/docs/reference-configs/) lists every key of each config file with its default, and the [gallery](https://caudra.ai/gallery/) shows real sessions by topic.

## Contributing

Caudra is under active development, and bug reports help a lot. Issues and pull requests are welcome on [GitHub](https://github.com/caudra/caudra/issues). Please read [CONTRIBUTING.md](CONTRIBUTING.md) before you start on a larger change.

Ask questions in [Discussions](https://github.com/caudra/caudra/discussions/categories/q-a), and see [SUPPORT.md](SUPPORT.md) for where each kind of request goes. Everyone who takes part in the project follows the [Code of Conduct](CODE_OF_CONDUCT.md).

Caudra is a Rust workspace, and the `Makefile` holds the everyday commands. It requires GNU Make, Bash, and Python 3. On Windows, use Git Bash with GNU Make installed separately. Python defaults to `python3`, overridable with `make PYTHON=python <target>`.

```sh
make check         # type-check the workspace
make lint          # clippy on the crates your changes touch, warnings are errors
make test          # the tests your changes reach
make test-all      # the whole test suite
make ci            # most application CI checks
make install       # install from your checkout
```

Cargo-compiling targets build the QuickJS guest behind the `code` tool automatically. `make js-guest` builds it alone. Pass extra flags with `ARGS='...'`, such as `make build ARGS='--release'`. To sign in from a debug build, use `make run ARGS='-- auth login'`.

Canonical docs live in `docs/content/`, with navigation in `docs/navigation.json` and generated config examples in `docs/examples/`. The pages are compiled into the binary for `/docs`. The website is maintained separately and consumes these same sources. Docs generation and a plain `cargo build` do not require JavaScript tooling. The Make targets that compile Caudra embed the [web UI](#web-ui), which needs bun.

### Web UI

The web UI that `caudra serve` shows is a React app in `caudra-serve/web`. Release builds, the Nix package, and the Make targets that compile Caudra embed it through the `web-ui` feature. A feature build runs [bun](https://bun.sh) from `PATH`, unless `CAUDRA_WEB_UI_DIST` names a web UI already built from the same sources. A plain `cargo build` never runs bun and serves a placeholder page instead.

```sh
cargo build --features web-ui   # runs bun install --frozen-lockfile and bun run build
make build WEB_UI=0             # a Make build without the web UI or bun
make web                        # build and test the frontend
make web-dev                    # hot reload against a running debug caudra serve
```

A feature build runs bun again only when `caudra-serve/web/src`, `index.html`, `package.json`, `bun.lock`, `vite.config.ts`, `tsconfig.json`, or `components.json` changed. It hands bun no `VITE_*` variable from its environment, and Vite reads no `.env` file, so nothing outside the sources reaches the bundle.

`CAUDRA_WEB_UI_DIST` takes the absolute path of a built `dist` directory, as CI and Nix build it once for every target. `python3 scripts/web-ui-stamp.py <dist>` writes the hash of those sources and the workspace version into it as `caudra-web-ui.sha256`, and the build refuses a directory whose hash does not match the checkout.

`make web-dev` serves the app at `http://localhost:5173` and forwards `/api` and `/auth` to the debug server at `127.0.0.1:22838`. Set `CAUDRA_SERVE_URL` to reach another. Sign in by opening `http://localhost:5173/` with the `#code=` part of the link the server printed.

## Credits

Caudra was created by [Thorsten Born](https://thorstenborn.com), who develops and maintains it. It began in 2026 as a fork of [Maki](https://github.com/tontinton/maki) and has since grown into a project of its own. It is not affiliated with or endorsed by Maki.

The projects whose ideas Caudra builds on are listed [above](#the-last-coding-agent-i-needed-to-install).

Most of Workcell's filter rules are copied from [RTK](https://www.rtk-ai.app/docs/) under the Apache License 2.0.

The file, shell, web, source code, and code tools come from [Workcell](https://github.com/caudra/caudra/tree/main/workcell), released under the Apache License 2.0 and developed in this workspace under `workcell/`. The `code` tool runs JavaScript on [QuickJS-NG](https://github.com/quickjs-ng/quickjs) through [rquickjs](https://github.com/DelSkayn/rquickjs), inside [Wasmtime](https://wasmtime.dev), and compiles TypeScript with Microsoft's [TypeScript](https://github.com/microsoft/TypeScript) compiler.

## License

Caudra's first-party work is licensed under the [Apache License, Version 2.0](LICENSE) from this transition forward. Maki-derived code and prior MIT-licensed Caudra work retain their [MIT terms](THIRD_PARTY_LICENSES/Maki.txt). Third-party material retains its own MIT, Apache-2.0, or file-level license terms. [NOTICE.md](NOTICE.md) covers the prospective transition, attribution, and third-party exceptions.
