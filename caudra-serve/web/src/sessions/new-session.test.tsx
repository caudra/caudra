import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { ModelCatalog } from "@/composer/catalog"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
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

const REMOTE: LinkedNode = {
  id: NODE,
  label: LABEL,
  kind: "remote",
  online: true,
  instances: [],
  sessions: { total: 0, offline: 0 },
  scopes: [],
  policy: {
    revision: 1,
    paused: false,
    allow_new_sessions: true,
    max_permission_mode: "auto",
    services: ["terminal"],
    roots: [ROOT],
  },
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}
const NO_SESSIONS_NODE: LinkedNode = {
  ...REMOTE,
  id: CLOSED,
  label: CLOSED_LABEL,
  policy: { ...REMOTE.policy!, allow_new_sessions: false },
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
})

function mountPicker(nodes: LinkedNode[] = [REMOTE, NO_SESSIONS_NODE]) {
  const store = createAppStore({
    fetch: (async () => Response.json([])) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const newSession = mock(async (_cwd: string, _model?: string, _node?: NodeId) => {
    store.setState({ activeSessionId: STARTED })
  })
  const refreshModels = mock(async (_node?: NodeId) => undefined)
  store.setState({
    nodeListing: { kind: "listed", nodes },
    projectTree: [],
    nodeProjects: { [NODE]: [] },
    modelCatalog: catalog(OWN_MODEL),
    nodeChats: { [NODE]: { connection: "open", ended: null, features: [], models: catalog(NODE_MODEL) } },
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
        <NewSession />
      </StoreContext.Provider>
    )
  )
  return { container, newSession, refreshModels }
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

  expect(refreshModels.mock.calls).toContainEqual([NODE])
  expect(options(container, "Model for new session").map((option) => option.value)).toEqual([NODE_MODEL])
  expect(newSession.mock.calls).toEqual([[ROOT, NODE_MODEL, NODE]])
})

test("without a linked machine the picker asks for no machine", () => {
  const { container } = mountPicker([])
  expect(container.querySelector('select[aria-label="Machine"]')).toBeNull()
})
