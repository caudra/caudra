import { expect, test } from "bun:test"

import { createAppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"

const SESSION = "ses_changes"
const REFUSAL = "changes unavailable"

test("loadChanges answers why a page failed so a screen can offer a retry", async () => {
  const app = createAppStore({
    page: TEST_PAGE,
    fetch: (async () => Response.json({})) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  app.setState({ sessionChanges: async () => { throw new Error(REFUSAL) } })
  expect(await app.getState().loadChanges(SESSION)).toBe(REFUSAL)
  app.setState({ sessionChanges: async () => ({ source: "recorded", turns: [] }) })
  expect(await app.getState().loadChanges(SESSION)).toBeNull()
  expect(app.getState().turnChanges[SESSION]?.complete).toBe(true)
})
