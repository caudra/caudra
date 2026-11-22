import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { SessionStatus } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { createAppStore, StoreContext } from "@/store"
import { useBranchSessions } from "./session-marks"
import type { BranchSessions } from "./sessions"

const MAIN: Worktree = { id: "main", root: "/repo", branch: "main", main: true, sessions: [] }
const WORKING: ListedSession = { id: "working", cwd: "/repo/src", title: null, name: "fix the build" }
const RESTING: ListedSession = { id: "resting", cwd: "/repo", title: null, name: "write the docs" }
const STATUS: SessionStatus = { session: WORKING.id, state: "working", holder: "server", subagents: [], more: 0 }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
})

function storeOf() {
  return createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

async function probed(store: ReturnType<typeof storeOf>) {
  const found: BranchSessions[] = []
  function Probe() {
    found.push(useBranchSessions(MAIN))
    return null
  }
  const root = createRoot(document.createElement("div"))
  mounted.push(root)
  await act(async () => root.render(<StoreContext.Provider value={store}><Probe /></StoreContext.Provider>))
  return found
}

const repo = (updatedAt: number) => ({ id: "repo", root: "/repo", name: "repo", worktrees: [{ ...MAIN, sessions: [{ id: WORKING.id, title: "", cwd: WORKING.cwd, updated_at: updatedAt }] }], sessions: [] })

test("a listing that moves no more than a session's time leaves the branch sessions as they were", async () => {
  const store = storeOf()
  store.setState({ projectTree: [repo(1)], known: { [WORKING.id]: WORKING }, statuses: { [WORKING.id]: STATUS } })
  const found = await probed(store)
  const drawn = found.length

  await act(async () => store.getState().hearProjects(SELF_NODE, [repo(2)]))

  expect(found.length).toBe(drawn)
})

test("a known session that is not at work changes, and the branch sessions stay as they were", async () => {
  const store = storeOf()
  store.setState({
    projectTree: [{ id: "repo", root: "/repo", name: "repo", worktrees: [MAIN], sessions: [] }],
    known: { [WORKING.id]: WORKING, [RESTING.id]: RESTING },
    statuses: { [WORKING.id]: STATUS },
  })
  const found = await probed(store)
  const drawn = found.length

  await act(async () => store.setState(state => ({ known: { ...state.known, [RESTING.id]: { ...RESTING, name: "write the docs again" } } })))

  expect(found.at(-1)!.branches.get("main")?.map(({ session }) => session.id)).toEqual([WORKING.id])
  expect(found.length).toBe(drawn)
})
