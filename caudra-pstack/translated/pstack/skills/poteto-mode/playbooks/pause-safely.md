### Pause safely

**You own a clean stop. Leave a checkpoint a cold-start agent can resume from.** This is explicit only. On "keep going", "going to bed, keep going", or "don't stop", do not pause.

1. Stop at a safe boundary. Finish the current atomic step or back out of it. Start nothing new. Use `task_control` with `action: "list"` to find outstanding jobs and `action: "cancel"` with each `task_id` to stop them. Disarm this run's hooks with `hooks.disarm(name)` in `code`.
2. Take no irreversible action to pause. No PR and no push unless you already had one out.
3. Make the work durable. If authorized, commit just your edits as one clear `wip:` commit on the current branch. If the tree is broken, say so in the commit body in one line. Otherwise leave the edits in place and name them in the note.
4. Write the resume note. Capture intent, what you were doing, progress and what's verified, current state, next steps, key files, and gotchas. For compaction in Build mode, write it in the scratch directory (the `Scratch directory` path in the Environment block, `$TMPDIR` in shell commands) as `<slug>-resume.md`. In Plan mode, return the note in your reply. If a show-me-your-work trail exists, point at it instead of duplicating it.

**Reply:** where you are in the loop, what's on disk versus still in your head (paths, no diff dumps), the commits you made and whether the tree is clean, and the first action on resume. This is a pause, not a final report.
