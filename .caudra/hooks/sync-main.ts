// Keeps a worktree's branch current with local main, and spends no model turn
// while it is current. See CONTRIBUTING.md, "Keeping a worktree current".
//
// Arm it in each worktree session: ask the agent to arm the sync-main hook, or
// run this in the `code` tool.
//
// await hooks.arm({
//     "name": "sync-main",
//     "description": "Keep this worktree current with local main at the next safe point",
//     "on": [
//         { "kind": "schedule", "cron": "*/15 * * * *" },
//         { "kind": "armed" },
//         { "kind": "idle" }
//     ],
//     "action": { "source": { "file": ".caudra/hooks/sync-main.ts" } },
//     "limits": { "max_per_hour": 6 }
// });
//
// Optional args: "base" (default "main"), the local branch to merge; "check"
// ("make check"), the command that verifies the merge; "brief_over" (5), the
// number of new commits above which a read-only subagent reads them; and
// "notice_hours" (12), how long to wait for a safe point before notifying once.

const {
    base = "main",
    check = "make check",
    brief_over = 5,
    notice_hours = 12,
}: { base?: string; check?: string; brief_over?: number; notice_hours?: number } = args;

let comparison: GitComparison | null;
try {
    comparison = await git_compare(base);
} catch (error) {
    const failure = error as HookError;
    if (failure.kind === "unavailable" || failure.kind === "invalid_argument") {
        skip(`git comparison failed: ${failure.kind}`);
    }
    throw error;
}
if (comparison === null) skip("no repository or local base branch");
if (comparison.branch === null) skip("HEAD is detached");
if (comparison.branch.equals(base)) skip("this checkout has the base checked out");
if (comparison.operation !== null) skip(`a git ${comparison.operation} is in progress`);

const baseHead = comparison.base_head;
const t = now().unix;
const hour = 3600;
if (event.trigger === "idle" && state.sync_fire !== undefined && event.started_by.kind === "hook" && event.started_by.fire_id === state.sync_fire) {
    state.sync_fire = null;
    if (event.outcome !== "completed" && ["rate_limit", "overloaded", "timeout", "network"].includes(event.error_kind ?? "")) {
        skip("the sync turn hit a passing error, the next check asks again");
    }
    const reply = event.last_response.trim();
    if (lastLine(reply, "SYNC-MAIN: BLOCKED")) {
        if (state.blocked === baseHead) skip("blocked on this base commit");
        state.blocked = baseHead;
        await notify(`sync-main is blocked on ${base} at ${baseHead}. The transcript says what a person must decide. Arm sync-main again after resolving it.`);
        return;
    }
    if (lastLine(reply, "SYNC-MAIN: WAIT") && state.waiting_head !== baseHead) {
        state.waiting_head = baseHead;
        state.waiting_since = t;
    }
}
if (comparison.behind === 0) {
    for (const key of Object.keys(state)) delete state[key];
    skip(`current with ${base}`);
}
if (event.trigger === "armed" && event.reason === "manual" && state.blocked !== undefined) {
    state.blocked = null;
    state.asked = null;
    state.nudged = null;
}
if (state.blocked === baseHead) skip("blocked on this base commit");
if (state.waiting_head === baseHead && state.waited_notice !== baseHead && t - state.waiting_since >= notice_hours * hour) {
    await notify(`sync-main has waited ${notice_hours} hours for a safe point to sync with ${base} at ${baseHead}. Check the session's current work.`);
    state.waited_notice = baseHead;
}

const policy = syncPolicy();
if (event.session.status === "idle") {
    if (state.asked === baseHead && t - state.asked_at < hour) skip("already asked for this base commit within the last hour");
    await message(`Sync this worktree with ${base}: ${comparison.behind} commits arrived (now ${baseHead}).\n${policy}`);
    state.asked = baseHead;
    state.asked_at = t;
    state.sync_fire = event.fire_id;
} else {
    if (state.nudged === baseHead) skip("already added a sync todo for this base commit");
    await message(`${base} gained ${comparison.behind} commits (now ${baseHead}). Add the todo \`Sync with ${base}\` right after your current item, and run it at the next safe point under the sync policy below. Do not stop running work for it.\n${policy}`, { delivery: "guide" });
    state.nudged = baseHead;
}

function lastLine(reply: Untrusted, marker: string): boolean {
    return reply.equals(marker) || reply.endsWith(`\n${marker}`);
}

function syncPolicy(): string {
    return "Sync policy:\n"
        + `1. Work only at a safe point. No background job or subagent you started is running, and you are not mid-edit. Otherwise add the todo \`Sync with ${base}\` after the current item and end with SYNC-MAIN: WAIT.\n`
        + `2. Read what arrived. Run \`git log --reverse --format=fuller HEAD..${base}\` with full messages, read \`git diff HEAD...${base} -- release-notes/\`, and list the files both sides changed. When more than ${brief_over} commits arrived or both sides changed the same files, delegate the reading to one read-only subagent. It returns each relevant change's motivation, its release-notes line, and what it implements that this branch also implements, works around, or depends on, with file:line pointers.\n`
        + `3. Commit this branch's finished, verified work first. Leave unfinished work uncommitted only when \`git merge-tree --write-tree HEAD ${base}\` reports no conflicts and no file that ${base} changed is dirty here. Otherwise finish the unit first and end with SYNC-MAIN: WAIT.\n`
        + `4. Run \`git merge ${base}\`. Never rebase, push, or touch the main checkout. Resolve conflicts with both intents kept. Where ${base} now implements what this branch implements or works around, adopt ${base}'s version and drop the duplicate when it fits in the merge, and add a todo when it does not. Move release-notes bullets to the next version's file when \`git tag -l v<version>\` shows their version shipped. After a Cargo.toml or Cargo.lock conflict, run \`cargo hakari generate\` and \`cargo hakari manage-deps\`.\n`
        + `5. Run \`${check}\` and fix what the merge broke.\n`
        + "6. Reply with what arrived, what you adopted, the todos you added, and the conflicts you resolved. Explain any wait or what a person must decide before the marker. End with exactly one marker on the last line, in plain text without backticks or bold: SYNC-MAIN: DONE, SYNC-MAIN: WAIT, or SYNC-MAIN: BLOCKED.";
}
