---
name: statechart
description: "Check a TLA+ model and draw its state graph as Mermaid, with the shortest path to each broken rule, in the operator's words. Use for /pstack:statechart."
disable-model-invocation: true
---

# Statechart

Draw how a TLA+ system moves between states, in the operator's words.

## Run

The command is built in. Call it from the `code` tool, one string argument per word:

```js
await pstack.statechart("SPEC.tla", "--view", "view.mjs", "--out", "SPEC-chart")
```

The full form is `SPEC.tla [--config FILE] [--view FILE] [--out DIR]`. The call returns `{ code, stdout, stderr }`, and a nonzero `code` is the verdict, not an exception: 0 when every rule holds, 1 when a rule breaks, and 2 when the command cannot finish. `await pstack.statechart("SPEC.tla", "--help")` prints the flags.

The command checks the spec with tla-checker in process, so it needs no TLC, Java, or Node. It writes files, so plan mode refuses it. Work in a folder under the scratch directory, the `Scratch directory` path in the Environment block, outside the repo. `--out DIR` must be new or empty, and defaults to `SPEC-chart` beside the spec. The command writes `chart.mmd`, `report.md`, and `RULE.out` for each broken `PROPERTY`, then prints `report.md`.

It refuses a config with `ACTION_CONSTRAINT`. Fold that condition into the actions it constrains.

Check `PROPERTY` without `SYMMETRY`. The command refuses that combination because merging states can change the verdict.

## Write the spec

- Write each rule the operator agrees to as an `INVARIANT`. A rule can check a screen, a result, a stored value, or a message. Add any variable a rule needs, and never weaken a rule to make it hold.
- Write `Next` as a disjunction of actions, such as `YouPressPlay \/ YouPressStop`. Otherwise every step is named `Next`.
- A state with no step out breaks `NoDeadlock`, even when it is a valid end state. If an `INVARIANT` or `PROPERTY` already uses the name `NoDeadlock`, the rule is named `CHECK_DEADLOCK`. Add a no-op end-state action to `Next`, such as `Done == phase \in {"paid", "failed"} /\ UNCHANGED vars`, and label it in `step()`. `CHECK_DEADLOCK FALSE` in the config turns the rule off.

## Pick the chart

Put the operator's state labels, arrow labels, phases, colors, and title in a `--view FILE` module. It runs in a sandbox and cannot import other modules. Its `state(vars)` export picks the chart shape:

- A string draws a flat chart: `export const state = (v) => (v.paid ? "Paid" : "Paying");`
- An array draws parent states: `export const state = (v) => v.main.split(".");`
- An object draws one parallel region per key: `export const state = (v) => ({ Playback: v.playback, Volume: v.volume });`

Label states with what the operator sees or cares about, such as "Paying" or "Lease held, write pending", without variable names. In `vars`, a TLA+ sequence is an object keyed from 1, so `v.pc[1]` is `pc[1]`. A set is an array.

Export `step(action, from, to)` to label arrows from the action name and the `vars` before and after the step. Write what the operator sees happen, such as "you press play" or "the connect fails", without code or TLA+ action names. Give two actions the same label when they make the same chart transition, so they share one arrow.

When a step needs a condition, append it in brackets in the operator's words, such as `you press play [while the file loads]`. In a regions chart, leave out brackets for other regions. The command adds those conditions itself, such as `[when Offline]`, and your own brackets replace them. When a value the labels leave out decides the target state, name the outcome in the label, such as "the roster read fails".

The view can also export:

- `group(vars)`, which returns a phase name. A chart state gets no color when its model states belong to different groups.
- `colors`, which maps each group name to `blue`, `orange`, `purple`, `yellow`, `teal`, `tan`, or `pink`.
- `title`, the chart heading.

Make `state()`, `group()`, and `step()` depend only on their arguments. The command calls `state()` and `group()` at most once per model state and `step()` at most once per step, and reuses the answers for both the chart and `report.md`.

The chart leaves out steps that stay inside one state label. Split a label when the operator must see such a step.

Aim for 20 arrows or fewer. First make `state()` labels coarser. Merge values that behave alike, and drop details the operator does not need, such as an in-flight call whose return changes nothing. Keep every bug-path state and every mark. Never turn a `breaks` state into `mayBreak` or merge states that break different rules. If the chart is still too busy, return `null` from `step()` for steps the operator does not need, such as a universal reset or a duplicate arrow. When you hide steps:

- Keep every chart state reachable by arrows from a start state.
- Keep at least one outgoing arrow from every chart state that can step in the model.
- Hide all steps behind an arrow, or none of them, so you do not narrow its condition.
- List the hidden steps in the hand-off.

## Read the report

- A state gets `breaks` when every model state behind it breaks a rule, and `mayBreak` when only some do. The legend lists the broken rules per mark and merges several rules onto one mark, so say in the hand-off which state breaks which rule. In a regions chart, a state gets a mark when every combination of region states that includes it can break a rule. When a combination can break a rule and none of its states has a mark, every state in that combination gets one.
- tla-checker explores past broken states, so the chart includes states after the bug, and an unbounded model can run until it reaches 5,000,000 states. Keep constants small or add a `CONSTRAINT`.
- With `VIEW` or `SYMMETRY`, tla-checker keeps one representative of equivalent states. An arrow can point to that representative instead of the state the step reached, and `report.md` says so.
- tla-checker checks rules on states past a `CONSTRAINT`, but does not explore them or check them for deadlock. The chart draws such a state only when a shortest bug path ends there, and `report.md` gives that path. tla-checker keeps at most 10 paths to broken states, so a rule broken only past the `CONSTRAINT` can be reported without a path.
- `RULE.out` holds the counterexample of a broken `PROPERTY`. A `PROPERTY` with no `[]`, `<>`, or `~>` is checked only in the initial states.

## Show the chart

Show `chart.mmd` in a ```` ```mermaid ```` block, which the chat draws. The chart budget is 500 states. Above it, the command draws only the bug paths and writes no `chart.mmd` when no rule breaks. It still checks each rule, and `report.md` gives the state count and each bug path. Shrink the model to draw the whole graph.

Follow `references/render.md` when the operator asks for another format.

## Hand off

Give the operator the chart, its Mermaid text, and the `pstack.statechart` call that writes the files again into a new `--out` folder. Add one line per bug with the rule, the operator's sentence for that rule, and the numbered path from `report.md`. Say what the model leaves out and which steps `--view` hides.

When a TLA+ model describes code, replay each bug path against the real code as a test or a live repro, one step per action. If a bug does not occur, treat the model as wrong until you prove otherwise.

## Earlier commands

`from-spec`, `from-chart`, and `compare` from earlier versions of this skill still run. `from-spec` draws a chart and a numbered chart per bug from a `SPEC.map.mjs` mapping, and can compare an open fix (`--fixed`) or the spec the code must follow (`--against`). `from-chart` writes a TLA+ skeleton from a Mermaid chart the operator agreed to, and checks that the spec draws it back. `await pstack.statechart("from-spec", "--help")` and the same call for the others give their flags.
