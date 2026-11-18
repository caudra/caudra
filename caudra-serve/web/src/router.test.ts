import { expect, mock, test } from "bun:test"
import { createMemoryHistory } from "@tanstack/react-router"

import { SELF_NODE } from "@/lib/node"
import { appRouter, routedSession, routerSessionRoute, takePromptLink } from "#web/router"
import type { AppState, AppStore } from "@/store"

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

function promptLinkRouter(path: string) {
  const history = createMemoryHistory({ initialEntries: [path] })
  const openCenterTab = mock<AppState["openCenterTab"]>(() => undefined)
  const store = { getState: () => ({ openCenterTab }) } as unknown as AppStore
  return { history, router: appRouter(history), openCenterTab, store }
}

test("a new session address opens a tab offering its prompt, then leaves for Home", async () => {
  const { history, router, openCenterTab, store } = promptLinkRouter("/new?prompt=Fix%20it&node=self")
  await router.load()

  takePromptLink(router, store, `https://caudra.test${history.location.href}`)
  await router.load()

  expect(openCenterTab.mock.calls).toEqual([[{ kind: "chat-new", nonce: expect.any(String), node: SELF_NODE, prompt: "Fix it" }, { focus: true }]])
  expect(router.state.location.pathname).toBe("/")
  expect(history.length).toBe(1)
})

test("any other address opens nothing", async () => {
  const { history, router, openCenterTab, store } = promptLinkRouter("/sessions/session-1?prompt=Fix")
  await router.load()

  takePromptLink(router, store, `https://caudra.test${history.location.href}`)

  expect(openCenterTab).not.toHaveBeenCalled()
  expect(routedSession(router)).toBe("session-1")
})
