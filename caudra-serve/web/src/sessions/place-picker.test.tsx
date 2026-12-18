import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { Project, Worktree } from "@/projects/api"
import PlacePicker from "#web/sessions/place-picker"
import type { SessionPlace } from "@/sessions/place"
import { createAppStore, NO_NEW_SESSIONS, StoreContext, type AppState } from "@/store"

const NODE = testNodeId("node")
const CLOSED = testNodeId("closed")
const LABEL = "build box"
const CLOSED_LABEL = "kiosk"
const HOST = "gpu-01"
const HUB = "Studio"
const ROOT = "/srv/build"
const SEEN = Date.UTC(2026, 9, 30, 12)
const MAIN: Worktree = { id: "app", root: "/work/app", branch: "main", main: true, sessions: [] }
const LINKED: Worktree = { id: "login", root: "/elsewhere/app-login", branch: "login", main: false, sessions: [] }
const APP: Project = { id: "app", root: MAIN.root, name: "app", worktrees: [MAIN, LINKED], sessions: [] }
const OTHER: Project = { id: "other", root: "/work/other", name: "other", worktrees: [{ ...MAIN, id: "other", root: "/work/other" }], sessions: [] }

const REMOTE: LinkedNode = {
  id: NODE,
  label: LABEL,
  kind: "remote",
  online: true,
  instances: [{ instance: "i-node", process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: SEEN, policy: {
    revision: 1,
    paused: false,
    allow_new_sessions: true,
    max_permission_mode: "auto",
    services: ["terminal"],
    roots: [ROOT],
  } }],
  sessions: { total: 0, offline: 0 },
  scopes: [],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}
const NO_SESSIONS_NODE: LinkedNode = {
  ...REMOTE,
  id: CLOSED,
  label: CLOSED_LABEL,
  instances: REMOTE.instances.map((row) => ({ ...row, policy: { ...row.policy!, allow_new_sessions: false } })),
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
  mock.restore()
})

function mountPicker(nodes: LinkedNode[] = [REMOTE, NO_SESSIONS_NODE], { place, projectTree = [] }: { place?: SessionPlace; projectTree?: Project[] | null } = {}) {
  spyOn(globalThis, "fetch").mockImplementation((() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch)
  const store = createAppStore({
    fetch: (async () => Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const pick = mock((_place: SessionPlace) => undefined)
  store.setState({
    nodeListing: { kind: "listed", nodes },
    info: { version: "0.3.0", pid: 1, started_at: "", ephemeral: false, host: HOST, name: HUB },
    projectTree,
    nodeProjects: { [NODE]: [] },
    refreshProjects: async () => undefined,
  })
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <PlacePicker place={place} pick={pick} />
      </StoreContext.Provider>
    )
  )
  return { container, store, pick }
}

test("places are grouped by machine, with an explanation instead of browsing on a closed machine", () => {
  const { container } = mountPicker()
  const groups = [...container.querySelectorAll("section")]
  expect(groups.map(group => group.getAttribute("aria-label"))).toEqual([HUB, LABEL, CLOSED_LABEL])
  expect(groups[2].textContent).toContain(NO_NEW_SESSIONS)
  expect(groups[2].querySelector("button:not(:disabled)")).toBeNull()
})

test("searching for a branch and pressing Enter chooses the matching checkout", () => {
  const { container, pick } = mountPicker([], { projectTree: [OTHER, APP] })
  const search = container.querySelector("input")!
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, LINKED.branch)
    search.dispatchEvent(new Event("input", { bubbles: true }))
  })
  act(() => { search.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })) })
  expect(pick.mock.calls).toEqual([[{ node: SELF_NODE, cwd: LINKED.root }]])
})

test.each([
  ["listed already", [OTHER, APP]],
  ["listed late", null],
])("a place in a linked worktree outside its main checkout picks that worktree, its projects %s", async (_, listed) => {
  const { container, store, pick } = mountPicker([], { place: { node: SELF_NODE, cwd: LINKED.root }, projectTree: listed })
  if (listed === null) act(() => store.setState({ projectTree: [OTHER, APP] }))
  const selected = container.querySelector<HTMLButtonElement>('[aria-current="true"]')!
  expect(selected.dataset.cwd).toBe(LINKED.root)
  act(() => selected.click())
  expect(pick.mock.calls).toEqual([[{ node: SELF_NODE, cwd: LINKED.root }]])
})

test("without a linked machine the picker asks for no machine", () => {
  const { container } = mountPicker([])
  expect(container.querySelector('select[aria-label="Machine"]')).toBeNull()
})

test("browsing a folder adds it on the chosen machine without changing layouts", async () => {
  const { container, store, pick } = mountPicker()
  const addProject = mock<AppState["addProject"]>(async () => true)
  store.setState({ addProject, listFolders: async () => ({ path: ROOT, home: ROOT, roots: null, truncated: false, parent: null, folders: [], repository: false }) })
  await act(async () => [...container.querySelectorAll<HTMLButtonElement>(`[data-node="${NODE}"] button`)].find(button => button.textContent === "Browse folders…")!.click())
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="folder-pick"]')!.click())
  expect(addProject.mock.calls).toEqual([[ROOT, NODE, { git: false, keepLayout: true }]])
  expect(pick.mock.calls).toEqual([[{ node: NODE, cwd: ROOT }]])
})

test("a machine of several processes offers the roots of each that starts sessions, and asks for no process", async () => {
  const first = REMOTE.instances[0]!
  const second = { ...first, instance: "i-second", pid: 2, policy: { ...first.policy!, roots: [`${ROOT}/second`] } }
  const { container, pick } = mountPicker([{ ...REMOTE, instances: [first, second] }])
  const roots = [...container.querySelectorAll<HTMLButtonElement>(`[data-node="${NODE}"] [data-cwd]`)]
  expect(roots.map(button => button.dataset.cwd)).toEqual([ROOT, `${ROOT}/second`])
  act(() => roots[0].click())
  expect(pick.mock.calls).toEqual([[{ node: NODE, cwd: ROOT }]])
})
