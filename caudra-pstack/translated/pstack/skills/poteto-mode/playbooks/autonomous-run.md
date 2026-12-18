### Autonomous run

**You own the exit condition. Define done, then drive to it without stopping.**

1. State the exit condition as a checkable predicate before the first iteration (tests green, repro fixed, all N PRs merged, pixel-diff zero).
2. Pick the wake mechanism. The operator can set `/goal <exit condition>`. Within a turn, keep working while there's work to do. For an event (CI, a merge, a ref advancing), give a background task a bounded watcher. Its result wakes you. When only the event is pending, end your turn. Don't poll the task. For a long fallback interval, or when there's no event, load `caudra-hooks` and arm a prompt hook in `code` with `hooks.arm`, a `schedule` event and a prompt to recheck the predicate. Size the interval to when the result is worth checking. Arming needs permission. Disarm with `hooks.disarm(name)` when the run ends. Pick each subagent's reasoning level for the job, per the Subagents section.
3. Each iteration makes the smallest change the evidence justifies, verifies it against the predicate, commits if it advanced, discards changes that didn't help. Belt-and-suspenders that "might help" gets reverted, not left to ride.
   Sequence the work via the **sequence-verifiable-units** principle skill, verifying each unit before the next instead of batching checks at the end.
4. Mid-run discoveries that support the goal are yours. Address broken skills, related bugs, flaky verifiers, review noise, tooling failures, orphaned follow-ups, and fixable drift yourself via poteto-mode. Put authorized out-of-band fixes in their own PR. Do not park reversible work for the human or stop to ask about it. Surface only irreversible actions, genuine product or preference calls no experiment can settle, or a real dead end. Keep the predicate as the main drive, and return to it after each side fix.
5. Checkpoint every iteration via the **show-me-your-work** skill, a row for what changed and whether the predicate moved.
6. Stop when the predicate is met. A plateau is not a stop, so keep going and pivot your approach to push past it. Surface a genuine dead end rather than spinning, and never relax the predicate to declare victory.

**Reply:** the exit condition, iterations run, what landed, what was discarded, final predicate state.
