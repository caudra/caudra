export const meta = {
  name: "watch_pr",
  description:
    "pstack's watch-pr polls GitHub pull requests every two minutes and messages the session watching each one when its head, checks, reviews, or merge state change, and once it is merged or closed.",
  tools: {
    watch: {
      description:
        "Watches a pull request for a session meta.uses.sessions.message names, or moves its watch to that session. Refuses another session, and a pull request past the 8 watched.",
      input: {
        type: "object",
        properties: {
          repo: { type: "string", pattern: "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$" },
          number: { type: "integer", minimum: 1 },
          session: { type: "string", pattern: "^@?[a-z0-9][a-z0-9-]{0,31}$" },
        },
        required: ["repo", "number", "session"],
        additionalProperties: false,
      },
    },
    unwatch: {
      description: "Stops watching a pull request.",
      input: {
        type: "object",
        properties: {
          repo: { type: "string", pattern: "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$" },
          number: { type: "integer", minimum: 1 },
        },
        required: ["repo", "number"],
        additionalProperties: false,
      },
    },
    watched: {
      description: "Lists the pull requests watched, each with its session and the state last seen.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
  },
  triggers: {
    poll: { schedule: { cron: "*/2 * * * *" } },
  },
  uses: {
    connections: { github: "github" },
    sessions: { message: ["@pr-watch"] },
    notify: true,
  },
};

const PREFIX = "pr/";
/** The most `ctx.sessions.message` sends in one run. */
const MAX_WATCHED = 8;
/** The most `ctx.notify` pushes in one run. */
const MAX_NOTIFICATIONS = 3;
const PER_PAGE = 100;
const SHORT_SHA = 12;
const SHA_PATTERN = /^[0-9a-f]{40}$/;
const RUN_STATUSES = ["queued", "in_progress", "waiting", "requested", "pending"];
const CONCLUSIONS = ["success", "failure", "neutral", "cancelled", "skipped", "timed_out", "action_required", "stale", "startup_failure"];
const MERGEABLE_STATES = ["clean", "dirty", "blocked", "behind", "unstable", "has_hooks", "unknown", "draft"];
const REVIEW_STATES = ["APPROVED", "CHANGES_REQUESTED", "COMMENTED", "DISMISSED", "PENDING"];

interface Watch {
  repo: string;
  number: number;
  session: string;
  /** The pull request's state when last polled, built only from the names above. */
  signature?: string;
  head?: string;
}

function keyOf(repo: string, number: number): string {
  return `${PREFIX}${repo}/${number}`;
}

export async function watch(input: { repo: string; number: number; session: string }, ctx: AppContext) {
  const targets: string[] = meta.uses.sessions.message;
  const session = input.session.startsWith("@") ? input.session : `@${input.session}`;
  if (!targets.includes(session)) {
    throw new Error(
      `${session} is not in meta.uses.sessions.message (${targets.join(", ")}): add it there and publish again`,
    );
  }
  const key = keyOf(input.repo, input.number);
  const existing = await ctx.state.get<Watch>(key);
  if (existing === undefined && (await ctx.state.list(PREFIX, { limit: MAX_WATCHED })).length >= MAX_WATCHED) {
    throw new Error(`already watching ${MAX_WATCHED} pull requests: unwatch one first`);
  }
  const watched: Watch = { ...existing, repo: input.repo, number: input.number, session };
  await ctx.state.put(key, watched);
  return watched;
}

export async function unwatch(input: { repo: string; number: number }, ctx: AppContext) {
  const key = keyOf(input.repo, input.number);
  const removed = (await ctx.state.get<Watch>(key)) !== undefined;
  if (removed) await ctx.state.delete(key);
  return { removed };
}

export async function watched(_input: {}, ctx: AppContext) {
  return (await ctx.state.list<Watch>(PREFIX)).map((entry) => entry.value);
}

export async function on_poll(_event: ScheduleEvent, ctx: AppContext) {
  const entries = await ctx.state.list<Watch>(PREFIX, { limit: MAX_WATCHED });
  if (entries.length === 0) return "nothing watched";
  const outcomes: string[] = [];
  const pushed = { count: 0 };
  for (const { key, value } of entries) {
    let outcome: string;
    try {
      outcome = await poll(key, value, ctx, pushed);
    } catch (error) {
      outcome = (error as Error).message;
    }
    outcomes.push(`${value.repo}#${value.number}: ${outcome}`);
  }
  return outcomes.join("; ");
}

/**
 * Reads one pull request and messages its session when it changed since the last poll. A message
 * that fails leaves the state as it was, so the next poll tries again.
 */
async function poll(key: string, watched: Watch, ctx: AppContext, pushed: { count: number }): Promise<string> {
  const name = `${watched.repo}#${watched.number}`;
  const github = ctx.connections.github;
  const pull = await github.request("GET", `repos/${watched.repo}/pulls/${watched.number}`);
  if (pull.status !== 200 || pull.json === undefined) return `GitHub answered ${pull.status}`;
  if (pull.json.merged === true || pull.json.state === "closed") {
    const ended = pull.json.merged === true ? "merged" : "closed";
    await ctx.sessions.message(watched.session, `Pull request ${name} was ${ended}, so watch_pr stopped watching it.`);
    await ctx.state.delete(key);
    if (pushed.count < MAX_NOTIFICATIONS) {
      await ctx.notify(`${name} was ${ended}.`, { title: `pull request ${ended}` });
      pushed.count += 1;
    }
    return ended;
  }
  const head = pull.json.head?.sha;
  if (typeof head !== "string" || !SHA_PATTERN.test(head)) return "GitHub sent no head commit";
  const checks = await github.request("GET", `repos/${watched.repo}/commits/${head}/check-runs`, {
    query: { per_page: PER_PAGE },
  });
  if (checks.status !== 200 || checks.json === undefined) return `GitHub answered ${checks.status} for the check runs`;
  const reviews = await github.request("GET", `repos/${watched.repo}/pulls/${watched.number}/reviews`, {
    query: { per_page: PER_PAGE },
  });
  if (reviews.status !== 200 || !Array.isArray(reviews.json)) return `GitHub answered ${reviews.status} for the reviews`;

  const signature = describe(pull.json, checks.json, reviews.json);
  const previous = watched.signature;
  if (previous === signature && watched.head === head) return "unchanged";
  if (previous !== undefined) {
    const [owner, repo] = watched.repo.split("/");
    await ctx.sessions.message(
      watched.session,
      `Pull request ${name} changed on GitHub: head ${head.slice(0, SHORT_SHA)}, ${signature} (was ${previous}). ` +
        `In the \`code\` tool, run \`await pstack.watch_pr("--owner", "${owner}", "--repo", "${repo}", "--pr", "${watched.number}", "--status-only")\`, ` +
        "then act on its verdict as the drive mode of `pstack/poteto-mode/playbooks/babysit.md` says.",
    );
  }
  await ctx.state.put(key, { ...watched, signature, head });
  return previous === undefined ? "first state recorded" : "changed";
}

/** The pull request's state in names this app knows, so no text from GitHub reaches a message. */
function describe(pull: any, checks: any, reviews: any[]): string {
  const runCounts: Record<string, number> = {};
  const runs: any[] = Array.isArray(checks.check_runs) ? checks.check_runs : [];
  for (const run of runs) {
    tally(runCounts, run?.status === "completed" ? oneOf(run.conclusion, CONCLUSIONS) : oneOf(run?.status, RUN_STATUSES));
  }
  const reviewCounts: Record<string, number> = {};
  for (const review of reviews) tally(reviewCounts, oneOf(review?.state, REVIEW_STATES));
  const total = typeof checks.total_count === "number" ? checks.total_count : runs.length;
  return [
    `draft=${pull.draft === true}`,
    `mergeable=${oneOf(pull.mergeable_state, MERGEABLE_STATES)}`,
    `checks=${total}`,
    ...counted(runCounts),
    `reviews=${reviews.length}`,
    ...counted(reviewCounts),
  ].join(" ");
}

/** The name in `known` that `value` equals, or "other". */
function oneOf(value: unknown, known: string[]): string {
  return known.find((name) => value === name) ?? "other";
}

function tally(counts: Record<string, number>, key: string) {
  counts[key] = (counts[key] ?? 0) + 1;
}

function counted(counts: Record<string, number>): string[] {
  return Object.keys(counts)
    .sort()
    .map((key) => `${key}=${counts[key]}`);
}
