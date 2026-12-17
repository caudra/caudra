import { afterEach, expect, jest, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import {
  HUB_PATH,
  INVITATIONS_PATH,
  LINKING_UNAVAILABLE,
  linkCommand,
  NODES_PATH,
  NO_LINKING,
  nodePath,
  type Invitation,
  type LinkedNode,
  type NodePolicy,
} from "@/nodes/api"
import { connectionText, HUB, HUB_ID, HubOverview, LOCAL_PROCESSES_DETAIL, NODE_ID, NodeList, NodeOverview, NO_NODES, PAUSED, REVOKED, versionSkew } from "#web/nodes/nodes-panel"
import type { NodeProviderAccounts } from "@/provider-accounts/fleet"
import { PROVIDER } from "@/provider-accounts/fixture"
import { PROVIDER_ACCOUNT_LOW, MANAGEMENT_TEXT, NEEDS_ATTENTION } from "@/nodes/fleet"
import { ROUTE_PATHS, type Route } from "@/lib/route"
import { countdown } from "#web/lib/countdown"
import { PAIR_INTERFACE_KEY } from "@/lib/pair-interface"
import { EXPIRED, PairDialog, SHELL_HISTORY } from "#web/nodes/pair-dialog"
import { createAppStore, DEVICE_TOKEN, listedNodes, StoreContext, useApp, type AppStore } from "@/store"
import { Routed } from "#web/test/router"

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
const HUB_CARD = '[data-testid="hub-card"]'
const HUB_HOST = "gpu-01"
const HUB_NODE_ID = testNodeId("hub")
const INFO = { version: HUB_VERSION, pid: 1, started_at: "", ephemeral: false, host: HUB_HOST }
const RELAY_QUIC: Route = { path: "relay", transport: "quic", protocol: "h3", since: SEEN }
const LAN_TCP: Route = { path: "lan", transport: "tcp", protocol: "http/1.1", since: SEEN }
const LOCAL_UNIX: Route = { path: "local", transport: "unix", protocol: "http/1.1", since: SEEN }
const CLOSED_POLICY: NodePolicy = { revision: 0, paused: true, allow_new_sessions: false, roots: [], services: [], max_permission_mode: "ask" }

const REMOTE: LinkedNode = {
  id: testNodeId("remote"),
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
  id: testNodeId("local"),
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
const CONNECT_URL = "wss://device.example.test/link#v=1&id=a&secret=s&hub=h&via=connect"
const CONNECT_QR = { size: 21, path: "M2 2h3v1h-3z" }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
/** The clipboard the page has, which {@link keptClipboard} replaces for one test. */
const CLIPBOARD = Object.getOwnPropertyDescriptor(navigator, "clipboard")

afterEach(() => {
  if (CLIPBOARD) Object.defineProperty(navigator, "clipboard", CLIPBOARD)
  else Reflect.deleteProperty(navigator, "clipboard")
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
    if (path === HUB_PATH) {
      const body = JSON.parse(String(init!.body)) as { label: string | null }
      asked.push({ method: init!.method!, path, body })
      return Response.json({ ...INFO, name: body.label ?? HUB_HOST })
    }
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
    const removed = [...paired.keys()].find((id) => path === `${nodePath(id)}/remove`)
    if (removed !== undefined && method === "POST") {
      paired.delete(removed)
      return new Response(null, { status: NO_CONTENT })
    }
    const node = [...paired.values()].find((node) => path === nodePath(node.id))
    if (node === undefined) {
      return new Response("No node with this id is paired with this server", { status: NOT_FOUND })
    }
    if (method === "PATCH") {
      const change = JSON.parse(String(init!.body)) as Partial<Pick<LinkedNode, "label" | "scopes">>
      const changed = { ...node, ...change }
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
  store.setState({ connection: "online", info: { ...INFO, name: HUB_HOST } })
  return store
}

function mount(store: AppStore, element: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}><Routed>{element}</Routed></StoreContext.Provider>))
  return container
}

function cardOf(container: HTMLElement, node: LinkedNode): HTMLElement {
  return container.querySelector<HTMLElement>(`${NODE_CARD}[data-node-id="${node.id}"]`)!
}

async function click(element: Element | null) {
  await act(async () => (element as HTMLElement).click())
}

/** Opens the card's menu and lists the test ids of its actions. */
async function menuOf(card: HTMLElement): Promise<(string | undefined)[]> {
  const trigger = card.querySelector<HTMLElement>('[aria-label^="Actions for"]')!
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((item) => item.dataset.testid)
}

/** The node list, telling `opened` which machine each card opened. */
function mountList(store: AppStore, providerAccounts: NodeProviderAccounts[] | null = null, opened: NodeId[] = []): HTMLElement {
  return mount(store, <NodeList providerAccounts={providerAccounts} onOpen={(node) => opened.push(node)} />)
}

/** `id`'s overview as the store lists it now, as its page shows it. */
function LiveOverview({ id }: { id: NodeId }) {
  const node = useApp((state) => listedNodes(state).find((held) => held.id === id))
  return node ? <NodeOverview node={node} /> : null
}

function overviewOf(store: AppStore, node: LinkedNode): HTMLElement {
  mount(store, <LiveOverview id={node.id} />)
  return document.querySelector<HTMLElement>('[data-testid="node-details"]')!
}

test("each node's card sums it up, and its details show its processes and policies", async () => {
  const store = hubStore(fakeHub([REMOTE, LOCAL]).fetch)
  const container = mountList(store)

  await act(() => store.getState().refreshNodes())

  const remote = cardOf(container, REMOTE)
  expect([...container.querySelectorAll(NODE_CARD)]).toHaveLength(1)
  expect([...remote.querySelectorAll('[data-testid="version-skew"]')].map((badge) => badge.textContent)).toEqual([
    versionSkew({ app_version: OLDER_VERSION }, HUB_VERSION)!,
  ])
  expect(remote.querySelector('[data-testid="node-sessions"]')?.textContent).toBe("3 sessions, 1 offline · 2 processes")
  expect(remote.textContent).toContain(PAUSED)
  expect(remote.querySelector('[data-testid="node-instance"]')).toBeNull()

  const details = overviewOf(store, REMOTE)
  expect(details.querySelectorAll('[data-testid="node-instance"]')).toHaveLength(2)
  expect(details.querySelector('[data-testid="node-policy"]')?.textContent).toBe(
    "RootsNoneNew sessionsNot allowedPermission capaskServicesbrowser, workbench"
  )
})

test("a linked node's card shows each way its processes link, and each process its connection", async () => {
  const [tui, headless] = REMOTE.instances
  const node = { ...REMOTE, instances: [{ ...tui!, route: RELAY_QUIC }, { ...headless!, route: LAN_TCP }, { ...headless!, instance: "i-other", route: LAN_TCP }] }
  const store = hubStore(fakeHub([node]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  const card = cardOf(container, node)
  expect([...card.querySelectorAll('[data-testid="node-route"]')].map((pill) => pill.textContent)).toEqual(["Relay · QUIC", "LAN · TCP"])
  const details = overviewOf(store, node)
  expect([...details.querySelectorAll('[data-testid="instance-route"]')].map((pill) => pill.textContent)).toEqual(["Relay · QUIC", "LAN · TCP", "LAN · TCP"])
  expect(details.querySelector('[data-testid="node-connection"]')?.textContent).toBe(connectionText(RELAY_QUIC))
  expect(connectionText(RELAY_QUIC)).toStartWith("Relay · QUIC · HTTP/3, since ")
})

test("a route the page does not know leaves its node listed without one", async () => {
  const node = { ...REMOTE, instances: [{ ...REMOTE.instances[0]!, route: { ...RELAY_QUIC, path: "carrier pigeon" } as unknown as Route }] }
  const store = hubStore(fakeHub([node]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  expect(cardOf(container, node).querySelector('[data-testid="node-route"]')).toBeNull()
})

test("a paired node's menu offers its actions", async () => {
  const store = hubStore(fakeHub([REMOTE, LOCAL]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  expect(await menuOf(cardOf(container, REMOTE))).toEqual([undefined, "customize-machine", "copy-node-id", "rename-node", "remove-node", "revoke-node"])
})

/** What the page copies, through a clipboard that keeps it. */
function keptClipboard(): string[] {
  const copied: string[] = []
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => void copied.push(text) } })
  return copied
}

test("a node's menu and its overview copy its id", async () => {
  const copied = keptClipboard()
  const store = hubStore(fakeHub([REMOTE]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  await menuOf(cardOf(container, REMOTE))
  await click(document.querySelector('[data-testid="copy-node-id"]'))
  const details = overviewOf(store, REMOTE)
  await click(details.querySelector('[data-testid="node-id-copy"]'))

  expect(details.querySelector('[data-testid="node-id"]')?.textContent).toBe(REMOTE.id)
  expect(copied).toEqual([REMOTE.id, REMOTE.id])
  expect(details.querySelector('[data-testid="node-id-copy"]')?.getAttribute("aria-label")).toBe(`${NODE_ID} copied`)
})

test("the hub's menu and its overview copy the id the server names, never self", async () => {
  const copied = keptClipboard()
  const store = hubStore(fakeHub([]).fetch)
  store.setState({ info: { ...INFO, name: HUB_HOST, node_id: HUB_NODE_ID } })
  const container = mountList(store)

  expect(await menuOf(container.querySelector<HTMLElement>(HUB_CARD)!)).toEqual([undefined, "customize-machine", "copy-hub-id", "rename-hub"])
  await click(document.querySelector('[data-testid="copy-hub-id"]'))
  mount(store, <HubOverview />)
  const details = document.querySelector<HTMLElement>('[data-testid="hub-details"]')!
  await click(details.querySelector('[data-testid="hub-id-copy"]'))

  expect(details.querySelector('[data-testid="hub-id"]')?.textContent).toBe(HUB_NODE_ID)
  expect(copied).toEqual([HUB_NODE_ID, HUB_NODE_ID])
  expect(details.querySelector('[data-testid="hub-id-copy"]')?.getAttribute("aria-label")).toBe(`${HUB_ID} copied`)
})

test("a server without a link key shows no hub id to copy", () => {
  const store = hubStore(fakeHub([]).fetch)
  mount(store, <HubOverview />)

  expect(document.querySelector('[data-testid="hub-id"]')).toBeNull()
})

test("the processes of the hub's own machine fold into the hub's card, whose details list them", async () => {
  const local = { ...LOCAL, instances: [{ ...LOCAL.instances[0]!, route: LOCAL_UNIX }, { ...LOCAL.instances[0]!, instance: "i-second", pid: 4, route: LOCAL_UNIX }], sessions: { total: 3, offline: 1 } }
  const store = hubStore(fakeHub([local]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  const card = container.querySelector<HTMLElement>(HUB_CARD)!
  expect(container.querySelector(NODE_CARD)).toBeNull()
  expect(container.textContent).toContain(NO_NODES)
  expect(card.querySelector('[data-testid="hub-processes"]')?.textContent).toBe(" · 2 processes · 3 sessions, 1 offline")
  expect([...card.querySelectorAll('[data-testid="hub-route"]')].map((pill) => pill.textContent)).toEqual(["Unix socket"])
  expect(card.textContent).not.toContain(ROUTE_PATHS.local)
  expect(await menuOf(card)).toEqual([undefined, "customize-machine", "rename-hub"])
  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })))

  mount(store, <HubOverview />)
  const details = document.querySelector<HTMLElement>('[data-testid="hub-details"]')!
  expect(details.textContent).toContain(LOCAL_PROCESSES_DETAIL)
  expect(details.querySelectorAll('[data-testid="node-instance"]')).toHaveLength(2)
  expect(details.querySelector('[data-testid="node-grants"]')).toBeNull()
})

test.each([
  ["with nodes paired", fakeHub([REMOTE, LOCAL])],
  ["while it links nothing", fakeHub([REMOTE], REASON)],
])("the hub's own card comes first, named and marked as the hub, %s", async (_, hub) => {
  const store = hubStore(hub.fetch)
  const container = mountList(store)

  await act(() => store.getState().refreshNodes())

  const card = container.querySelector<HTMLElement>(HUB_CARD)!
  expect(container.querySelector<HTMLElement>("li")).toBe(card)
  expect(card.querySelector('[data-testid="hub-label"]')?.textContent).toBe(HUB_HOST)
  expect(card.querySelector('[data-testid="hub-chip"]')?.textContent).toBe(HUB)
  expect(card.textContent).not.toContain(ROUTE_PATHS.local)
})

test("renaming the hub saves the trimmed name, and its host name comes back on reset", async () => {
  const hub = fakeHub([])
  const store = hubStore(hub.fetch)
  const container = mountList(store)
  const card = () => container.querySelector<HTMLElement>(HUB_CARD)!
  const label = () => card().querySelector('[data-testid="hub-label"]')?.textContent

  expect(await menuOf(card())).toEqual([undefined, "customize-machine", "rename-hub"])
  await click(document.querySelector('[data-testid="rename-hub"]'))
  const input = card().querySelector("input")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, ` ${RENAMED} `)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => card().querySelector<HTMLFormElement>('[data-testid="rename-hub-form"]')!.requestSubmit())
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "PATCH", path: HUB_PATH, body: { label: RENAMED } })
  expect(label()).toBe(RENAMED)
  expect(card().textContent).toContain(HUB_HOST)
  expect(card().querySelector("form")).toBeNull()

  expect(await menuOf(card())).toEqual([undefined, "customize-machine", "rename-hub", "reset-hub-name"])
  await click(document.querySelector('[data-testid="reset-hub-name"]'))
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "PATCH", path: HUB_PATH, body: { label: null } })
  expect(label()).toBe(HUB_HOST)
})

test("a hub with no nodes says how to pair one", async () => {
  const store = hubStore(fakeHub([]).fetch)
  const container = mountList(store)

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
    held_by: { node: node.id, instance: instance.instance, kind: "tui", pid: instance.pid, tenure: 1 },
  }])) })
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())
  expect(container.querySelectorAll(NODE_CARD)).toHaveLength(1)
  const rows = [...overviewOf(store, node).querySelectorAll('[data-testid="node-instance"]')]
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
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  await menuOf(cardOf(container, REMOTE))
  await click(document.querySelector('[data-testid="rename-node"]'))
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

test("a paired node's details grant a scope as the whole set, in the hub's order", async () => {
  const hub = fakeHub([REMOTE, LOCAL])
  const store = hubStore(hub.fetch)
  await act(() => store.getState().refreshNodes())
  const checked = () => [...document.querySelectorAll<HTMLInputElement>('[data-testid="node-grants"] input:checked')].map((input) => input.dataset.scope)

  const details = overviewOf(store, REMOTE)
  const before = checked()
  await click(details.querySelector('input[data-scope="mail"]'))
  await act(async () => undefined)

  expect(before).toEqual(REMOTE.scopes)
  expect(hub.asked).toContainEqual({ method: "PATCH", path: nodePath(REMOTE.id), body: { scopes: ["sessions", "terminal", "mail"] } })
  expect(checked()).toEqual(["sessions", "terminal", "mail"])
})

test("revoking a node asks first, then lists it revoked without actions", async () => {
  const hub = fakeHub([REMOTE])
  const store = hubStore(hub.fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  await menuOf(cardOf(container, REMOTE))
  await click(document.querySelector('[data-testid="revoke-node"]'))
  expect(hub.asked.some((request) => request.method === "DELETE")).toBe(false)
  await click(document.querySelector('[data-testid="confirm-revoke-node"]'))
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "DELETE", path: nodePath(REMOTE.id) })
  expect(cardOf(container, REMOTE).textContent).toContain(REVOKED)
  expect(await menuOf(cardOf(container, REMOTE))).toEqual([undefined, "customize-machine", "copy-node-id"])
})

test("removing a node asks first, then lists it no more", async () => {
  const hub = fakeHub([REMOTE])
  const store = hubStore(hub.fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  await menuOf(cardOf(container, REMOTE))
  await click(document.querySelector('[data-testid="remove-node"]'))
  expect(hub.asked.some((request) => request.method === "POST")).toBe(false)
  await click(document.querySelector('[data-testid="confirm-remove-node"]'))
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "POST", path: `${nodePath(REMOTE.id)}/remove` })
  expect(container.querySelector(`[data-node-id="${REMOTE.id}"]`)).toBeNull()
  expect(container.textContent).toContain(NO_NODES)
})

test("a hub that links nothing shows its reason, which names the fix", async () => {
  const store = hubStore(fakeHub([REMOTE], REASON).fetch)
  const container = mountList(store)

  await act(() => store.getState().refreshNodes())

  const shown = container.querySelector('[data-testid="nodes-unavailable"]')
  expect(shown?.textContent).toBe(`${NO_LINKING}${REASON}`)
  expect(container.querySelector(NODE_CARD)).toBeNull()
})

test("a card opens its machine's pages, the hub's as self", async () => {
  const store = hubStore(fakeHub([REMOTE]).fetch)
  const opened: NodeId[] = []
  const container = mountList(store, null, opened)
  await act(() => store.getState().refreshNodes())

  await click(cardOf(container, REMOTE).querySelector('[data-testid="node-label"]')!.closest("button"))
  await click(container.querySelector(`${HUB_CARD} [data-testid="hub-label"]`)!.closest("button"))

  expect(opened).toEqual([REMOTE.id, SELF_NODE])
})

test.each([
  ["managed", { managed: true, no_manage: false }],
  ["operational", { managed: false, no_manage: false }],
  ["opted_out", { managed: false, no_manage: true }],
] as const)("a paired node's card says it is %s", async (state, flags) => {
  const node = { ...REMOTE, ...flags }
  const store = hubStore(fakeHub([node]).fetch)
  const container = mountList(store)
  await act(() => store.getState().refreshNodes())

  expect(cardOf(container, node).querySelector('[data-testid="node-management"]')?.textContent).toBe(MANAGEMENT_TEXT[state].label)
})

test("each machine's card sums up its own quotas, and one running low needs attention", async () => {
  const node = { ...REMOTE, instances: [{ ...REMOTE.instances[1]! }] }
  const store = hubStore(fakeHub([node]).fetch)
  const low: NodeProviderAccounts = { node: node.id, label: node.label, providerAccounts: { providers: [PROVIDER] }, readAt: SEEN, problem: null }
  const own: NodeProviderAccounts = { node: SELF_NODE, label: HUB_HOST, providerAccounts: { providers: [] }, readAt: SEEN, problem: null }
  const container = mountList(store, [own, low])
  await act(() => store.getState().refreshNodes())

  const card = cardOf(container, node)
  expect(card.querySelector('[data-testid="node-quota"]')?.textContent).toBe("1 provider account · lowest 12% left")
  expect(card.querySelector('[data-testid="node-attention"]')?.textContent).toBe(NEEDS_ATTENTION)
  expect(card.querySelector('[data-testid="node-attention"]')?.getAttribute("title")).toBe(PROVIDER_ACCOUNT_LOW)
  const hub = container.querySelector(HUB_CARD)!
  expect(hub.querySelector('[data-testid="node-quota"]')?.textContent).toBe("No provider accounts")
  expect(hub.querySelector('[data-testid="node-attention"]')).toBeNull()
})

test("renaming a node from its overview saves the trimmed label", async () => {
  const hub = fakeHub([REMOTE])
  const store = hubStore(hub.fetch)
  await act(() => store.getState().refreshNodes())
  const details = overviewOf(store, REMOTE)

  await click(details.querySelector('[data-testid="rename-node"]'))
  const input = details.querySelector("input")!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, ` ${RENAMED} `)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await act(async () => details.querySelector<HTMLFormElement>('[data-testid="rename-node-form"]')!.requestSubmit())
  await act(async () => undefined)

  expect(hub.asked).toContainEqual({ method: "PATCH", path: nodePath(REMOTE.id), body: { label: RENAMED } })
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
  expect(document.querySelector('[data-testid="copy-link-command"]')?.getAttribute("aria-label")).toBe("Command copied")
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
