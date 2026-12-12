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

function mountPicker(nodes: LinkedNode[] = [REMOTE, NO_SESSIONS_NODE], { place, projectTree = [] }: { place?: { cwd: string }; projectTree?: Project[] | null } = {}) {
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

function choose(container: HTMLElement, label: string, value: string) {
  const select = container.querySelector(`select[aria-label="${label}"]`) as HTMLSelectElement
  const setValue = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!
  act(() => {
    setValue.call(select, value)
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })
}

function options(container: HTMLElement, label: string) {
  return [...container.querySelectorAll(`select[aria-label="${label}"] option`)].map((option) => ({
    value: (option as HTMLOptionElement).value,
    text: option.textContent,
    disabled: (option as HTMLOptionElement).disabled,
  }))
}

test("the machine comes first, the hub by its name, and one that allows no new sessions is offered disabled with why", () => {
  const { container } = mountPicker()

  expect(container.querySelector("select")?.getAttribute("aria-label")).toBe("Machine")
  expect(options(container, "Machine")).toEqual([
    { value: SELF_NODE, text: HUB, disabled: false },
    { value: NODE, text: LABEL, disabled: false },
    { value: CLOSED, text: `${CLOSED_LABEL} · ${NO_NEW_SESSIONS}`, disabled: true },
  ])
})

test("a linked machine offers a root it shares", async () => {
  const { container, pick } = mountPicker()

  choose(container, "Machine", NODE)
  await act(async () => (container.querySelector("form") as HTMLFormElement).requestSubmit())

  expect(pick.mock.calls).toEqual([[{ node: NODE, cwd: ROOT }]])
})

test.each([
  ["listed already", [OTHER, APP]],
  ["listed late", null],
])("a place in a linked worktree outside its main checkout picks that worktree, its projects %s", async (_, listed) => {
  const { container, store, pick } = mountPicker([], { place: { cwd: LINKED.root }, projectTree: listed })
  if (listed === null) act(() => store.setState({ projectTree: [OTHER, APP] }))

  expect((container.querySelector('select[aria-label="Project"]') as HTMLSelectElement).value).toBe(APP.id)
  expect((container.querySelector('select[aria-label="Worktree"]') as HTMLSelectElement).value).toBe(LINKED.id)
  await act(async () => (container.querySelector("form") as HTMLFormElement).requestSubmit())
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
  choose(container, "Machine", NODE)
  await act(async () => [...container.querySelectorAll("button")].find(button => button.textContent === "Browse folders…")!.click())
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="folder-pick"]')!.click())
  expect(addProject.mock.calls).toEqual([[ROOT, NODE, { git: false, keepLayout: true }]])
  expect(pick.mock.calls).toEqual([[{ node: NODE, cwd: ROOT }]])
})

test("a machine of several processes offers the roots of each that starts sessions, and asks for no process", async () => {
  const first = REMOTE.instances[0]!
  const second = { ...first, instance: "i-second", pid: 2, policy: { ...first.policy!, roots: [`${ROOT}/second`] } }
  const { container, pick } = mountPicker([{ ...REMOTE, instances: [first, second] }])
  choose(container, "Machine", NODE)
  expect(container.querySelector('select[aria-label="Instance"]')).toBeNull()
  expect(options(container, "Project").map((option) => option.value)).toEqual(["", `root:${ROOT}`, `root:${ROOT}/second`])
  await act(async () => (container.querySelector("form") as HTMLFormElement).requestSubmit())
  expect(pick.mock.calls).toEqual([[{ node: NODE, cwd: ROOT }]])
})
