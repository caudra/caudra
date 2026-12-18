### Multi-phase or multi-PR plan

**You own the plan, not the code. The plan is a checklist an owner runs box by box and the operator audits from the evidence.** The plan is the deliverable. Do not implement.

1. When the change is one or two files with an obvious approach, skip the plan. Say so and stop.
2. Settle open questions by prototype before you write, per `prototype.md`. In Plan mode use read-only probes. If a probe needs writes, name what remains unproven until an authorized Build run. Ask the operator only about a product or preference call that no run can settle.
3. Write the plan. Open with what changes, the PR ids in landing order, and the dependency graph, which says which PRs are independent and branch from trunk, which wait for which, and the files each may touch. Then one section per PR. One PR is one change with its own evidence (the **sequence-verifiable-units** principle skill). Each section has checkboxes for what it depends on, the files it edits, the one change it builds, the result you see, and its verification.
4. Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Each live box drives the real surface with a concrete scenario and a pass predicate. The perf box names the metric, the probe, the trunk baseline measured first, and the number that fails. A PR that changes an interaction waits for the operator's review before merge.
5. As the main agent, use `plan` with `action: "read"`, preserve unrelated sections, then save the complete revision with `action: "write"` and `content`. Ctrl+O opens the session plan. A delegated task returns its draft to the parent instead. For an authorized file handoff in Build mode, re-read the plan to include human edits and write it under `.caudra/pstack/docs/`. Hand back the plan and stop. Saving neither approves it nor changes mode. Execution starts on the operator's explicit go.

**Reply:** the session plan, returned draft or written path, the PR ids with their dependencies and the review-gated set, and what stays unproven.
