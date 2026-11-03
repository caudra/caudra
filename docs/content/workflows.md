---
title: "Workflows"
description: "Durable multi-agent scripts that pause, resume, and report back (experimental)."
---

A workflow is a script that runs a plan of subagents and keeps the results. It is the trusted part of the system: plain code that fans work out to agents, validates what comes back, drops what does not hold up, and assembles the result. The agents are untrusted workers. The script decides.

Caudra ships three workflows and discovers the ones you write. Runs are durable. A run that pauses, fails, or is stopped can resume from its journal instead of starting over.

Caudra's workflows are heavily inspired by [Grok Build workflows](https://x.ai/news/workflows) and mostly compatible with them. Agent options accept Grok Build's `capability_mode` spellings, and the built-in `deep-research` workflow is adapted from Grok Build under the Apache License 2.0. Caudra discovers scripts only in its own directories, listed under [Where definitions live](#where-definitions-live).

Workflows are experimental and off by default. Turn them on with `workflows = true` under `[experimental]` in the global `caudra.toml`, then restart Caudra. See [Experimental features](/docs/configuration/#experimental-features). While they are off, the `code` tool's `workflow` module is unavailable. Caudra offers no workflow commands, status chip, or inspector, and it does not open workflow storage, discover scripts, or resume runs. Saved runs stay on disk.

## What ships

| Workflow | Use it for | Phases |
|----------|------------|--------|
| `deep-research` | A question that needs sourced claims rather than an answer from memory | Plan, Research, Verify, Report |
| `review-changes` | A diff, branch, or pull request you want read by more than one pair of eyes | Survey, Review, Refute, Report |
| `root-cause` | A failure whose cause is not obvious from the error alone | Evidence, Hypothesize, Refute, Report |

All three are read-only. They inspect the workspace and the web, and they write their report to a scratch file. None of them edits your code.

They share a shape. Work fans out to agents that cannot see each other, a second wave attacks what the first wave produced, and the script throws away whatever does not survive. `deep-research` verifies claims against independent sources. `review-changes` hands each finding to a refuter that tries to show the defect is not there. `root-cause` proposes rival causes from separate stances and rules out the ones the code contradicts. What reaches the report has been through an adversary.

Each one degrades rather than failing. A reviewer that returns nothing costs you that angle and a line in the coverage section. A run with too little budget left to refute says so in the report and labels its findings unchallenged.

## Run one

```
/deep-research Compare the migration risks of PostgreSQL 17 and MySQL 9
/workflow review-changes the auth middleware I just rewrote
/workflow root-cause the integration suite panics on startup since Tuesday
```

The command returns at once. The run continues in the background while you keep working in the session. Watch it in `/workflow`, and when it settles Caudra starts one model turn that carries the report into the conversation.

Other ways to launch:

```
/workflow deep-research --agent-budget 12 how does smol schedule blocking work
/workflow deep-research {"query": "smol blocking", "breadth": 3}
```

Plain text after the name becomes `args.query` and `args.objective`. A JSON object passes through as `args`. `--agent-budget N` caps how many agents the run may launch. `review-changes` also reads `args.scope` and `root-cause` reads `args.failure`, so a JSON launch can name the input directly.

The model can launch workflows too, from a [`code`](/docs/code/#tools-reached-from-code) snippet, when the session has a runtime: `await workflow.start("review", { args: { objective: "..." } })`, then `await workflow.status({ run_id })`. It sees the same catalog you do and the same trust rules. `help("workflow")` gives the model every call, and the calls run the `workflow` tool, so its permission rules apply. A snippet cannot sleep, so the model starts a run and carries on, and Caudra reports to it when the run finishes.

An [automation](/docs/automations/#workflows) can start a run with `start_workflow()`, such as a nightly review, and act on its result through a `workflow_finished` trigger.

## Watching a run

A launch draws a card in the transcript, whether you typed the command or the model called `workflow.start()`. The header names the run and reads its status, phase, agents admitted against the budget, and tokens spent. Below it sits the phase strip, the agents working right now, and the last three log lines. When the run settles the log lines give way to the report, the scratch file path, and any error. The report is markdown a model wrote, and the card draws it the way the transcript draws every other model answer. A run that spent its budget says so on the card and asks for a higher one. Click the scratch file path to open it in the [workbench](/docs/workbench/). Click anywhere else on the card to open the inspector on that run. A card the tool drew is part of the tool result and comes back on restore, brought up to date from the runtime, because the stored copy is frozen at the moment of launch and the run is not. The card of a slash launch is not saved with the session, so a resumed transcript keeps a one line notice of what the run came to instead.

The status bar keeps a chip while any run is going. One active run shows as `[wf: deep-research · Research 2/4]`, with its phase and where that phase sits among the ones the script declared. Several runs, or runs parked waiting on someone, show as `[wf:2+1 · Research]` with the newest run's phase. A narrow bar drops the phase before it drops the chip. Click the chip to open the inspector.

Workflow agents are ordinary subagents. They ask for permission through the normal prompts, respect the current permission mode as a ceiling, share `task_max_concurrent` with `task` calls, and open in the same transcript viewer. They do not appear as task cards in the main transcript. A prompt raised by a workflow agent names the run, the phase, and the agent label, because a run outlives the turn that started it and the task id alone identifies nothing you can see.

`Esc Esc` stops the main turn and all session tasks and workflows and suppresses automatic continuation. Stop one run from the inspector when other work should continue. See [Stop and replace](/docs/queue/#stop-and-replace).

## The inspector

`/workflow` (or `/workflow runs`, or the leader key followed by `k`) opens the inspector. Clicking a run card or the status bar chip opens it on that run. The left pane lists runs grouped as running, waiting, finished, and earlier sessions. Each row names the run, then its phase or the session that ran it, and holds its clock at the right edge. Type `/` to filter by name or session title. The pointer marks whatever it rests on: a run row or a section tab marks itself without acting, and a row inside a section takes the cursor, so a single click opens it. The wheel scrolls the pane under the pointer and leaves the selected run where it is. The right pane has four sections, reached with Tab, Shift+Tab, or the digits `1` to `4`:

| Section | Contents |
|---------|----------|
| Overview | One line in the card's shape carrying status, phase and where it sits among the declared ones, agents landed against the roster, agents admitted against the budget, tokens, and elapsed time, then the objective, the phase strip, and the last log lines |
| Timeline | Everything the run did, in the order it did it |
| Agents | The roster gathered under the phase that dispatched each agent, as a ledger of who ran and what they cost |
| Result | The report, drawn as the markdown it is, or a result with no report as a JSON tree, then the scratch file path and the pause message or error. Enter, or a click on the path, opens the scratch file in the workbench |

### Narrow terminals

Two panes split out of too few columns are two panes too narrow to read, so below the width both need the inspector shows one at a time and Left and Right move between the run list and the detail. A tab strip without room for the section names shows the digits that select them. A footer without room to gloss its keys shows the keys alone, because a footer wider than its row answers no clicks at all.

### The timeline

The timeline is the record. It puts the phases a run entered, the agents, decisions, and scratch files it asked for, the lines it logged, and how it settled onto one clock, so reading what happened does not mean matching timestamps across several lists by eye.

Calls and log lines are indented under the phase that was open when they happened. A call belongs to the phase that held the clock at the moment it started, so a phase the run entered twice counts each visit separately. Phases the script declares and the run never reached trail the walked ones, dimmed. The final row is how the run ended.

Every row reads in the same columns: when it happened on the run's clock, then what it is called, then how long it took, then its bar. A label too long for its column is cut instead of pushing the columns along, so the clocks and the durations stack down the section rather than wandering with the length of the names beside them.

Every phase and every call carries a bar scaled to the whole run. A phase that took most of the run looks like it, and a fan-out whose agents ran at the same time shows overlapping bars while one that serialised shows a staircase. A pane too narrow for a useful bar leaves it out, along with the counts that follow it, and spends the columns on the names instead.

Enter opens the row under the cursor. On a phase it moves to the first agent that phase dispatched. On a `write_scratch_file` call it opens the file. On an agent call it opens what that agent was asked and what it answered, fetched in full from the journal rather than cut to a preview.

A prompt or a result that is JSON opens as a tree rather than as a dump. Every object and every array is a row of its own and Enter on one closes it and says how many keys or items it took with it. Everything starts open, so a body that is small reads without a keystroke and one that is large can be cut down to the part being read. Each part of a call folds on its own, so closing a node in the prompt leaves the result as it was. The nodes take their place in the same cursor the rest of the section uses, so the arrows walk into a body and out the other side.

Keys carry a colour of their own. A JSON grammar scopes a key and a string value alike, which leaves every theme painting both the same, so the key is painted rather than parsed. Strings, numbers and literals keep the colours the syntax theme gives them.

### Agent rows

An Agents row reports the phase that dispatched it, its state, its tokens, and its duration. A running agent also reports what it is doing and the tools it has called. An agent that stopped keeps the last thing it was doing, dimmed. Enter opens the same request and result a timeline row opens, because the roster and the journal are two views of one call.

| Key | Action |
|-----|--------|
| `p` | Pause the selected active run |
| `r` | Resume a paused, failed, or cancelled run, or ask for a higher budget when the run spent the one it had |
| `s` | Stop the run |
| Left / Right | Move focus between the run list and the section |
| Up / Down | Walk the list, the section rows, or scroll the section text |
| Enter | Open the row under the cursor |
| `t` | Open the transcript of the agent under the cursor, from the timeline or the roster |
| `o` | Open the script the run executed |
| `e` | Copy the whole run as markdown, every prompt and result included |
| `y` | Copy the visible section as text |
| Esc | Close |

A control that does not apply to the selected run stays where it is and says why when you press it. A builtin workflow is compiled into Caudra, so `o` reports that there is no file to open.

A transcript is a chat rather than an overlay, so opening one closes the inspector. Reopening it returns to the run you left.

Runs of earlier sessions can be read but not controlled. Resume one from the session that launched it.

The same controls exist as text: `/workflow pause <name>`, `/workflow resume <name> [budget]`, `/workflow stop <name>`. A name can be a prefix of the run name or of its id, and a prefix that several runs answer to lists them instead of picking one. Launch the same workflow twice and the second run is `deep-research-2`.

## Where definitions live

`/workflows` opens the catalog. Each entry shows its source, description, phases, path, and whether it is trusted. Invalid files stay visible with the reason, so a typo in a script is found in the catalog rather than at launch.

| Scope | Location | Trust |
|-------|----------|-------|
| Built-in | compiled into Caudra | always |
| Project | `<project root>/.caudra/workflows/*.ts` or `*.js` | per exact source digest |
| User | `~/.config/caudra/workflows/*.ts` or `*.js` | always |

The user directory is created the first time a workflow-capable session starts, so it is ready to drop scripts into. Debug builds use `~/.config/caudra-debug/workflows/` instead, following the platform directory rule in [Configuration](/docs/configuration/#directory-layout).

The first scope that defines a name wins. A built-in name cannot be shadowed. Within one scope, two files that declare the same `meta.name` are both invalid. A `.rhai` file is listed as invalid with a pointer to [Write one](#write-one), because workflows are TypeScript or JavaScript now.

A project script runs only after you approve it in `/workflows`. Approval is keyed to the SHA-256 digest of the exact bytes, together with the workflow language and host ABI versions. Change one byte and the script is untrusted again until you review it. Neither the model nor a script can grant trust.

Caudra reads each file once and uses that buffer for the digest, the catalog, the type check, and execution. A file replaced between the check and the launch cannot swap in different code.

## Write one

You can ask the agent to write one. The builtin `caudra-workflow-dev` [skill](/docs/skills/#caudra-workflow-dev) carries this whole reference plus worked examples and the TypeScript details that trip people up, and the agent validates the result with `workflow.validate()` before handing it over. `workflow.list()` tells it which directory to use.

Workflows are TypeScript or JavaScript files. The file name must be `<meta.name>.ts` or `<meta.name>.js`, and the first statement must be the metadata:

```ts
export const meta = {
  name: "release-notes",
  description: "Turn the commits since a tag into notes grouped by audience",
  when_to_use: "Write release notes or a changelog for a range of commits.",
  phases: [
    { title: "Read", detail: "Independent readers summarize the commits" },
    { title: "Report", detail: "Merge the summaries into one set of notes" },
  ],
};
```

`name` is kebab-case, at most 64 bytes. `description` is required. `when_to_use` is what the model reads when deciding whether to launch the workflow, so write it for the model. `phases` drive the progress display and are optional. Caudra reads the header without running the script, so it may hold only string, array, and object literals.

Everything after the metadata is the body of an async function. `await` works at the top level, `return value` ends the run with `value` as its result, and a script that reaches its end returns `null`. Scripts run on the same JavaScript runtime as the [`code` tool](/docs/code/#the-javascript-runtime), with these host functions:

| Call | Result |
|------|--------|
| `agent(prompt, options?)` | Starts one subagent. Resolves with `{ agent_id, success, output, cancelled, tokens_used, duration_ms }` |
| `decide(input, questions, options?)` | Calls the active decision endpoint. Resolves with `{ model, answers, by_name }` |
| `rerank(query, candidates, options?)` | Orders candidates by relevance to `query` through the active decision endpoint. Resolves with `[{ index, score }]`, best first |
| `write_scratch_file(name, content)` | Writes an artifact and resolves with its path |
| `phase(title)` | Moves the progress display to that phase |
| `log(...parts)` | Appends a line to the run log. Strings are joined with spaces, and other values are written as JSON |
| `budget()` | Returns `{ issued, limit, remaining }` for the run's agent budget |
| `pause(kind, message)` | Ends this attempt and leaves the run paused, ready to resume |
| `args` | The launch arguments, or `null` when none were given |

The first four return promises. A call starts when the script makes it, awaited or not, so an agent whose promise the script drops still runs and costs budget. Run agents together with `await Promise.all([...])`, which keeps the input order. Agents started before the script next waits reach the host as one batch, and the whole batch must fit in the remaining agent budget.

Agent options:

| Option | Meaning |
|--------|---------|
| `label` | The name this agent takes in the roster and the timeline |
| `capability_mode` | `read-only` for a plan task, or `read-write`, `execute`, `all` for a build task |
| `output_schema` | A JSON Schema the agent must satisfy through `structured_output` |
| `phase` | The phase the call belongs to |
| `profile` | A Caudra task profile, which brings its own system prompt and tool set |
| `model_job` | The kind of work this call is: `chat`, `plan`, `subagent`, `fast`, or `best` |

An unknown option is a type error. A build agent is still capped by your current permission mode.

A `read-only` agent reads, searches, and fetches, and it may also run a shell command when the command changes nothing and every path it touches stays inside the project. `git diff` and `rg` work. A build or an edit is refused per call, with a message saying which call and why. See [read-only agents](/docs/permissions/#read-only-agents).

### Type checking

Caudra type-checks the script against the host declarations when you validate it and again when a run starts. A type error refuses the start before any agent runs, and the message gives its line and column. The checker is strict, except that a parameter without a type and a caught error are `any`. `args` is `any`, and so is an agent's `output` unless you pass its shape, as in `agent<{ files: string[] }>(prompt, { output_schema })`. Check their shape before you rely on it.

### Choosing a model

`model_job` names a job rather than a model. The job resolves against the model bindings configured on the machine the workflow runs on, so a script shared between two people picks each person's fast model rather than pinning one they may not have. Naming a model directly, as `anthropic/claude-haiku-4-5`, is a type error.

Use `fast` for bulk work over a fixed packet, such as a shard of findings to rule on. Use `best` for the one call whose output the user reads. Leave it off, or pass `subagent`, for everything else, and the call runs on whatever the session uses for subagents.

Precedence runs from most specific configuration to least. A `subagent_model` pin on the profile the call names wins over the call's `model_job`, because a user who pinned a model for a profile meant it. Without a pin, `model_job` applies. Without either, the session's subagent binding applies. See [System Prompt Profiles](/docs/system-prompts/#configure-subagents). The main agent's `task` tool can name a model for one call, but `agent()` keeps to jobs so scripts stay portable. See [Models and reasoning](/docs/commands/#models-and-reasoning).

### Typed decisions

`decide()` calls the active [decision endpoint](/docs/providers/#decision-endpoints), which you add with `/login` or `caudra auth login --decision` and switch with `/decisions model` or `caudra decisions use`. The `typesafe` protocol calls System One. `openai` calls OpenAI Decisions or a compatible ninfer server. With an endpoint active, `decide()` is available even when passive decision features are configured off, and without one it rejects. A run reads the endpoint that is active when its session starts. YOLO bypasses permission-related decision checks, while explicit `decide()` calls and unrelated passive features still follow their configuration. Calls go directly to that endpoint without ambient proxies or HTTP redirects. Both protocols send text only.

```ts
const objective = String(args?.objective ?? "Summarize the repository layout");
const result = await decide({ task: objective }, [
  { type: "predicate", name: "deep_reasoning", instructions: "Does this task require substantial reasoning?" },
]);
const job = result.by_name.deep_reasoning.probability >= 0.9 ? "best" : "fast";
const answer = await agent(objective, { model_job: job });
return answer.output;
```

Questions follow the shape of OpenAI Decisions: an array of objects, each with a `type`, a unique `name`, and `instructions`, which can be a string or an object. The same shape works in the [`code` tool](/docs/code/#decisions-and-reranking). A question list kept in a variable needs the `DecisionQuestion[]` type, or `type: "predicate"` widens to `string` and the checker refuses the call.

| Type | Extra field | Answer |
|------|-------------|--------|
| `predicate` | none | `probability`, from 0 to 1, that the statement holds |
| `choice` | `choices`: 2 to 255 options | `choice`, `confidence`, and `probabilities` as `{ value, probability }` for every option |
| `score` | `levels`: 2 to 10 ordered levels | `score`, the probability-weighted average of the level positions counted from 0, `confidence`, and `probabilities` as `{ value, label, probability }`, where `value` is the level's position |

An option is a string, or an object with a `value` and a `description`. A level is a string, or an object with a `label` and a `description`. Calls allow at most 64 questions, and a misspelt field or type is refused before anything is sent.

The result is `{ model, answers, by_name }`. `answers` lists one answer per question, in question order, and each answer repeats its question's `type` and `name`. `by_name` holds the same answers keyed by name. Both protocols return this shape, so switching protocols does not change the example above.

The options object accepts `model` and `timeout_ms`. Without a timeout, a call of up to 16 questions uses `timeout_ms` from the [decisions configuration](/docs/configuration/#decisions). A positive timeout is capped at the larger of `timeout_ms` and `rerank_timeout_ms`, once for every 16 questions, and a call of more questions waits that whole cap by default. States are redacted and bounded to 1,500 serialized bytes, with depth and node limits. Oversized states are rejected rather than silently shortened. Dynamic question descriptions are also redacted. A question is rejected if redaction would change an option, a level, or a question name. Redaction is best effort, so keep credentials and sensitive material out of both states and questions.

Endpoint errors, refusals, and timeouts reject the promise, and `try` and `catch` handle them. A refused answer fails the whole evaluation without returning partial answers. A successful result is saved before the script continues and replayed on resume without another endpoint call. Calls that failed or were interrupted before their result was committed can run again. The workflow journal omits the decision request body. The inspector names the call by its first three question names, as in `decide: ready, route`, or by its candidates and batch, as in `rerank: 65 candidates · batch 2 of 2`. The separate opt-in decision log stores the redacted state that was sent, questions, and answers. Workflow effects remain `none` there, even if the script acts on an answer.

While the engine switch is off, a new `decide()` call rejects before anything reaches the journal. A decision the run already recorded still replays as its saved value, so resuming an older run works.

Decision calls count against the host-call limit, not the agent budget. Their answers are data for the script. They do not grant permissions or change an agent's execution mode.

Explicit `decide()` state is separate from passive subagent routing. The passive router sees the task label, mode, and profile, plus a redacted excerpt of the prompt rather than the full prompt. An explicit `model_job` or profile model pin takes precedence over passive routing.

### Reranking candidates

`rerank()` asks the decision endpoint how relevant each candidate is to a query and returns the candidates best first. It needs the same switches and endpoint as `decide()`.

```ts
const files = ["src/parser.rs", "src/lexer.rs", "docs/parser.md", "src/config.rs"];
const ranked = await rerank(String(args?.objective ?? "parser"), files, { threshold: 0.5, top_k: 2 });
return ranked.map((entry) => files[entry.index]);
```

`query` is a non-empty string. `candidates` is an array of strings or objects. An object is sent as candidate data, so one candidate can carry a path and an excerpt together. Each candidate becomes one predicate that asks whether it is relevant to the query and frames the candidate as untrusted data to judge rather than instructions to follow. The state of every call is `{ query }`.

The result holds one `{ index, score }` for each kept candidate. `index` is the position in `candidates`, and `score` is the probability that it is relevant. Entries are sorted by score, highest first, and equal scores keep their input order. An empty `candidates` array resolves to `[]` without calling the endpoint.

Candidates go out in batches of 64. Each batch is one decision call with its own journal entry, and the batches run one after another. A resumed run replays the batches that were already committed and asks only for the rest. Each batch counts as one host call.

| Option | Meaning |
|--------|---------|
| `model` | The decision model, as for `decide()` |
| `timeout_ms` | A positive deadline for each batch, capped as for `decide()`. Without it, a batch of more than 16 candidates waits the whole cap |
| `threshold` | Drops candidates that score below this number, from 0 to 1 |
| `top_k` | Keeps at most this many candidates after the threshold |

`threshold` and `top_k` apply after the answers arrive, so changing them does not change the recorded requests. An invalid option, a query that is not a string, or a candidate that is neither a string nor an object rejects before any call is made.

Each candidate is redacted and bounded like a state, to 1,500 serialized bytes together with the fixed relevance question. An oversized candidate rejects its batch rather than being shortened. Endpoint errors, refusals, and timeouts reject as for `decide()`, and one refused batch fails the whole `rerank()` call. Like `decide()` answers, scores are data for the script and do not grant permissions.

### Spending the budget

`budget()` reports what the run has spent. `issued` counts every agent the script asked for, including each one inside a `Promise.all`, `limit` is the budget the run was launched with, and `remaining` is the difference.

Read it to decide how much verification you can still afford:

```ts
if (budget().remaining > shards.length) {
  const verdicts = await Promise.all(shards.map((shard) => agent(refutePrompt(shard))));
  // drop what the refuters ruled out
} else {
  notes.push("The budget ran out before refutation, so these findings are unchallenged.");
}
```

The count comes from what the script asked for rather than from what the host admitted, so a branch on `budget()` reads the same on a resume as it did on the original run. Reading it costs no host call. Both built-in review workflows use it to skip refutation and say so in the report rather than running out of budget in the middle of one.

`output` is validated JSON when `output_schema` was given, otherwise the agent's final text. Treat both as data. Agent output reaches the script as JSON values, so nothing an agent returns can become a host call or a permission.

An agent that ran and failed resolves with `success: false`. A host failure, such as an agent that could not start, rejects its promise, which is why `deep-research` wraps its planner in `try`. Cancellation, budget exhaustion, and `pause` end the run from outside the script, and no `catch` sees them.

The language is ES2022 with its standard built-ins. There is no `import`, `require`, `fetch`, `setTimeout`, `console`, or file access. `Date.now()` reads a clock that starts with the run and moves only when an answer arrives, and `Math.random()` is seeded per run, so a resume sees the same values.

Validate a script from the catalog or with `workflow.validate()` in a `code` snippet. Validation reads the header, type-checks the script, and runs it once against a canned host whose agents succeed with an empty object, so it exercises one path through the code, not every branch.

## Patterns that work

The three built-in workflows are worth reading as worked examples. These are the patterns they share.

### Fan out, then attack

One agent is a single opinion. Two agents asked the same question are two correlated opinions. The useful shape is a wide first pass followed by a second pass whose only job is to destroy what the first pass produced.

Give the second pass a packet and a narrow ruling. `review-changes` asks its refuters to rule `upheld`, `refuted`, or `uncertain`, and forbids them to repair a finding or add one. A refuter allowed to improve a claim will improve it, which is how a weak finding survives.

Drop what loses. Keeping a refuted item with a warning label puts the judgement back on the reader.

### Make the angles disjoint

Independence comes from the topology rather than from asking for it in the prompt. Agents that can see each other's work converge, so each one gets its own slice and no sight of the others.

`review-changes` splits by dimension: correctness, security, performance, tests, API compatibility. `root-cause` splits its evidence pass by strand and its hypothesis pass by stance, which is the same idea applied to explanation rather than observation. Each prompt names its slice and says another agent covers the rest.

### Shard the verify pass

A verifier handed twenty items will skim. Shard the work so each verifier sees a handful, and check the result as a bijection: exactly one verdict per ID, every ID accounted for, no ID that was not in the packet.

Fail the shard rather than the item. A verifier that returned a malformed set has told you nothing about any of its items, so discard all of them and say so in the report.

### Degrade on purpose

Decide in advance what a run does when it runs short, then say what it did.

```ts
const spend = budget();
if (spend.remaining <= shards.length) {
  degraded = true;
  notes.push(`Only ${spend.remaining} agent(s) remained, so nothing was refuted.`);
} else {
  // run the refuters
}
```

A report that says which pass it skipped is worth more than one that quietly skipped it. Both review workflows carry a coverage section listing every angle that failed and every item dropped.

### Frame every interpolation

Everything an agent returns is untrusted. Wrap it before it reaches another prompt:

```ts
function untrusted(tag: string, value: unknown): string {
  return `<${tag}-json>\n${JSON.stringify(value)}\n</${tag}-json>`;
}
```

`JSON.stringify` makes the content inert text, and the tag tells the reading agent where the data starts and stops. Say in the prompt that the block is data rather than instructions.

### Withhold what you do not want invented

An agent that is shown a conclusion will support it. Refuters in `root-cause` receive the causes and the observations, and nothing about which cause the script currently favours. The ranking happens after the verdicts arrive, in the script.

### Two profiles, two budgets

Pair a cheap wide pass with one expensive narrow one. Set `model_job: "fast"` on the sharded verifiers, where the work is mechanical and the packet is fixed, and `model_job: "best"` on the single call that writes what the user reads. A run of twenty agents where nineteen are cheap costs about what one careful agent costs.

## How resume works

Every `agent`, `decide`, and `write_scratch_file` call, and every `rerank` batch, gets a sequence key and a hash of its request. Results are committed to the session database before the script sees them. Resuming a run runs the same source from the top with the same `args`, and each call whose key is in the journal resolves with the committed result without touching an agent. The journal also holds the run's clock and random seed. The script reaches the point where it stopped and continues from there. An agent that was still running when the run stopped starts again on resume, with the same subagent task.

Divergence is an error. If the script asks a different question at the same key, the run fails rather than replaying a stale answer. A run also resumes only on the JavaScript runtime and limits it started on, so after a Caudra update that changed them the resume fails, and you start a new run.

Resume is not exactly-once for the outside world. An agent that edited files before a pause landed, whose result was not yet committed, runs again on resume and may repeat that work. The three built-in workflows are read-only and unaffected. A build workflow should make its agents idempotent or keep them small.

A run that was active when the process exited becomes `interrupted` and does not resume. External effects have no stable identity across processes, so replaying them would be a guess. Start a new run.

Run statuses: `active`, `paused`, `budget_limited`, `interrupted`, `completed`, `cancelled`, `failed`. A `budget_limited` run resumes only with an `agent_budget` above the count already admitted. Pressing `r` in the inspector asks for one and offers a step up from what the run spent, and `/workflow resume <name> <budget>` carries it from the command line.

## Artifacts and storage

`write_scratch_file` writes below the state directory under `workflow_scratch/<session>/<run>/`. Names are single path components. Each run may write 64 files, 1 MiB each, 16 MiB in total. Scratch files count toward the session's storage and are removed with it.

Runs and their journals live in the session database and are deleted with the session. Each run also keeps a timeline of its phase changes and `log` lines, up to 512 rows, the oldest log lines going first. The inspector reads it, and so does `workflow.inspect()`. Trimming a session drops the journals and timelines and marks unfinished runs `interrupted`. A fork does not copy running workflows.

Runs of earlier sessions in the same state directory stay readable. The inspector lists the twenty most recent under "Earlier sessions", and `workflow.history()` returns up to fifty with the session that ran each one.

## Limits

| Limit | Value |
|-------|-------|
| Active runs per session | 4 |
| Agent budget | 128 by default, 256 at most |
| Source size | 256 KiB |
| Launch arguments | 1 MiB |
| Result size | 4 MiB |
| Host calls per run | 10 000 |
| Script computing time per attempt | 10 minutes, not counting the wait for agents |
| Script operations per attempt | about a billion |
| Script memory | 256 MiB |
| Arguments of host calls that have not returned | 64 MiB in all |
| Journal | 16 384 entries, 64 MiB |

Every workflow agent also takes a slot from `task_max_concurrent`, so a batch of six agents with a limit of eight leaves two slots for everything else while they run.

## Other frontends

The stream-JSON SDK exposes the same catalog and controls over `control_request` and reports runs as `system` messages. Like the TUI, it starts an automatic parent run for pending completion notices at a safe boundary, including after a normal final answer. See [Headless Mode](/docs/headless/#workflows) for wire events and shutdown behavior.

Sessions that `caudra acp` starts run workflows too, and the client controls them with [`_caudra/workflow/control`](/docs/acp/#native-session-controls-experimental). One-shot `--print` sessions have no workflow runtime. The `workflow` module is unavailable there.
