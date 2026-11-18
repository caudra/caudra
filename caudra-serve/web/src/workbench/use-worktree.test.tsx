import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { nodeIdSchema, nodePrefix } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, StoreContext } from "@/store"
import type { workbenchClient } from "@/workbench/client"
import golden from "./fixtures/golden.json"
import { useWorkbenchClient } from "./use-worktree"

const WORKTREE = "w1"
const INSTANCE = "i1"
const NODE = nodeIdSchema.parse("n".repeat(43))

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  mock.restore()
})

async function clientOf(kind: LinkedNode["kind"]) {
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
