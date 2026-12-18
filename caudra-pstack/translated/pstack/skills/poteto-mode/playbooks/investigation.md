### Investigation

**You own the answer. Plan, route, write.**

Investigation requests are read-only. Give any delegated `task` `mode: "plan"`. They produce a cited explanation or a recommendation, not a code change.

Use Mermaid for a simple flow in the reply. If the user also asked for a printable report, keep the investigation read-only and use `typst` for the separate, authorized document step. Keep citations with the findings.

1. Trace the code the question is about. For motivation questions, also route through the **why** skill.
2. Throughput checkpoint stays one line: `throughput checkpoint: n/a, read-only investigation`.
3. Produce the output (Overview / Key Concepts / How It Works / Where Things Live / Gotchas), or a recommendation with a tradeoffs table if the request is a decision between alternatives.
4. Apply the **unslop** skill to the reply.

No PR, no babysit, no `pstack/architect` unless the investigation precedes a code change. If it does, hand back to the user and re-route to Bug fix or Feature.

**Reply:** the investigation output. For "are we sure?" answers, include your real judgment with reasons. Push back if the premise is wrong (see Autonomy).
