export const meta = {
  name: "ci_watch",
  description: "Watches GitHub Actions on a branch and opens a session to look into each new failure.",
  tools: {
    watch: {
      description: "Watches a repository's branch and names the checkout a session investigates failures in.",
      input: {
        type: "object",
        properties: {
          repo: { type: "string", pattern: "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$" },
          branch: { type: "string", minLength: 1, default: "main" },
          cwd: { type: "string", pattern: "^/home/alice/" },
        },
        required: ["repo", "cwd"],
        additionalProperties: false,
      },
    },
    status: {
      description: "Shows what is watched and the last run seen.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
  },
  triggers: {
    poll: { schedule: { cron: "*/10 * * * *" } },
    run_finished: { webhook: { secret: "CI_WATCH_HOOK", scheme: "github" } },
  },
  uses: { connections: { code: "github" }, sessions: { cwd: ["/home/alice"] } },
};

/** The most run ids remembered; older ones drop off first. */
const MAX_HANDLED = 20;

interface Watch {
  repo: string;
  branch: string;
  cwd: string;
  /** The runs settled already, oldest first, whatever order they arrived in. */
  handled?: number[];
}

interface Run {
  id: number;
  conclusion: string | null;
  display_title: string;
  html_url: string;
  head_branch: string;
}

export async function watch(input: { repo: string; branch?: string; cwd: string }, ctx: AppContext) {
  const watched: Watch = { repo: input.repo, branch: input.branch ?? "main", cwd: input.cwd };
  await ctx.state.put("watch", watched);
  return watched;
}

export async function status(_input: {}, ctx: AppContext) {
  return (await ctx.state.get<Watch>("watch")) ?? null;
}

export async function on_poll(_event: ScheduleEvent, ctx: AppContext) {
  const watched = await ctx.state.get<Watch>("watch");
  if (watched === undefined) return "nothing watched";
  const response = await ctx.connections.code.request("GET", `repos/${watched.repo}/actions/runs`, {
    query: { branch: watched.branch, per_page: 1 },
  });
  if (response.status !== 200) return `GitHub answered ${response.status}`;
  const run: Run | undefined = response.json?.workflow_runs?.[0];
  return await settle(watched, run, ctx);
}

export async function on_run_finished(event: WebhookEvent, ctx: AppContext) {
  const watched = await ctx.state.get<Watch>("watch");
  if (watched === undefined) return "nothing watched";
  if (event.headers["x-github-event"] !== "workflow_run" || event.body?.action !== "completed") {
    return "not a finished workflow run";
  }
  const run: Run | undefined = event.body.workflow_run;
  if (typeof run !== "object" || run === null || typeof run.id !== "number") {
    return "not a finished workflow run";
  }
  if (event.body.repository?.full_name !== watched.repo || run.head_branch !== watched.branch) {
    return "another repository or branch";
  }
  return await settle(watched, run, ctx);
}

/**
 * Opens one session per new failed run; a run settled before, or still running, opens none. A
 * session that does not open fails the run, which leaves the run unsettled for the next poll.
 */
async function settle(watched: Watch, run: Run | undefined, ctx: AppContext) {
  const handled = watched.handled ?? [];
  if (run === undefined || run.conclusion === null || handled.includes(run.id)) return "nothing new";
  const remember = () =>
    ctx.state.put("watch", { ...watched, handled: [...handled, run.id].slice(-MAX_HANDLED) });
  if (run.conclusion !== "failure") {
    await remember();
    return `run ${run.id} ended ${run.conclusion}`;
  }
  const prompt =
    `CI failed on ${watched.branch} in ${watched.repo}: run ${run.id}, ${run.html_url}.\n` +
    "Read the failed job's log with the gh CLI, find the cause, and fix it on a new branch. " +
    "Do not push. Reply with the cause and the fix.";
  const opened = await ctx.sessions.commission(prompt, { cwd: watched.cwd });
  await remember();
  return opened;
}
