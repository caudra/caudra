---
title: "Usage, speed, and efficiency"
description: "What each machine spent, how fast each model answers, and what a finished task took."
---

`Usage`, among the [server pages](/docs/serve/web-ui/#server-pages), has three views: `Spend`, `Speed`, and `Efficiency`.

## Usage

`Usage` shows what the terminal's [`/usage`](/docs/token-economy/#lifetime-spend) shows for all time, with charts and filters.

| Page | Covers |
|---|---|
| `/usage` | The server and every node it manages |
| A node's `Usage` tab | That machine alone |

The page reads each machine live when it opens, when you press `Refresh`, and every minute while it is visible. Some machines stay out of every number:

- a machine that is offline
- a machine that another server manages
- a machine whose Caudra is too old to report usage
- a machine that does not know the browser's time zone

The line above the totals says how many nodes are included, and names each one left out with the reason.

### Toolbar

The toolbar picks what the chart and the totals show.

| Control | Choices |
|---|---|
| `Range` | The last 24 hours, 7, 30, or 90 days, 12 months, or all time. The chart shows hours for 24 hours, days up to 90 days, weeks starting Monday for 12 months, and months for all time, in the browser's time zone |
| `Measure` | Cost, tokens, or turns |
| `Paid by` | For cost, `Billed` spend or spend `Covered` by subscriptions, priced at API rates. The two are never added together. A range with covered spend and no billed spend opens on `Covered` |
| `Split by` | The colours of the chart: model, provider, provider account, project, purpose, token type, or, on `/usage`, node |
| `Project` | One project. A project is a repository, and its worktrees and subdirectories count toward it, as in [`/usage`](/docs/token-economy/#lifetime-spend) |
| `Nodes` | On `/usage`, the nodes to include |
| `Worktree` | Appears once you choose a project and narrows it to one checkout. The chart can then split by worktree, and `Breakdown` gains a `Worktree` tab. Clearing the project clears the worktree |

### Chart

The chart stacks each key in its own colour.

- Built-in providers, purposes, and token types have fixed colours. Other keys keep the same colour across devices, charts, and breakdowns. `Other` is grey.
- `Absolute` stacks each period's amounts. `100%` stacks each key's share of its period, so every bar reaches 100%. Shares count only the keys you show, and a period with nothing to show has no bar.
- The tooltip gives each key's share beside its amount, and `View as table` gives each share beside the period's total.
- A click on a legend entry hides that key or shows it again, one key at a time. `Show all` brings every key back.
- A click on a part of the chart or a row of a breakdown adds that filter. Each filter shows as a chip that removes it.
- The address holds the range, the toolbar choices, the chart's scale, the filters, the breakdown tab, and an open session, so a reload, Back, or a shared link opens the same view.

The totals compare each figure with the period of the same length before it. A 7-day range runs from midnight six days ago until now, and the earlier period is exactly as long.

### Breakdown and top sessions

Below the chart, `Breakdown` lists models, providers, provider accounts, purposes, projects, and nodes, with billed and covered spend side by side.

- The providers list each model endpoint beneath the provider its spend counts under, as [`/usage`](/docs/token-economy/#lifetime-spend) does, and the provider's row includes it.
- Each provider's spend with no account recorded has a provider account row of its own, such as `Anthropic · no account recorded`, and a chart key in the same colour. A click on that row adds no filter. [`caudra usage merge`](/docs/cli/subcommands/#caudra-usage) can move that spend into one of the provider's accounts.
- `Top sessions` lists the sessions whose last activity falls in the range, costliest first, with each session's total rather than its spend inside the range. A row opens that session's spend by model and by purpose, and `Open session` opens it when the workspace lists it.
- These figures are the spend each session recorded. For sessions saved by an older Caudra, `/usage` in the terminal may also estimate turns that have no recorded price.
- `Cache warming` matches the [block in `/usage`](/docs/token-economy/#cache-warming).
- Quotas stay on `Providers`, which the page links to.

### Computers

`Computers` lists what [sessions in computers](/docs/computers/sessions/) spent on this machine's models. It appears once a computer spent something and no filter is set. The totals above it count the same spend.

- `Billed` and `Covered` split the cost as everywhere on the page.
- `Cost unknown` is the most that requests may have cost when their real cost is not known, such as a request that was cut off. It counts toward the computer's limits and never toward billed spend.
- On `/usage`, a row names the machine that paid when several did. A computer you removed shows as `Deleted computer`.

### Merge old names

A breakdown row recorded under a name its node no longer has shows `Merge into…`. Such a name can be a provider, a provider account, or a model endpoint from before a rename.

1. Select `Merge into…`. The dialog lists the node's current names of the same kind, with the likeliest marked `suggested`: the name a rename moved it to, the provider's current accounts, or endpoints of the same kind that serve a model the old name recorded.
2. To move only some models' usage, type a glob such as `claude-*` in `Only models matching`.
3. Check the rows, tokens, cost, and turns that each table would move, then confirm.

Where both names already have a matching row, such as one for the same hour and model, the merge adds their counts together. The node first copies every row it changes into a backup file, and the dialog names the file for [`caudra usage undo`](/docs/cli/subcommands/#caudra-usage).

## Speed

`Speed`, beside `Spend` at the top of `Usage`, shows how fast each model answers on each machine. Caudra times every response it streams and keeps the timings and token counts, never the text, on that machine. Nothing leaves the machine except to the hub that reads the page. `[models] measure_speed = false` in the global [`caudra.toml`](/docs/configuration/#models) turns timing off.

Caudra keeps an estimate for each endpoint: a provider, a model, and fast mode, plus the server's address for a custom or local provider.

- The same model from two providers gives two rows.
- On `/usage` each machine has its own rows, because a local model's speed depends on the machine it runs on.
- A [decision endpoint](/docs/providers/#decision-endpoints) gets its own row with a `Decisions` badge. Its replies arrive whole, so it shows a latency and no decode rate.

| Column | Shows |
|---|---|
| `Prefill` and `Decode` | Tokens per second for the endpoint's typical prompt length, without cached input. A longer conversation slows both, and the estimate accounts for that |
| `Overhead` | The time before the model starts on the prompt, such as connecting and queueing |
| `First token` | The expected wait for the first token of a typical prompt, including the model's typical hidden reasoning |
| `Per response` | How far a single response strays from the estimate. `-20% to +40%` means that 8 in 10 recent responses took between 0.8 and 1.4 times the time predicted before each one arrived. Responses that reasoned before answering have a range of their own, shown when you open the row. The range describes recent responses and is no promise about the next one |
| `Confidence` | How much the estimate rests on this endpoint's own responses, as a label, a bar, and a percentage |

| Confidence label | Meaning |
|---|---|
| `Measured` | The estimate comes from recent responses |
| `Stale` | Few responses are recent enough to count |
| `Prior` | The endpoint has no responses of its own and borrows the estimate of the same model elsewhere, or of the provider's other models |
| `Unknown` | Not enough data to estimate speed |
| `Buffered` | The endpoint sends each answer at once instead of streaming it |

Confidence reaches 50% at about 5 recent responses. A borrowed estimate starts at 10%. The label is `Low` below 35%, `Medium` from 35% to under 70%, and `High` from 70%.

The range below each rate, overhead, or first-token time is an 80% confidence interval for the estimate. It narrows as responses arrive. A wide interval means little evidence, for example when cached prompts leave little prefill to measure. Borrowed estimates have no interval.

Every [`speed_half_life_days`](/docs/configuration/#models) days (3 by default), older responses lose half their weight. Failed, cancelled, retried, and very short responses count less or not at all, and requests running at the same time as others to the endpoint include their queueing time.

### Speed details

Open a row in `Speed` to see `Confidence`. It lists each estimate with its 80% interval and counts how many of the responses shown fell within `Per response`. Each chart also has a table view.

| Chart | Shows |
|---|---|
| Decode | Decode rates on a logarithmic scale, with replies delivered in under 250 ms marked apart. When many content events arrive together, the measured rate can be much higher than the rate at which the model generated the reply |
| First token | Measured waits grouped by uncached input size and by whether the provider reported reasoning tokens. The median and the 10th to 90th percentiles describe replies in each group, and a gap means too few measurements to show a range. The fitted line shows the predicted wait when cached input and hidden reasoning stay fixed |
| Daily | Medians by date |
| Predicted versus actual | The earlier fit against the token counts the provider reported for each finished request |

`Reset endpoint` deletes one row's measurements. `Reset all` deletes the speed measurements for every endpoint on that machine. [`caudra models speed`](/docs/cli/subcommands/#caudra-models-speed) shows and resets the same estimates in a terminal.

## Efficiency

`Efficiency`, the third view of `Usage`, compares models and thinking levels by what a finished task took: how often it worked, how many requests and tokens it needed, and what it cost.

- Caudra records the counts and costs of each turn on that machine, never the text, and keeps them for a year.
- `[models] measure_efficiency = false` in the global [`caudra.toml`](/docs/configuration/#models) turns recording off.
- Recording starts when you install this version, so earlier work does not show.

### Steps, turns, and tasks

`Efficiency` groups model requests into turns and tasks.

| Unit | Meaning |
|---|---|
| Step | One model request of the conversation. Compaction requests count apart, and decision requests never count |
| Turn | From your prompt until the agent hands control back, with its tool calls, its compaction, and the cost of the subagents it started. A prompt that Caudra sends for you, such as a goal continuation, continues the turn before it and never starts a task |
| Task | A turn with a new request, plus the turns after it that correct or continue it. It ends when your next prompt asks for something new, or after 30 minutes without a prompt. Each subagent run is a task of its own, listed under `Subagent tasks` |

| Task outcome | When |
|---|---|
| `succeeded` | Its last turn finished and was not corrected or rewound |
| `first try` | It succeeded and no turn corrected it |
| `abandoned` | Its last turn gave up, stalled, failed, or was cancelled or rewound |
| `uncertain` | The decision model gave its label with less than [`task_outcome_confidence`](/docs/configuration/#decisions-thresholds) probability, 80% by default, or no signal decided the outcome |

### How outcomes are decided

In `Efficiency`, these signals take precedence over the decision model:

- A rewind or edit of a turn, an interrupt, or a message sent while the turn ran makes the next turn a correction.
- A turn that ended in an error, a refusal, or a step or token limit abandons its task, and so does a rewind into a task that already ended.

For other outcomes, the `task_outcome` [decision feature](/docs/configuration/#decisions-features) is off by default. When enabled, it labels finished turns after a minute of inactivity, using the project's settings. The decision model considers how the turn ended and how your next prompt responded to the work. It also labels the kind and size of the task.

With the feature off:

- Each prompt after a finished turn starts a new task.
- Without one of these signals, Caudra marks the outcome `uncertain`, even when it counts as a success.
- A task whose last turn finished counts as succeeded.
- No task has a kind or a size.

### Capabilities

With [`task_outcome`](#how-outcomes-are-decided) enabled, the decision model checks which capabilities each turn needed:

- long-context reading
- recall of facts
- multi-step reasoning or math
- work across tools or apps
- writing a deliverable
- code changes

A task needed a capability when the decision model said yes with at least `task_outcome_confidence` probability for any of its turns. It did not need it when every answer was no with at least that probability. Otherwise the capability is unknown for the task, and the task counts on neither side. A subagent run gets the same questions on its first turn.

When the decision model was unsure about most tasks in the range, two capabilities come from measurements instead:

- A task read a long context when it had at least 100,000 uncached input tokens.
- A task changed code when it called a tool that writes files.

`Capability`, beside `Type` and `Size`, keeps only the tasks that needed the one you choose. An open row also lists each capability with the tasks that needed it, their success rate, their cost per success, and the tasks for which it is unknown.

### Efficiency table

A task belongs to the model that wrote at least 80% of its output, at the thinking level that model used most. A task with no such model is `mixed`, and stays out of the table unless you choose `Include mixed`. Subscription use is priced at API rates and marked. A task with a request that has no known price counts toward rates but not toward cost.

Each row shows a model and thinking level with these figures:

- its number of tasks
- its success and first-try rates, with their 90% intervals
- its corrections per task and its median turns per task
- the cost per task, the `cost per success` (all cost divided by the tasks that succeeded), and the tasks per dollar

Opening a row shows the median and the 90th percentile per task of turns, steps, tool calls, each kind of token, the share of output spent on reasoning, and time, each median with its 90% interval. When a provider counts reasoning as ordinary output, as Anthropic does, Caudra estimates reasoning from the output beyond the text and tool calls it streamed. Tasks recorded before Caudra estimated reasoning are left out of the reasoning figures.

An open row also lists its tasks by kind and size, and its recent tasks with links to their sessions.

### On similar work

People pick models by task, so the figures also differ by the work each model got. `On similar work` recomputes the success and first-try rates, the corrections, and the costs on one mix of work.

1. It groups tasks by kind and size: small is 1–2, medium 3, and large 4–5.
2. It keeps the groups where every model in the table has at least 3 tasks.
3. It weights each group by its share of all those tasks.

`Coverage` is the share of a row's tasks in the groups kept. Medians stay as measured. `On similar work` needs the `task_outcome` feature, because kind and size come from its labels. Capabilities never split these groups.

### Charts and footer

In `Efficiency`, the scatter chart plots success rate against cost per success, and a dashed line joins the models that no other model beats on both. The tokens chart stacks the average tokens per task, with reasoning counted within output. The footer shows what the decision model spent on labels in the range, which no task is charged for, and how many turns still wait for a label.
