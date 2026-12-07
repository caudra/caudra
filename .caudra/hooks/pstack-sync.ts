// Keeps the bundled pstack current and translated for Caudra. See
// CONTRIBUTING.md, "Keeping the skill packs current".
//
// Arm it in a session that works in its own worktree, under autopilot, in Build
// mode: ask the agent to arm the pstack-sync hook with the two paths, or run this
// in the `code` tool with your own paths.
//
// await hooks.arm({
//     "name": "pstack-sync",
//     "description": "Once a day: merge main into this worktree's branch, pull cursor/plugins, sync the bundled pstack, retranslate what changed with the skillpack-translate skill, validate, then fast-forward local main",
//     "on": [
//         { "kind": "schedule", "cron": "*/30 * * * *" },
//         { "kind": "armed" },
//         { "kind": "goal_finished", "verdicts": ["met", "impossible", "cleared", "stalled"] },
//         { "kind": "idle" }
//     ],
//     "action": { "source": { "file": ".caudra/hooks/pstack-sync.ts" } },
//     "args": {
//         "main_worktree": "/home/me/caudra",
//         "plugins_checkout": "/home/me/cursor-plugins"
//     }
// });
//
// The schedule fires on the wall clock's hours and half hours.
//
// "main_worktree" is the absolute path of the checkout that has main checked
// out, and "plugins_checkout" the absolute path of a cursor/plugins clone with
// its default branch checked out. Optional args: "branch" (default
// "pstack-sync"), the branch this worktree has checked out; "start_hour" (7,
// from 0 to 23), the local hour from which the daily run may start;
// "continuation_limit" (40, from 1 to 100), the automatic continuations each
// step's goal may take; "wait_notice_hours" (12, from 1 to 168), how long
// landing may wait on a busy main checkout before you are told; and
// "step_notice_hours" (6, from 1 to 168), how long a step's goal may stay open,
// or wait to start, before you are told. An unknown arg or a value out of range
// disarms the hook with a notification that names it, so /hooks shows why it
// stopped.
//
// The session sets a step's goal when it takes the hook's request, which can
// wait, for example while a limit on hook turns holds it back. The hook treats
// the goal as gone only after it saw the goal open. The landing request expires
// after an hour, when the hook asks again, and the reply to any of its requests
// counts. After 4 requests in a row without a reply, it stops and tells you.

type Step = "sync" | "pull" | "translate" | "validate" | "land";

const ARGS = [
    "main_worktree",
    "plugins_checkout",
    "branch",
    "start_hour",
    "continuation_limit",
    "wait_notice_hours",
    "step_notice_hours",
];
const HOUR = 3600;
const LAND_EXPIRES = "1h";
const MAX_LAND_ASKS = 4;
const GONE_AFTER = 2 * HOUR;
const PASSING_ERRORS = ["rate_limit", "overloaded", "timeout", "network"];

const {
    main_worktree,
    plugins_checkout,
    branch = "pstack-sync",
    start_hour = 7,
    continuation_limit = 40,
    wait_notice_hours = 12,
    step_notice_hours = 6,
}: {
    main_worktree: string;
    plugins_checkout: string;
    branch?: string;
    start_hour?: number;
    continuation_limit?: number;
    wait_notice_hours?: number;
    step_notice_hours?: number;
} = args;
const t = now();
const today = t.date;
let step: Step | undefined = state.step;
const goalOptions = { continuation_limit };

const problem = argProblem();
if (problem !== null) {
    await notify(`pstack-sync disarmed: ${problem}. Arm it again with that fixed.`);
    done(problem);
}
const openGoal = event.session.goal;
if (state.current != null && openGoal !== null && openGoal.condition === state.current) state.goal_seen = true;

function argProblem(): string | null {
    const unknown = Object.keys(args).filter((name) => !ARGS.includes(name));
    if (unknown.length > 0) return `unknown arg ${unknown.map((name) => `"${name}"`).join(", ")}`;
    if (main_worktree.length === 0) return `"main_worktree" is empty`;
    if (plugins_checkout.length === 0) return `"plugins_checkout" is empty`;
    if (branch.length === 0) return `"branch" is empty`;
    return outOfRange("start_hour", start_hour, 0, 23)
        ?? outOfRange("continuation_limit", continuation_limit, 1, 100)
        ?? outOfRange("wait_notice_hours", wait_notice_hours, 1, 168)
        ?? outOfRange("step_notice_hours", step_notice_hours, 1, 168);
}

function outOfRange(name: string, value: number, min: number, max: number): string | null {
    if (Number.isInteger(value) && value >= min && value <= max) return null;
    return `"${name}" must be a whole number from ${min} to ${max}, not ${value}`;
}

/** Why a run cannot start in this session, or `null`. */
function blocker(session: SessionView): string | null {
    if (session.goal !== null) return "another goal is active";
    if (session.autopilot === null) return "autopilot is not engaged, run /autopilot";
    if (session.mode !== "build") return "the session is not in Build mode";
    return null;
}

function goalFor(step: Step, run: string): string {
    const report = `target/pstack-sync/${run}.md`;
    return `pstack-sync run ${run}, ${stepGoal(step, report)} Never push, and change nothing in ${main_worktree}.`;
}

function stepGoal(step: Step, report: string): string {
    switch (step) {
        case "sync":
            return `step 1 of 4, sync: this worktree is on branch ${branch} with no uncommitted changes, local main is an ancestor of HEAD (\`git merge-base --is-ancestor main HEAD\` succeeds), and \`make check\` passes. Get there by running \`git merge main\` in this worktree and resolving every conflict on ${branch}, keeping the intent of both sides. Commit leftovers from an earlier run if they are a finished pstack update, and revert them otherwise.`;
        case "pull":
            return `step 2 of 4, pull: \`git -C ${plugins_checkout} pull --ff-only\` has succeeded, \`make sync-pstack ARGS='--source ${plugins_checkout}'\` has run in this worktree, and ${report} records the cursor/plugins commit and every TRANSLATE, NEW, ORPHAN, and PORT line it printed. A sync that changes nothing under caudra-pstack/upstream/ meets this step with a report that says so. Change no translation or code in this step, and change nothing in ${plugins_checkout} beyond the pull.`;
        case "translate":
            return `step 3 of 4, translate: every line of ${report} is settled following the skillpack-translate skill, which you load first, and the report says for each what was done. \`cargo test -p caudra-pstack\` passes, so no served page names a Cursor term and every translation is marked with \`make sync-pstack ARGS='--mark <path>'\`. The update is committed on ${branch} as \`chore(pstack): sync cursor/plugins <short commit>\`, with a release-notes bullet and \`make gen-docs\` when users would see the change (a skill, command, or profile added or removed, a ported script's behaviour). \`git status\` is clean. A run whose sync changed nothing meets this step as it is. This step needs no decision from a person: a translation the skill does not cover gets the closest reading, and it is listed under "For a person" in the report without holding the step open.`;
        default:
            return `step 4 of 4, validate: either \`git rev-list --count main..HEAD\` prints 0, or \`make lint\`, \`make test\`, and \`make gen-docs-check\` all pass on a clean HEAD of ${branch}. A change that cannot be made to pass is reverted with a commit and listed under "For a person" in ${report}.`;
    }
}

function landMessage(run: string): string {
    const main = main_worktree;
    return [
        `Land the pstack-sync run ${run} on local main. Check these in order, stop at the first that holds, and end your reply with its marker as the last line, in plain text without backticks or bold.`,
        `1. \`git rev-list --count main..${branch}\` prints 0: PSTACK-SYNC LAND: NOTHING`,
        `2. \`git -C ${main} status --porcelain\` prints anything, \`git -C ${main} branch --show-current\` is not main, or \`git -C ${main} status\` reports a merge, rebase, cherry-pick, revert, or bisect in progress: PSTACK-SYNC LAND: WAIT`,
        `3. \`git merge-base --is-ancestor main ${branch}\` fails: PSTACK-SYNC LAND: STALE`,
        `4. Otherwise run \`git -C ${main} merge --ff-only ${branch}\`. When it succeeds: PSTACK-SYNC LAND: DONE. When it fails: PSTACK-SYNC LAND: FAILED, then the error on the same line.`,
        `Put the line PSTACK-SYNC REVIEW just before the marker when target/pstack-sync/${run}.md lists anything for a person. Never push. Never commit, stash, reset, or resolve anything in ${main}: conflicts are resolved on ${branch} only, in a later sync step.`,
    ].join("\n");
}

async function startStep(next: Step) {
    state.step = next;
    state.current = (await set_goal(goalFor(next, state.run), goalOptions)).condition;
    state.step_at = t.unix;
    state.goal_seen = null;
}

/** Asks to land; the reply to this or any earlier request still outstanding counts. */
async function land() {
    await message(landMessage(state.run), { expires: LAND_EXPIRES });
    state.land_fires = [...(state.land_fires ?? []), event.fire_id].slice(-MAX_LAND_ASKS);
    state.land_asks = (state.land_asks ?? 0) + 1;
    state.land_sent = t.unix;
}

function answered() {
    state.land_fires = null;
    state.land_asks = null;
    state.land_sent = null;
}

async function halt(notice: string) {
    state.halted = true;
    await notify(notice);
}

switch (event.trigger) {
    case "schedule": {
        if (state.halted === true) skip("halted: arm pstack-sync again to resume");
        if (step === "land") {
            if (state.land_asks != null) {
                const quiet = event.session.status === "idle" && t.unix - (state.land_sent ?? 0) >= HOUR;
                if (!quiet) skip("landing in progress");
                if (state.land_asks >= MAX_LAND_ASKS) {
                    await halt(`pstack-sync stopped: it asked ${MAX_LAND_ASKS} times to land the ${state.run} run and got no reply. Check /hooks for why its requests wait, then arm pstack-sync again.`);
                    return;
                }
                await log("the landing request got no answer within an hour, asking again");
            }
            if (state.wait_since != null && state.waited_notice !== true && t.unix - state.wait_since > wait_notice_hours * HOUR) {
                state.waited_notice = true;
                await notify(`pstack-sync has waited ${wait_notice_hours} hours to land on main, because ${main_worktree} is busy: changed or untracked files, another branch, or an operation in progress.`);
            }
            await land();
            return;
        }
        if (step != null) {
            const session = event.session;
            const seen = state.goal_seen === true;
            const gone = seen && session.goal === null && session.status === "idle" && t.unix - session.status_since > GONE_AFTER;
            if (!gone) {
                const started = state.step_at ?? t.unix;
                if (state.stuck_notice !== started && t.unix - started > step_notice_hours * HOUR) {
                    state.stuck_notice = started;
                    await notify(seen
                        ? `pstack-sync's ${step} step of the ${state.run} run has had its goal open for over ${step_notice_hours} hours, so it may be looping. Check the session: /goal clear stops the step, and arming pstack-sync again retries it.`
                        : `pstack-sync's ${step} step of the ${state.run} run has waited over ${step_notice_hours} hours for its goal to start. Check /hooks for why its request waits.`);
                    return;
                }
                skip(seen ? `the ${step} step is in progress` : `the ${step} step's goal waits to start`);
            }
            await halt(`pstack-sync stopped: the ${step} goal of the ${state.run} run ended without finishing. Arm pstack-sync again to retry the step.`);
            return;
        }
        if (state.run === today) skip("today's run is done");
        if (t.hour < start_hour) skip(`before ${start_hour}:00`);
        const blocked = blocker(event.session);
        if (blocked !== null) {
            if (state.nagged === today) skip(blocked);
            state.nagged = today;
            await notify(`pstack-sync cannot start today's run: ${blocked}.`);
            return;
        }
        state.run = today;
        await startStep("sync");
        return;
    }
    case "goal_finished": {
        if (state.current == null || event.condition !== state.current) skip("not a pstack-sync goal");
        if (event.verdict === "stalled") {
            if (state.step_at != null && state.stuck_notice === state.step_at) skip("already told that this step is stuck");
            state.stuck_notice = state.step_at;
            await notify(`pstack-sync's ${step} step of the ${state.run} run stopped making progress, and its goal stays open. Check the session: a reply there lets it go on, /goal clear stops the step, and arming pstack-sync again retries it.`);
            return;
        }
        state.current = null;
        state.goal_seen = null;
        if (event.verdict !== "met") {
            await halt(`pstack-sync stopped at the ${step} step of the ${state.run} run: the goal was ${event.verdict}. Fix what blocked it, then arm pstack-sync again.`);
            return;
        }
        const next: Step =
            step === "sync" && state.resync !== true ? "pull"
            : step === "pull" ? "translate"
            : step === "translate" || step === "sync" ? "validate"
            : "land";
        if (next !== "land") {
            await startStep(next);
            return;
        }
        state.step = next;
        state.resync = null;
        state.step_at = null;
        await land();
        return;
    }
    case "idle": {
        const startedBy = event.started_by;
        const asked: string[] = state.land_fires ?? [];
        if (step !== "land" || state.land_asks == null || startedBy.kind !== "hook" || !asked.includes(startedBy.fire_id)) {
            skip("not a landing turn");
        }
        answered();
        if (event.outcome !== "completed") {
            if (PASSING_ERRORS.includes(event.error_kind ?? "")) {
                skip("the landing turn hit a passing error, the next check asks again");
            }
            await halt(`pstack-sync could not land the ${state.run} run: the turn ended ${event.outcome}. Arm pstack-sync again to retry.`);
            return;
        }
        const reply = event.last_response.trim();
        if (reply.endsWith("PSTACK-SYNC LAND: WAIT")) {
            state.wait_since ??= t.unix;
            skip("the main checkout is busy, the next check asks again");
        }
        if (reply.endsWith("PSTACK-SYNC LAND: STALE")) {
            state.resync = true;
            await startStep("sync");
            return;
        }
        const landed = reply.endsWith("PSTACK-SYNC LAND: DONE");
        if (!landed && !reply.endsWith("PSTACK-SYNC LAND: NOTHING")) {
            await halt(`pstack-sync could not land the ${state.run} run. The transcript says why. Arm pstack-sync again to retry.`);
            return;
        }
        const review = reply.contains("PSTACK-SYNC REVIEW");
        state.step = null;
        state.halted = null;
        state.wait_since = null;
        state.waited_notice = null;
        const report = `target/pstack-sync/${state.run}.md in the pstack-sync worktree`;
        if (landed && review) {
            await notify(`pstack-sync landed the ${state.run} pstack update on main, and some of it needs a person: see ${report}.`);
        } else if (landed) {
            await notify(`pstack-sync landed the ${state.run} pstack update on main. Report: ${report}.`);
        } else if (review) {
            await notify(`pstack-sync found nothing to land on ${state.run}, and some findings need a person: see ${report}.`);
        } else {
            await log("nothing to land");
        }
        return;
    }
    case "armed": {
        if (event.reason !== "manual") {
            if (step === "land" && state.land_asks != null) state.land_sent = null;
            skip(`armed on ${event.reason}, the next check carries on`);
        }
        state.halted = null;
        if (step === "land") {
            state.land_asks = null;
            await land();
            return;
        }
        const blocked = blocker(event.session);
        if (blocked !== null) {
            await notify(`pstack-sync cannot run: ${blocked}. Fix that, then arm it again.`);
            return;
        }
        if (step == null) {
            state.run = today;
            step = "sync";
        }
        await startStep(step);
        return;
    }
}
