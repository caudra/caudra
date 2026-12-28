import { expect, mock, test } from "bun:test"
import { createMemoryHistory } from "@tanstack/react-router"

import { SELF_NODE } from "@/lib/node"
import { ALL_SPACES } from "@/spaces/api"
import { testNodeId } from "@/test/ids"
import { RELEASE, spacesHub, storeOn } from "@/test/spaces"
import { appRouter, followFocusedChat, onFleetPage, routedSession, routerSessionRoute, syncSessionRoute, takePromptLink } from "#web/router"
import type { AppState, AppStore } from "@/store"

const LEGACY_SESSION = "4Qm8Mfo2VLLqDxkCzGtGv3"
const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const OTHER_SESSION = "ses_1vkjvr2phecyyz4a0pmkzqbyq8"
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

test("a linked chat address keeps the node across reloads without a live holder", async () => {
  const history = createMemoryHistory({ initialEntries: ["/"] })
  const router = appRouter(history)
  await router.load()
  const node = testNodeId("g")
  routerSessionRoute(router, storage).write(SESSION, false, node)
  await router.load()
  const fresh = appRouter(createMemoryHistory({ initialEntries: [history.location.href] }))
  await fresh.load()
  const route = routerSessionRoute(fresh, storage)
  expect(route.read()).toBe(SESSION)
  expect(route.readNode?.()).toBe(node)
  route.write(OTHER_SESSION, false, SELF_NODE)
  await fresh.load()
  expect(route.readNode?.()).toBeUndefined()
})

test("opening the selected session preserves its linked panel and file", async () => {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/sessions/session-1?panel=files&file=src%2Fmain.ts"] }))
  await router.load()
  const route = routerSessionRoute(router, storage)
  route.write("session-1")
  expect(router.state.location.search).toEqual({ panel: "files", file: "src/main.ts" })
  const node = testNodeId("g")
  route.write("session-1", false, node)
  await router.load()
  expect(router.state.location.search).toEqual({ panel: "files", file: "src/main.ts", sessionNode: node })
  expect(router.history.length).toBe(1)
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

test.each([
  ["/nodes", true],
  ["/usage", true],
  ["/nodes/self/overview", true],
  ["/nodes/self/usage", true],
  [`/nodes/${testNodeId("g")}/providers`, true],
  ["/hub/devices", true],
  ["/hub/integrations", true],
  ["/hub/apps", true],
  ["/hub/apps/standup", true],
  ["/hub/connect", true],
  ["/hub/push", true],
  ["/hub/messaging", true],
  ["/", false],
  [`/sessions/${SESSION}`, false],
] as const)("%s is a fleet page: %p", (path, fleet) => {
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  expect(onFleetPage(router, path)).toBe(fleet)
})

test("a node's address without a section opens its overview in place", async () => {
  const history = createMemoryHistory({ initialEntries: ["/nodes/self"] })
  const router = appRouter(history)
  await router.load()

  expect(router.state.location.pathname).toBe("/nodes/self/overview")
  expect(history.length).toBe(1)
})

/** A router at a session, and a store that counts what resumed it. */
async function sessionThenFleet() {
  const history = createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=files`] })
  const router = appRouter(history)
  await router.load()
  const resume = mock(() => undefined)
  const store = { getState: () => ({ connection: "online", resume }) } as unknown as AppStore
  syncSessionRoute(router, store)
  await router.navigate({ to: "/nodes" })
  return { history, router, resume }
}

test.each<[string, string, Record<string, unknown>]>([
  ["", "/spaces", {}],
  ["undo=4", "/spaces", { undo: 4 }],
  [`space=${RELEASE}`, `/spaces/${RELEASE}/limits`, {}],
  [`space=${RELEASE}&tab=limits&edit=budget`, `/spaces/${RELEASE}/limits`, { edit: "budget" }],
  [`space=${RELEASE}&tab=contents`, `/spaces/${RELEASE}/memory`, {}],
  [`space=${RELEASE}&tab=activity&undo=4`, `/spaces/${RELEASE}/activity`, { undo: 4 }],
  [`space=${ALL_SPACES}`, `/spaces/${ALL_SPACES}/limits`, {}],
  ["edit=budget", `/spaces/${ALL_SPACES}/limits`, { edit: "budget" }],
  ["tab=activity", `/spaces/${ALL_SPACES}/activity`, {}],
  [`space=${RELEASE}&panel=docs&doc=spaces%2Fweb`, `/spaces/${RELEASE}/limits`, { panel: "docs", doc: "spaces/web" }],
])("the old address of the spaces with %j leads to %s in its place, with what was open", async (search, pathname, kept) => {
  const history = createMemoryHistory({ initialEntries: ["/", `/hub/spaces?${search}`] })
  const router = appRouter(history)
  await router.load()
  expect([router.state.location.pathname, history.length]).toEqual([pathname, 2])
  expect(router.state.location.search).toEqual(kept)
})

test.each(["", "/", "/nonsense", "/memory/deeper"])("a space with %j after it leads to its limits", async (rest) => {
  const router = appRouter(createMemoryHistory({ initialEntries: [`/spaces/${RELEASE}${rest}`] }))
  await router.load()
  expect(router.state.location.pathname).toBe(`/spaces/${RELEASE}/limits`)
})

test("a fleet page keeps the session the workspace showed, and coming back resumes nothing", async () => {
  const { router, resume } = await sessionThenFleet()

  expect(routedSession(router)).toBe(SESSION)
  router.history.back()
  await router.load()

  expect(router.state.location.pathname).toBe(`/sessions/${SESSION}`)
  expect(resume).not.toHaveBeenCalled()
})

test("a fleet page loaded first keeps its address until the workspace shows, which then follows the focused chat", async () => {
  const history = createMemoryHistory({ initialEntries: ["/nodes"] })
  const router = appRouter(history)
  await router.load()

  expect(followFocusedChat(router, storage, SESSION, true)).toBe(false)
  expect(router.latestLocation.pathname).toBe("/nodes")

  await router.navigate({ to: "/" })
  expect(followFocusedChat(router, storage, SESSION, true)).toBe(true)
  await router.load()
  expect(routedSession(router)).toBe(SESSION)
})

test.each([
  ["an address naming a session wins on the first call", true, SESSION],
  ["a later focus moves the address", false, OTHER_SESSION],
] as const)("%s", async (_, first, routed) => {
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()

  followFocusedChat(router, storage, OTHER_SESSION, first)
  await router.load()

  expect(routedSession(router)).toBe(routed)
})

test("no focused chat leaves the session for Home", async () => {
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=files`] }))
  await router.load()

  followFocusedChat(router, storage, null, false)
  await router.load()

  expect(router.state.location.pathname).toBe("/")
  expect(router.state.location.search).toEqual({ panel: "files" })
})

test("the shown session stays put on a fleet page, and another one leaves it with the page kept in the history", async () => {
  const { history, router, resume } = await sessionThenFleet()
  const route = routerSessionRoute(router, storage)

  route.write(SESSION, true)
  expect(router.latestLocation.pathname).toBe("/nodes")

  route.write(OTHER_SESSION, true)
  await router.load()

  expect(routedSession(router)).toBe(OTHER_SESSION)
  expect(history.length).toBe(3)
  expect(resume).toHaveBeenCalledTimes(1)
})

test.each(["retarget", "tab"] as const)("a session loads behind the page in front of it, which gives way once the user opens the session with %s", async (placement) => {
  const history = createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] })
  const router = appRouter(history)
  await router.load()
  await router.navigate({ to: "/spaces/$space/memory", params: { space: RELEASE } })
  const store = storeOn(spacesHub(), { route: routerSessionRoute(router, storage) })

  store.getState().resume()
  expect(router.latestLocation.pathname).toBe(`/spaces/${RELEASE}/memory`)
  store.getState().open({ id: SESSION, cwd: null, title: null }, placement)
  await router.load()

  expect([router.latestLocation.pathname, history.length]).toEqual([`/sessions/${SESSION}`, 3])
})
