import { expect, test } from "bun:test"
import { createMemoryHistory } from "@tanstack/react-router"

import { appRouter, routedSession, routerSessionRoute } from "@/router"

const storage = { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }

test.each([
  ["/", null],
  ["/sessions/session-1?panel=terminal", "session-1"],
  ["/sessions/a%20b?file=src%2Fmain.ts", "a b"],
  ["/unrelated/path", null],
] as const)("the router reads %s", async (path, id) => {
  const router = appRouter(createMemoryHistory({ initialEntries: [path] }))
  await router.load()
  expect(routedSession(router)).toBe(id)
})

test("opening the selected session preserves its linked panel and file", async () => {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/sessions/session-1?panel=files&file=src%2Fmain.ts"] }))
  await router.load()
  routerSessionRoute(router, storage).write("session-1")
  expect(router.state.location.search).toEqual({ panel: "files", file: "src/main.ts" })
})
