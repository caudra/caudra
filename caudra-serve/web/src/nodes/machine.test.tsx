import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { SELF_NODE, shortNodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { sessionOn, targetKey } from "@/nodes/routing"
import { MachineChip, MachineName, REACH_TEXT } from "#web/nodes/machine"
import { createAppStore, machineOf, machineReachable, StoreContext, type AppStore, type Reach } from "@/store"

const SESSION = "s1"
const LABEL = "build box"
const NODE = testNodeId("node")
const SHORT_LABEL = shortNodeId(NODE)
const HUB = "Studio"

const LISTED: LinkedNode = {
  id: NODE,
  label: LABEL,
  kind: "remote",
  online: true,
  instances: [],
  sessions: { total: 1, offline: 0 },
  scopes: ["sessions"],
  created_at: null,
  last_seen: null,
  revoked_at: null,
}

const BLOCKED = { spaces: { confirmed: null, blocked: `Update Caudra on ${LABEL}.` } }

interface Seen {
  ended?: "refused" | "version"
  connection?: "open" | "reconnecting" | "idle"
  offline?: boolean
  listed?: Partial<LinkedNode> | null
}

function store({ ended, connection = "open", offline = false, listed = {} }: Seen = {}): AppStore {
  const app = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  app.setState({
    nodeChats: { [targetKey(sessionOn(NODE, SESSION))]: { connection, ended: ended ?? null, features: [], models: null } },
    nodeListing: { kind: "listed", nodes: listed === null ? [] : [{ ...LISTED, ...listed }] },
    statuses: {
      [SESSION]: { session: SESSION, node: NODE, state: "working", subagents: [], more: 0, holder: "server", offline },
    },
  })
  app.getInitialState = app.getState
  return app
}

function reach(app: AppStore): Reach | undefined {
  return machineOf(app.getState(), NODE, SESSION)?.reach
}

test.each([
  ["a node the hub revoked", { ended: "refused", listed: { revoked_at: 1 } }, "revoked"],
  ["a link the hub refused", { ended: "refused", offline: true }, "refused"],
  ["a version the hub does not speak", { ended: "version" }, "version"],
  ["a holder that went offline", { offline: true, connection: "reconnecting" }, "offline"],
  ["a node the hub lists offline", { listed: { online: false } }, "offline"],
  ["a node that does not apply the spaces", { connection: "idle", listed: BLOCKED }, "blocked"],
  ["a chat the node still holds while it applies newer spaces", { listed: BLOCKED }, "online"],
  ["a chat socket reconnecting", { connection: "reconnecting", listed: { instances: paused() } }, "reconnecting"],
  ["a node whose owner paused control", { listed: { instances: paused() } }, "paused"],
  ["an open link", {}, "online"],
] as const)("%s reads as %p", (_, seen, expected) => {
  expect(reach(store(seen))).toBe(expected)
})

function paused(): LinkedNode["instances"] {
  return [{ instance: "i-node", process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: 0, policy: { revision: 1, paused: true, allow_new_sessions: true, max_permission_mode: "ask", services: [], roots: [] } }]
}

test("a node that does not apply the spaces stays in reach for its files and terminals", () => {
  expect(machineReachable(store({ connection: "idle", listed: BLOCKED }).getState(), NODE)).toBe(true)
})

test("the server's own node names no machine while no other is paired", () => {
  expect(machineOf(store({ listed: null }).getState(), SELF_NODE, SESSION)).toBeNull()
})

test("the server's own node is named by the hub once another machine is paired", () => {
  const app = store()
  app.setState({ info: { version: "0.3.0", pid: 1, started_at: "", ephemeral: false, host: "gpu-01", name: HUB } })

  expect(machineOf(app.getState(), SELF_NODE, SESSION)).toEqual({ node: SELF_NODE, label: HUB, reach: "online", hub: true })
})

test.each([
  ["listed", {}, LABEL],
  ["not listed yet", { listed: null }, SHORT_LABEL],
] as const)("a machine %s is named %p", (_, seen, label) => {
  expect(machineOf(store(seen).getState(), NODE)?.label).toBe(label)
})

test("the chip says what keeps a session's machine from reaching the page", () => {
  const markup = renderToStaticMarkup(
    <StoreContext.Provider value={store({ offline: true })}>
      <MachineChip node={NODE} sessionId={SESSION} />
    </StoreContext.Provider>
  )

  expect(markup).toContain(LABEL)
  expect(markup).toContain(REACH_TEXT.offline)
  expect(markup).toContain('data-reach="offline"')
})

test("an online machine's chip and a panel name only the machine", () => {
  const markup = renderToStaticMarkup(
    <StoreContext.Provider value={store()}>
      <MachineChip node={NODE} sessionId={SESSION} />
      <MachineName node={NODE} />
    </StoreContext.Provider>
  )

  expect(markup).toContain(`On ${LABEL}`)
  expect(markup).not.toContain(`· ${REACH_TEXT.online}`)
})

test("a hub chat's chip and panel name the hub once another machine is paired", () => {
  const app = store()
  app.setState({ info: { version: "0.3.0", pid: 1, started_at: "", ephemeral: false, name: HUB } })
  const markup = renderToStaticMarkup(
    <StoreContext.Provider value={app}>
      <MachineChip node={SELF_NODE} sessionId={SESSION} />
      <MachineName node={SELF_NODE} />
    </StoreContext.Provider>
  )

  expect(markup).toContain(`>${HUB}</span>`)
  expect(markup).toContain(`On ${HUB}`)
  expect(markup).toContain('data-machine="local"')
})

test("a process of the server's machine is marked as the server's machine, apart from its state", () => {
  const markup = renderToStaticMarkup(
    <StoreContext.Provider value={store({ listed: { kind: "local", online: false } })}>
      <MachineChip node={NODE} sessionId={SESSION} />
    </StoreContext.Provider>
  )

  expect(markup).toContain('data-machine="local"')
  expect(markup).toContain(REACH_TEXT.offline)
})

test("the server's own node shows no chip or panel name while no other is paired", () => {
  const markup = renderToStaticMarkup(
    <StoreContext.Provider value={store({ listed: null })}>
      <MachineChip node={SELF_NODE} sessionId={SESSION} />
      <MachineName node={SELF_NODE} />
    </StoreContext.Provider>
  )

  expect(markup).toBe("")
})
