export const meta = {
  name: "triage",
  description: "Lists your open Jira issues and nudges the stale ones with a comment.",
  tools: {
    mine: {
      description: "Lists your open Jira issues, least recently updated first.",
      input: { type: "object", additionalProperties: false },
      read_only: true,
    },
    issue: {
      description: "Reads one issue with its description and comments.",
      input: {
        type: "object",
        properties: { key: { type: "string", pattern: "^[A-Z][A-Z0-9]+-[0-9]+$" } },
        required: ["key"],
        additionalProperties: false,
      },
      read_only: true,
    },
    nudge: {
      description: "Comments on an open issue to ask for an update. Nudges each issue once.",
      input: {
        type: "object",
        properties: {
          key: { type: "string", pattern: "^[A-Z][A-Z0-9]+-[0-9]+$" },
          text: { type: "string", minLength: 1, maxLength: 500 },
        },
        required: ["key", "text"],
        additionalProperties: false,
      },
    },
  },
  uses: { connections: { tracker: { service: "jira", write: ["POST"] } } },
};

export async function mine(_input: {}, ctx: AppContext) {
  const page = await ctx.connections.tracker.search("");
  return page.items
    .filter((issue) => !issue.done)
    .sort((a, b) => a.updated_at.localeCompare(b.updated_at))
    .map((issue) => ({ key: issue.key, title: issue.title, updated_at: issue.updated_at }));
}

export async function issue(input: { key: string }, ctx: AppContext) {
  return await ctx.connections.tracker.issue(input.key);
}

export async function nudge(input: { key: string; text: string }, ctx: AppContext) {
  const key = `nudged/${input.key}`;
  if ((await ctx.state.get<number>(key)) !== undefined) {
    throw new Error(`${input.key} was already nudged`);
  }
  const issue = await ctx.connections.tracker.issue(input.key);
  if (issue.done) {
    throw new Error(`${input.key} is already ${issue.state}`);
  }
  const response = await ctx.connections.tracker.request("POST", `issue/${input.key}/comment`, {
    json: {
      body: {
        type: "doc",
        version: 1,
        content: [{ type: "paragraph", content: [{ type: "text", text: input.text }] }],
      },
    },
  });
  if (response.status !== 201) {
    throw new Error(`Jira answered ${response.status}: ${response.text}`);
  }
  await ctx.state.put(key, ctx.now());
  return { comment: (response.json as { id: string }).id };
}
