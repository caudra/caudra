import { expect, test } from "bun:test"
import { createMemoryHistory } from "@tanstack/react-router"

import { appRouter, routedSession, routerSessionRoute } from "@/router"

const LEGACY_SESSION = "4Qm8Mfo2VLLqDxkCzGtGv3"
const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const storage = { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }

test.each([
  ["/", null],
  ["/sessions/session-1?panel=changes", "session-1"],
  ["/sessions/a%20b?file=src%2Fmain.ts", "a b"],
  ["/unrelated/path", null],
  [`/sessions/${SESSION}`, SESSION],
  [`/sessions/${LEGACY_SESSION}`, SESSION],
  [`/sessions/${LEGACY_SESSION}%2Ftsk_review`, `${SESSION}/tsk_review`],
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

test.each([
  ["a session that takes over the tab at an address naming none replaces it", "/", true, 1],
  ["a session opened from an address naming none adds to the history", "/", false, 2],
  ["a session that takes over a tab never replaces another session's address", "/sessions/session-1", true, 2],
] as const)("%s", async (_, path, takesOver, entries) => {
  const history = createMemoryHistory({ initialEntries: [path] })
  const router = appRouter(history)
  await router.load()

  routerSessionRoute(router, storage).write(SESSION, takesOver)
  await router.load()

  expect(routedSession(router)).toBe(SESSION)
  expect(history.length).toBe(entries)
})
