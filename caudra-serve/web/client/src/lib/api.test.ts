import { expect, test } from "bun:test"

import { Refused, signedIn } from "@/lib/api"

const CONFLICT = 409
const MESSAGE = "worktree app has 1 terminal open in it. Close it first"
const BLOCKED = { error: `${MESSAGE}\n`, blockers: [{ kind: "terminal", id: 3 }] }

async function refusal(response: Response): Promise<Refused> {
  const send = signedIn(async () => response, { getItem: () => null, setItem: () => undefined, removeItem: () => undefined })
  return (await send("/api/n/self/worktrees/app", { method: "DELETE" }).catch((error: unknown) => error)) as Refused
}

test("a refusal answered as JSON gives its error as the message and keeps the rest", async () => {
  const refused = await refusal(Response.json(BLOCKED, { status: CONFLICT }))

  expect(refused).toBeInstanceOf(Refused)
  expect(refused.message).toBe(MESSAGE)
  expect(refused.status).toBe(CONFLICT)
  expect(refused.details).toEqual(BLOCKED)
})

test.each([
  ["text", new Response(`${MESSAGE}\n`, { status: CONFLICT }), MESSAGE],
  ["JSON with no error", Response.json({ blockers: [] }, { status: CONFLICT }), JSON.stringify({ blockers: [] })],
  ["empty", new Response(null, { status: CONFLICT, statusText: "Conflict" }), `${CONFLICT} Conflict`],
])("a refusal answered as %s keeps today's message and no details", async (_, response, message) => {
  const refused = await refusal(response)

  expect(refused.message).toBe(message)
  expect(refused.details).toBeUndefined()
})
