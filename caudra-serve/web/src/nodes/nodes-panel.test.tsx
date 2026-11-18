import { afterEach, expect, jest, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { nodeIdSchema } from "@/lib/node"
import {
  INVITATIONS_PATH,
  LINKING_UNAVAILABLE,
  linkCommand,
  NODES_PATH,
  nodePath,
  TUI_GRANT,
  type Invitation,
  type LinkedNode,
  type NodePolicy,
} from "@/nodes/api"
import { NodeList, NO_NODES, PAUSED, THIS_MACHINE, TUI_ACCESS, UNAVAILABLE, versionSkew } from "#web/nodes/nodes-panel"
import { countdown } from "#web/lib/countdown"
import { PAIR_INTERFACE_KEY } from "@/lib/pair-interface"
import { EXPIRED, PairDialog, SHELL_HISTORY } from "#web/nodes/pair-dialog"
import { createAppStore, DEVICE_TOKEN, StoreContext, type AppStore } from "@/store"

const HUB_VERSION = "0.2.0"
const OLDER_VERSION = "0.1.9"
const LABEL = "build box"
const RENAMED = "render farm"
const REASON = "The server could not open link/node-key.json: permission denied. Fix its mode, then restart the server."
const SEEN = Date.UTC(2026, 9, 30, 12)
const LIFETIME_MS = 5 * 60 * 1000
const SECOND_MS = 1000
const NO_CONTENT = 204
const NOT_FOUND = 404
const NODE_CARD = '[data-testid="node-card"]'
const CLOSED_POLICY: NodePolicy = { revision: 0, paused: true, allow_new_sessions: false, roots: [], services: [], max_permission_mode: "ask" }

const REMOTE: LinkedNode = {
  id: nodeIdSchema.parse("r".repeat(43)),
  label: LABEL,
  kind: "remote",
  online: true,
  instances: [
    { instance: "i-tui", process_kind: "tui", pid: 1, app_version: OLDER_VERSION, linked_at: SEEN, policy: {
    revision: 2,
    paused: true,
    allow_new_sessions: false,
    max_permission_mode: "ask",
    services: ["browser", "workbench"],
    roots: [],
    } },
    { instance: "i-headless", process_kind: "headless", pid: 2, app_version: HUB_VERSION, linked_at: SEEN, policy: CLOSED_POLICY },
  ],
  sessions: { total: 3, offline: 1 },
  scopes: ["sessions", "terminal"],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}
const LOCAL: LinkedNode = {
  ...REMOTE,
  id: nodeIdSchema.parse("l".repeat(43)),
  label: "laptop",
  kind: "local",
  instances: [{ instance: "i-local", process_kind: "tui", pid: 3, app_version: HUB_VERSION, linked_at: SEEN, policy: CLOSED_POLICY }],
  sessions: { total: 1, offline: 0 },
  created_at: null,
  last_seen: null,
}
const INVITATION_URLS = ["http://192.0.2.7:4610#v=1&id=a&secret=s&hub=h", "http://[2001:db8::7]:4610#v=1&id=a&secret=s&hub=h"]
const QR_PATHS = ["M0 0h7v1h-7z", "M1 1h5v1h-5z"]
const INTERFACES = [
  { interface: "eth0", address: "192.0.2.7:4610" },
  { interface: "eth0", address: "[2001:db8::7]:4610" },
]
const LINK_COMMAND = '[data-testid="link-command"]'
const CONNECT_URL = "wss://device.example.test/api/link#v=1&id=a&secret=s&hub=h&via=connect"
const CONNECT_QR = { size: 21, path: "M2 2h3v1h-3z" }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  localStorage.clear()
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
})

/** A hub that pairs `nodes`, mints invitations that live five minutes, and
 * records what each request asked; with `unavailable` it links nothing. */
function fakeHub(nodes: LinkedNode[], unavailable: string | null = null, connect = false) {
  const paired = new Map(nodes.map((node) => [node.id, node]))
  const asked: { method: string; path: string; body?: unknown }[] = []
  const fetch = async (path: string, init?: RequestInit) => {
    if (!path.startsWith(NODES_PATH)) {
      return new Promise<Response>(() => undefined)
    }
    const method = init?.method ?? "GET"
    asked.push({ method, path, ...(init?.body ? { body: JSON.parse(String(init.body)) } : {}) })
    if (unavailable !== null) {
      return new Response(unavailable, { status: LINKING_UNAVAILABLE })
    }
    if (path === NODES_PATH) {
      return Response.json([...paired.values()])
    }
    if (path === INVITATIONS_PATH && method === "POST") {
      const invitation: Invitation = {
        urls: connect ? [...INVITATION_URLS, CONNECT_URL] : INVITATION_URLS,
        interfaces: INTERFACES,
        qr_codes: [...QR_PATHS.map((path) => ({ size: 21, path })), ...(connect ? [CONNECT_QR] : [])],
        expires_at: Date.now() + LIFETIME_MS,
      }
      return Response.json(invitation)
    }
    const node = [...paired.values()].find((node) => path === nodePath(node.id))
    if (node === undefined) {
      return new Response("No node with this id is paired with this server", { status: NOT_FOUND })
    }
    if (method === "PATCH") {
      const change = JSON.parse(String(init!.body)) as { label?: string; tui?: boolean }
      const others = node.scopes.filter((scope) => scope !== TUI_GRANT)
      const scopes = change.tui === undefined ? node.scopes : change.tui ? [...others, TUI_GRANT] : others
      const changed = { ...node, label: change.label ?? node.label, scopes }
      paired.set(node.id, changed)
      return Response.json(changed)
    }
    paired.set(node.id, { ...node, online: false, instances: [], revoked_at: SEEN })
    return new Response(null, { status: NO_CONTENT })
  }
  return { fetch, asked }
}

function hubStore(fetch: (path: string, init?: RequestInit) => Promise<Response>): AppStore {
  const stored = new Map([[DEVICE_TOKEN, "token"]])
  const store = createAppStore({
    fetch,
    storage: {
      getItem: (key) => stored.get(key) ?? null,
      setItem: (key, value) => void stored.set(key, value),
      removeItem: (key) => void stored.delete(key),
    },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online", info: { version: HUB_VERSION, pid: 1, started_at: "", ephemeral: false } })
  return store
}

function mount(store: AppStore, element: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}>{element}</StoreContext.Provider>))
  return container
}

function cardOf(container: HTMLElement, node: LinkedNode): HTMLElement {
  return container.querySelector<HTMLElement>(`${NODE_CARD}[data-node-id="${node.id}"]`)!
}

async function click(element: Element | null) {
  await act(async () => (element as HTMLElement).click())
}

test("each node's card shows its processes, version skew, sessions and policy", async () => {
  const store = hubStore(fakeHub([REMOTE, LOCAL]).fetch)
  const container = mount(store, <NodeList />)

  await act(() => store.getState().refreshNodes())

  const remote = cardOf(container, REMOTE)
  const local = cardOf(container, LOCAL)
  expect([...container.querySelectorAll(NODE_CARD)]).toHaveLength(2)
  expect(remote.querySelectorAll('[data-testid="node-instance"]')).toHaveLength(2)
  expect([...remote.querySelectorAll('[data-testid="version-skew"]')].map((badge) => badge.textContent)).toEqual([
    versionSkew({ app_version: OLDER_VERSION }, HUB_VERSION)!,
  ])
  expect(remote.querySelector('[data-testid="node-sessions"]')?.textContent).toContain("3 sessions, 1 offline")
  expect(remote.querySelector('[data-testid="node-policy"]')?.textContent).toBe(
    "RootsNoneNew sessionsNot allowedPermission capaskServicesbrowser, workbench"
  )
  expect(remote.textContent).toContain(PAUSED)
  expect(local.textContent).toContain(THIS_MACHINE)
  expect(local.querySelector('[data-testid="version-skew"]')).toBeNull()
  expect(local.querySelector('[data-testid="rename-node"]')).toBeNull()
  expect(remote.querySelector('[data-testid="rename-node"]')).not.toBeNull()
})

test("a hub with no nodes says how to pair one", async () => {
  const store = hubStore(fakeHub([]).fetch)
  const container = mount(store, <NodeList />)

  await act(() => store.getState().refreshNodes())

  expect(container.textContent).toContain(NO_NODES)
})

test("two TUIs share one machine card but keep their own policies and tab counts", async () => {
  const first = { ...REMOTE.instances[0]!, policy: { ...REMOTE.instances[0]!.policy!, roots: ["/work/first"] } }
  const second = { ...first, instance: "i-second-tui", pid: 2, policy: { ...first.policy, paused: false, allow_new_sessions: true, roots: ["/work/second"] } }
  const node = { ...REMOTE, instances: [first, second] }
  const store = hubStore(fakeHub([node]).fetch)
  store.setState({ statuses: Object.fromEntries([first, second].map((instance) => [instance.instance, {
    session: instance.instance, node: node.id, state: "idle", subagents: [], more: 0, holder: "terminal",
    held_by: { node: node.id, instance: instance.instance, kind: "tui", pid: instance.pid },
  }])) })
  const container = mount(store, <NodeList />)
  await act(() => store.getState().refreshNodes())
  expect(container.querySelectorAll(NODE_CARD)).toHaveLength(1)
  const rows = [...container.querySelectorAll('[data-testid="node-instance"]')]
  expect(rows).toHaveLength(2)
  expect(rows[0]!.textContent).toContain("PID 1")
  expect(rows[0]!.textContent).toContain("1 session")
  expect(rows[0]!.textContent).toContain(first.policy.roots[0]!)
  expect(rows[0]!.textContent).toContain(PAUSED)
  expect(rows[1]!.textContent).toContain("PID 2")
  expect(rows[1]!.textContent).toContain(second.policy.roots[0]!)
  expect(rows[1]!.textContent).not.toContain(PAUSED)
})

test("renaming a node saves the trimmed label and lists it", async () => {
  const hub = fakeHub([REMOTE])
  const store = hubStore(hub.fetch)
  const container = mount(store, <NodeList />)
  await act(() => store.getState().refreshNodes())

  await click(cardOf(container, REMOTE).querySelector('[data-testid="rename-node"]'))
  const input = cardOf(container, REMOTE).querySelector("input")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, ` ${RENAMED} `)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => {
    cardOf(container, REMOTE).querySelector("form")!.requestSubmit()
  })
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "PATCH", path: nodePath(REMOTE.id), body: { label: RENAMED } })
  expect(cardOf(container, REMOTE).querySelector('[data-testid="node-label"]')?.textContent).toBe(RENAMED)
  expect(cardOf(container, REMOTE).querySelector("form")).toBeNull()
})

test("a paired node's TUI access starts off, and the toggle grants it and takes it away", async () => {
  const hub = fakeHub([REMOTE, LOCAL])
  const store = hubStore(hub.fetch)
  const container = mount(store, <NodeList />)
  await act(() => store.getState().refreshNodes())
  const toggle = () => cardOf(container, REMOTE).querySelector<HTMLInputElement>('[data-testid="node-tui-grant"]')!

  expect(toggle().checked).toBe(false)
  expect(cardOf(container, REMOTE).textContent).toContain(TUI_ACCESS)
  expect(cardOf(container, LOCAL).querySelector('[data-testid="node-tui-grant"]')).toBeNull()
  await click(toggle())
  await act(async () => undefined)
  const granted = toggle().checked
  await click(toggle())
  await act(async () => undefined)

  expect(hub.asked.filter((request) => request.method === "PATCH")).toEqual([
    { method: "PATCH", path: nodePath(REMOTE.id), body: { tui: true } },
    { method: "PATCH", path: nodePath(REMOTE.id), body: { tui: false } },
  ])
  expect(granted).toBe(true)
  expect(toggle().checked).toBe(false)
})

test("revoking a node asks first, then lists it revoked without actions", async () => {
  const hub = fakeHub([REMOTE])
  const store = hubStore(hub.fetch)
  const container = mount(store, <NodeList />)
  await act(() => store.getState().refreshNodes())

  await click(cardOf(container, REMOTE).querySelector('[data-testid="revoke-node"]'))
  expect(hub.asked.some((request) => request.method === "DELETE")).toBe(false)
  await click(document.querySelector('[data-testid="confirm-revoke-node"]'))
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "DELETE", path: nodePath(REMOTE.id) })
  expect(cardOf(container, REMOTE).textContent).toContain("Revoked")
  expect(cardOf(container, REMOTE).querySelector('[data-testid="revoke-node"]')).toBeNull()
})

test("a hub that links nothing shows its reason, which names the fix", async () => {
  const store = hubStore(fakeHub([REMOTE], REASON).fetch)
  const container = mount(store, <NodeList />)

  await act(() => store.getState().refreshNodes())

  const shown = container.querySelector('[data-testid="nodes-unavailable"]')
  expect(shown?.textContent).toBe(`${UNAVAILABLE}${REASON}`)
  expect(container.querySelector(NODE_CARD)).toBeNull()
})

test.each([
  [LIFETIME_MS, "5:00"],
  [LIFETIME_MS - 1, "5:00"],
  [61 * SECOND_MS, "1:01"],
  [9 * SECOND_MS, "0:09"],
  [-SECOND_MS, "0:00"],
])("%d ms left reads %s", (remaining, shown) => {
  expect(countdown(remaining)).toBe(shown)
})

function shownCommand() {
  return {
    command: document.querySelector(`${LINK_COMMAND} code`)?.textContent,
    qr: document.querySelector(`${LINK_COMMAND} [data-testid="qr-code"] path`)?.getAttribute("d"),
  }
}

async function openPairDialog() {
  await click(document.querySelector('[data-testid="pair-node"]'))
  await act(async () => undefined)
}

test("the pair dialog shows the likeliest interface's command and code, and counts down to its expiry", async () => {
  jest.useFakeTimers()
  const copied: string[] = []
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: async (text: string) => void copied.push(text) },
  })
  const hub = fakeHub([])
  const store = hubStore(hub.fetch)
  mount(store, <PairDialog />)

  await openPairDialog()
  await click(document.querySelector('[data-testid="copy-link-command"]'))

  expect([...document.querySelectorAll('[data-testid="pair-interface"] option')].map((option) => option.textContent)).toEqual([
    "eth0 · 192.0.2.7",
    "eth0 · 2001:db8::7",
  ])
  expect(document.querySelectorAll(LINK_COMMAND)).toHaveLength(1)
  expect(shownCommand()).toEqual({ command: linkCommand(INVITATION_URLS[0]!), qr: QR_PATHS[0] })
  expect(copied).toEqual([linkCommand(INVITATION_URLS[0]!)])
  expect(document.querySelector('[data-testid="copy-link-command"]')?.textContent).toBe("Copied")
  expect(document.querySelector('[data-testid="invitation-expiry"]')?.textContent).toBe("Expires in 5:00")
  expect(document.body.textContent).toContain(SHELL_HISTORY)

  await act(async () => jest.advanceTimersByTime(LIFETIME_MS - 10 * SECOND_MS))
  expect(document.querySelector('[data-testid="invitation-expiry"]')?.textContent).toBe("Expires in 0:10")

  await act(async () => jest.advanceTimersByTime(10 * SECOND_MS))
  expect(document.querySelector('[data-testid="invitation-expired"]')?.textContent).toBe(EXPIRED)
  expect(document.querySelector(LINK_COMMAND)).toBeNull()

  await click(document.querySelector('[data-testid="mint-again"]'))
  await act(async () => undefined)
  expect(hub.asked.filter((request) => request.path === INVITATIONS_PATH)).toHaveLength(2)
  expect(document.querySelectorAll(LINK_COMMAND)).toHaveLength(1)
})

test("picking another interface in the pair dialog swaps the command and code, and remembers the pick", async () => {
  const store = hubStore(fakeHub([]).fetch)
  mount(store, <PairDialog />)
  await openPairDialog()

  const select = document.querySelector('[data-testid="pair-interface"]') as HTMLSelectElement
  const setValue = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!
  act(() => {
    setValue.call(select, "1")
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })

  expect(shownCommand()).toEqual({ command: linkCommand(INVITATION_URLS[1]!), qr: QR_PATHS[1] })
  expect(JSON.parse(localStorage.getItem(PAIR_INTERFACE_KEY)!)).toEqual(INTERFACES[1])
})

test("the pair dialog shows why the hub refused to mint", async () => {
  const store = hubStore(fakeHub([], REASON).fetch)
  mount(store, <PairDialog />)

  await openPairDialog()

  expect(document.querySelector('[data-testid="pair-error"]')?.textContent).toBe(REASON)
})

test("a connect URL without an interface entry becomes the first choice with its own QR", async () => {
  const store = hubStore(fakeHub([], null, true).fetch)
  mount(store, <PairDialog />)
  await openPairDialog()
  expect(document.querySelector('[data-testid="pair-interface"] option')?.textContent).toBe("caudra connect · device.example.test")
  expect(shownCommand()).toEqual({ command: linkCommand(CONNECT_URL), qr: CONNECT_QR.path })

  const select = document.querySelector('[data-testid="pair-interface"]') as HTMLSelectElement
  const setValue = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!
  act(() => {
    setValue.call(select, "1")
    select.dispatchEvent(new Event("change", { bubbles: true }))
  })
  expect(shownCommand()).toEqual({ command: linkCommand(INVITATION_URLS[0]!), qr: QR_PATHS[0] })
  expect(JSON.parse(localStorage.getItem(PAIR_INTERFACE_KEY)!)).toEqual(INTERFACES[0])
})
