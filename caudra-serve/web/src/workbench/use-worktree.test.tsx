import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { emptySession } from "@/chat/reducer"
import { nodePrefix, SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import type { workbenchClient } from "@/workbench/client"
import golden from "./fixtures/golden.json"
import { useWorkbenchClient, useWorktree } from "./use-worktree"

const WORKTREE = "w1"
const INSTANCE = "i1"
const NODE = testNodeId("node")
const SESSION = "ses_01m7xcgkxdexaadrxdjna40jna"
const MAIN = "/work/app"
const LINKED = "/work/app.worktrees/login"
const APP: Project = {
  id: "app",
  root: MAIN,
  name: "app",
  worktrees: [
    { id: "main", root: MAIN, branch: "main", main: true, sessions: [] },
    { id: "login", root: LINKED, branch: "login", main: false, sessions: [] },
  ],
  sessions: [],
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  mock.restore()
})

function storeWith(kind: LinkedNode["kind"]): AppStore {
  const store = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes: [{ id: NODE, kind } as LinkedNode] } })
  return store
}

async function clientOf(kind: LinkedNode["kind"]) {
  const store = storeWith(kind)
  const shown: { current: ReturnType<typeof workbenchClient> | null } = { current: null }
  function Probe() {
    shown.current = useWorkbenchClient(WORKTREE, NODE, INSTANCE)
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><Probe /></StoreContext.Provider>))
  return shown.current!
}

test.each([
  ["local", [`${nodePrefix(NODE)}/worktrees/${WORKTREE}/git/graph`, `${nodePrefix()}/worktrees/${WORKTREE}/git/origins`]],
  ["remote", [`${nodePrefix(NODE)}/worktrees/${WORKTREE}/git/graph`]],
] as const)("a graph read through a terminal of a %s node asks the hub for its sessions only on the hub's machine", async (kind, asked) => {
  const page = { ...golden.graph, origins: {} }
  const fetched = spyOn(globalThis, "fetch").mockImplementation((async (url: string) =>
    Response.json(url.includes("git/origins") ? golden.origins : page)) as typeof fetch)
  const client = await clientOf(kind)

  const origins = (await client.graph()).origins
  expect(fetched.mock.calls.map(([url]) => String(url).split("?")[0])).toEqual([...asked])
  expect(origins).toEqual(kind === "local" ? golden.origins.origins : {})
})

type Shown = Pick<Worktree, "id" | "node" | "instance"> | null

test.each<[string, LinkedNode["kind"], boolean, Shown]>([
  ["a terminal of this machine that listed none browses the server's", "local", false, { id: "login", node: undefined, instance: undefined }],
  ["a terminal of this machine browses the one it listed", "local", true, { id: "login", node: NODE, instance: INSTANCE }],
  ["a linked machine that listed none waits for its list", "remote", false, null],
])("the worktree of a session held by %s", async (_, kind, listed, expected) => {
  const store = storeWith(kind)
  store.getState().hearProjects(SELF_NODE, [APP])
  if (listed) store.getState().hearProjects(NODE, [{ ...APP, instance: INSTANCE }])
  store.setState({ sessions: { [SESSION]: { ...emptySession(SESSION, LINKED, NODE), instance: INSTANCE } } })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()
  const shown: { current: Worktree | null } = { current: null }
  function Probe() {
    shown.current = useWorktree()
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><Probe /></StoreContext.Provider>
    </RouterContextProvider>
  ))

  const found: Shown = shown.current && { id: shown.current.id, node: shown.current.node, instance: shown.current.instance }
  expect(found).toEqual(expected)
})

test("a listing that moves no more than its sessions' titles and times keeps the session's worktree as it was", async () => {
  const store = storeWith("local")
  const listing = (title: string, updatedAt: number, branch = "login"): Project => ({
    ...APP,
    worktrees: [APP.worktrees![0]!, { ...APP.worktrees![1]!, branch, sessions: [{ id: SESSION, title, cwd: LINKED, updated_at: updatedAt }] }],
  })
  store.getState().hearProjects(SELF_NODE, [listing("Fix the login", 1)])
  store.setState({ sessions: { [SESSION]: emptySession(SESSION, LINKED) } })
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()
  const shown: { current: Worktree | null } = { current: null }
  function Probe() {
    shown.current = useWorktree()
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><Probe /></StoreContext.Provider>
    </RouterContextProvider>
  ))
  const before = shown.current

  await act(async () => store.getState().hearProjects(SELF_NODE, [listing("Fixed the login", 2)]))
  expect(shown.current).toBe(before)

  await act(async () => store.getState().hearProjects(SELF_NODE, [listing("Fixed the login", 2, "signin")]))
  expect(shown.current?.branch).toBe("signin")
})
