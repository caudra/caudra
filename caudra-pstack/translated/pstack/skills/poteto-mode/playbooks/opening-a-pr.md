### Opening a PR

Run at the end of a playbook that calls for a PR, when the operator authorized publication in Build mode.

Work from a git worktree off trunk, and keep unrelated work out of it. A task's brief tells it to `git worktree add` its own branch under the scratch directory (the `Scratch directory` path in the Environment block, `$TMPDIR` in shell commands) and work only there. Rebase into small, landable commits. Run **deslop** over the diff before commit.

Title: `type(scope): subject`, naming a real symbol when one carries the change. Body: a one-minute briefing under 40 lines with these `##` headings in order, dropping empty ones: `## Why`, `## What changed`, `## Scope`, `## Tradeoffs` (only rejected alternatives a reviewer would otherwise ask about), `## Blast Radius`, `## Verification`.

Stack follow-ups by base branch. Open PRs ready. With a saved GitHub connection, use `await integrations.list()` in `code` to identify it, then `await integrations.request(connection, "POST", "repos/<owner>/<repo>/pulls", { json: { title, body, head, base, draft: false } })`. Check `status` and `json.html_url`. If a write times out, check the branch for an existing PR before retrying.

For CLI runs use `gh pr create` without `--draft`, or `origin pr create --status open` when Origin's CLI resolves the repository. `gh` needs its own authentication in the shell environment, not the saved connection. If it needs a token, use `request_secret` for `GH_TOKEN`, never chat. Opening a PR does not start a babysit.
