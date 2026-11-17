import { afterEach, expect, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ModelCatalog } from "@/composer/catalog"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { instanceKey } from "@/nodes/routing"
import type { Project, Worktree } from "@/projects/api"
import NewSession from "@/sessions/new-session"
import { createAppStore, NO_NEW_SESSIONS, StoreContext } from "@/store"

const NODE = nodeIdSchema.parse("r".repeat(43))
const CLOSED = nodeIdSchema.parse("c".repeat(43))
const LABEL = "build box"
const CLOSED_LABEL = "kiosk"
const ROOT = "/srv/build"
const STARTED = "s-on-node"
const SEEN = Date.UTC(2026, 9, 30, 12)
const OWN_MODEL = "own-model"
const NODE_MODEL = "node-model"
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

function catalog(id: string): ModelCatalog {
  return { defaultModel: id, models: [{ id, name: id, provider: "p", contextWindow: 1, efforts: [], fast: false }] }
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
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId, _instance?: string) => {
    store.setState({ activeSessionId: STARTED })
  })
  const refreshModels = mock(async (_node?: NodeId, _instance?: string) => undefined)
  store.setState({
    nodeListing: { kind: "listed", nodes },
    projectTree,
    nodeProjects: { [NODE]: [] },
    modelCatalog: catalog(OWN_MODEL),
    nodeChats: { [instanceKey(NODE, REMOTE.instances[0]!.instance)]: { connection: "open", ended: null, features: [], models: catalog(NODE_MODEL) } },
    newSession,
    refreshModels,
    refreshProjects: async () => undefined,
    refreshSessions: async () => undefined,
  })
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <NewSession place={place} />
      </StoreContext.Provider>
    )
  )
  return { container, store, newSession, refreshModels }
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

test("the machine comes first, and one that allows no new sessions is offered disabled with why", () => {
  const { container } = mountPicker()

  expect(container.querySelector("select")?.getAttribute("aria-label")).toBe("Machine")
  expect(options(container, "Machine").slice(1)).toEqual([
    { value: NODE, text: LABEL, disabled: false },
    { value: CLOSED, text: `${CLOSED_LABEL} · ${NO_NEW_SESSIONS}`, disabled: true },
  ])
})

test("a session on a linked machine starts in a root it shares, on a model from its own catalog", async () => {
  const { container, newSession, refreshModels } = mountPicker()

  choose(container, "Machine", NODE)
  await act(async () => (container.querySelector("form") as HTMLFormElement).requestSubmit())

  expect(refreshModels.mock.calls).toContainEqual([NODE, REMOTE.instances[0]!.instance])
  expect(options(container, "Model for new session").map((option) => option.value)).toEqual([NODE_MODEL])
  expect(newSession.mock.calls).toEqual([[ROOT, NODE_MODEL, NODE, REMOTE.instances[0]!.instance]])
})

test.each([
  ["listed already", [OTHER, APP]],
  ["listed late", null],
])("a new chat at a linked worktree outside its main checkout starts in that worktree, its projects %s", async (_, listed) => {
  const { container, store, newSession } = mountPicker([], { place: { cwd: LINKED.root }, projectTree: listed })
  if (listed === null) act(() => store.setState({ projectTree: [OTHER, APP] }))

  expect((container.querySelector('select[aria-label="Project"]') as HTMLSelectElement).value).toBe(APP.id)
  expect((container.querySelector('select[aria-label="Worktree"]') as HTMLSelectElement).value).toBe(LINKED.id)
  await act(async () => (container.querySelector("form") as HTMLFormElement).requestSubmit())
  expect(newSession.mock.calls).toEqual([[LINKED.root, OWN_MODEL, SELF_NODE, undefined]])
})

test("without a linked machine the picker asks for no machine", () => {
  const { container } = mountPicker([])
  expect(container.querySelector('select[aria-label="Machine"]')).toBeNull()
})

test("the selected instance supplies its own roots and receives the new session", async () => {
  const first = REMOTE.instances[0]!
  const second = { ...first, instance: "i-second", pid: 2, policy: { ...first.policy!, roots: [`${ROOT}/second`] } }
  const { container, newSession } = mountPicker([{ ...REMOTE, instances: [first, second] }])
  choose(container, "Machine", NODE)
  expect((container.querySelector('[data-testid="new-session"]') as HTMLButtonElement).disabled).toBe(true)
  choose(container, "Instance", second.instance)
  expect(options(container, "Project").map((option) => option.value)).toEqual(["", `root:${second.policy.roots[0]}`])
  await act(async () => (container.querySelector("form") as HTMLFormElement).requestSubmit())
  expect(newSession.mock.calls).toEqual([[second.policy.roots[0], undefined, NODE, second.instance]])
})
