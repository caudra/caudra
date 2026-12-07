export const meta = {
  name: "sync_main",
  description: "Opens a session to merge a base branch into a worktree whenever the base moves on GitHub.",
  tools: {
    watch: {
      description: "Keeps a worktree current with a repository's base branch.",
      input: {
        type: "object",
        properties: {
          name: { type: "string", pattern: "^[a-z0-9][a-z0-9-]{0,63}$" },
          repo: { type: "string", pattern: "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$" },
          base: { type: "string", minLength: 1, default: "main" },
          cwd: { type: "string", pattern: "^/home/alice/" },
          check: { type: "string", minLength: 1, default: "make check" },
        },
        required: ["name", "repo", "cwd"],
        additionalProperties: false,
      },
    },
    unwatch: {
      description: "Stops keeping a worktree current.",
      input: {
        type: "object",
        properties: { name: { type: "string" } },
        required: ["name"],
        additionalProperties: false,
      },
      destructive: true,
    },
    watched: {
      description: "Lists the worktrees kept current and the base commit each last synced to.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
  },
  triggers: { check: { schedule: { cron: "*/15 * * * *" } } },
  uses: { connections: { code: "github" }, sessions: { cwd: ["/home/alice"] } },
};

interface Worktree {
  name: string;
  repo: string;
  base: string;
  cwd: string;
  check: string;
  synced?: string;
}

const PREFIX = "worktree/";

export async function watch(
  input: { name: string; repo: string; base?: string; cwd: string; check?: string },
  ctx: AppContext,
) {
  const worktree: Worktree = {
    name: input.name,
    repo: input.repo,
    base: input.base ?? "main",
    cwd: input.cwd,
    check: input.check ?? "make check",
  };
  await ctx.state.put(PREFIX + input.name, worktree);
  return worktree;
}

export async function unwatch(input: { name: string }, ctx: AppContext) {
  await ctx.state.delete(PREFIX + input.name);
  return null;
}

export async function watched(_input: {}, ctx: AppContext) {
  const entries = await ctx.state.list<Worktree>(PREFIX);
  return entries.map((entry) => entry.value);
}

/**
 * One session per worktree each time its base moves; at most three per check, the rest next time.
 * A worktree whose session did not open stays unsynced, so the next check tries it again.
 */
export async function on_check(_event: ScheduleEvent, ctx: AppContext) {
  const opened: string[] = [];
  for (const { key, value: worktree } of await ctx.state.list<Worktree>(PREFIX)) {
    if (opened.length === 3) break;
    const response = await ctx.connections.code.request(
      "GET",
      `repos/${worktree.repo}/commits/${worktree.base}`,
    );
    if (response.status !== 200) {
      ctx.log(`${worktree.repo}@${worktree.base}: GitHub answered ${response.status}`);
      continue;
    }
    const head: string = response.json.sha;
    if (head === worktree.synced) continue;
    try {
      const { session } = await ctx.sessions.commission(policy(worktree, head), { cwd: worktree.cwd });
      await ctx.state.put(key, { ...worktree, synced: head });
      opened.push(session);
    } catch (error) {
      ctx.log(`${worktree.name}: no session opened: ${error}`);
    }
  }
  return opened;
}

function policy(worktree: Worktree, head: string): string {
  const base = worktree.base;
  return `Sync this worktree with ${base}, now at ${head} on GitHub.\n`
    + `1. Run \`git fetch\` and work only at a safe point: nothing of yours running and no edit half done. Otherwise stop and say why.\n`
    + `2. Read what arrived with \`git log --reverse HEAD..origin/${base}\`, and list the files both sides changed.\n`
    + `3. Commit this branch's finished work first, then run \`git merge origin/${base}\`. Never rebase, push, or touch another checkout. Resolve conflicts keeping both intents.\n`
    + `4. Run \`${worktree.check}\` and fix what the merge broke.\n`
    + "5. Reply with what arrived, the conflicts you resolved, and anything a person must decide.";
}
