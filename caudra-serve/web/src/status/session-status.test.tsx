import { expect, test } from "bun:test"
import type { ReactNode } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { SidebarProvider } from "#web/components/ui/sidebar"
import { SELF_NODE, shortNodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { IN_TERMINAL, SessionHolder, shellsLabel, subagentsLabel, terminalOn } from "#web/status/session-status"
import type { PaneState, SessionStatus as Status } from "@/events/stream"
import type { LinkedNode } from "@/nodes/api"
import { createAppStore, OFFLINE, StoreContext, type AppStore } from "@/store"

const ID = "s1"
const STATUS_LINE = 'data-testid="session-status"'
const NOT_LISTED = 3
const NODE = testNodeId("node")
const NODE_SHORT = shortNodeId(NODE)
const NODE_NAME = 'data-testid="status-node"'
const LOCAL_NODE: LinkedNode = {
  id: NODE,
  label: "This machine",
  kind: "local",
  online: true,
  instances: [],
  sessions: { total: 1, offline: 0 },
  scopes: ["sessions"],
  created_at: null,
  last_seen: null,
  revoked_at: null,
}

function store(statuses: Record<string, Status>, held: Record<string, number | null> = {}, statusLive = false): AppStore {
  const app = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  app.setState({ statuses, held, statusLive })
  app.getInitialState = app.getState
  return app
}

function render(app: AppStore, node: ReactNode): string {
  return renderToStaticMarkup(
    <StoreContext.Provider value={app}>
      <SidebarProvider>{node}</SidebarProvider>
    </StoreContext.Provider>
  )
}

const status = (state: PaneState | null, holder: Status["holder"]) => ({
  [ID]: { session: ID, state, subagents: [], more: 0, holder },
})

test.each(["working", { blocked: "permission" }, "idle", "done"] as const)(
  "a session only this server holds, doing %p, says nothing of where it is",
  (state) => {
    expect(render(store(status(state, "server")), <SessionHolder id={ID} node={SELF_NODE} />)).not.toContain(STATUS_LINE)
  }
)

test("a terminal's session is marked in terminal", () => {
  const markup = render(store(status("working", "terminal")), <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).toContain(IN_TERMINAL)
  expect(markup).toContain('data-holder="terminal"')
})

test("a session held where nothing says what it does is in a terminal", () => {
  const markup = render(store({}, { [ID]: null }), <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).toContain(IN_TERMINAL)
})

test("a live stream that says a held session closed outweighs the held list", () => {
  const markup = render(store({}, { [ID]: null }, true), <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).not.toContain(STATUS_LINE)
})

const heldOnNode = (state: PaneState | null, kind: "tui" | "headless", offline = false) => ({
  [ID]: {
    session: ID,
    node: NODE,
    state,
    subagents: [],
    more: 0,
    holder: kind === "tui" ? ("terminal" as const) : ("server" as const),
    held_by: { node: NODE, instance: "i1", kind, pid: 1, tenure: 1 },
    offline,
  },
})

test.each([false, true])("a session a terminal on a linked node holds reads as that terminal, naming the node until the hub lists its label (quiet %p)", (quiet) => {
  const markup = render(store(heldOnNode("working", "tui")), <SessionHolder id={ID} node={SELF_NODE} quiet={quiet} />)

  expect(markup).toContain(NODE_NAME)
  expect(markup).toContain(terminalOn(NODE_SHORT))
  expect(markup).not.toContain(IN_TERMINAL)
})

test("a session a linked node's own process holds names only that node", () => {
  const markup = render(store(heldOnNode("working", "headless")), <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).toContain(NODE_SHORT)
  expect(markup).not.toContain(terminalOn(NODE_SHORT))
})

test("a terminal of the server's own machine marks the terminal and names no machine", () => {
  const app = store(heldOnNode("working", "tui"))
  app.setState({ nodeListing: { kind: "listed", nodes: [LOCAL_NODE] } })

  const markup = render(app, <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).toContain(IN_TERMINAL)
  expect(markup).not.toContain(NODE_NAME)
})

test("a linked node's session whose holder went offline says only that", () => {
  const markup = render(store(heldOnNode("working", "tui", true)), <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).toContain(OFFLINE)
  expect(markup).toContain('data-offline="true"')
  expect(markup).toContain(NODE_NAME)
  expect(markup).not.toContain(IN_TERMINAL)
})

test("a session a linked node lists names that node though it is open nowhere", () => {
  const markup = render(store({}), <SessionHolder id={ID} node={NODE} />)

  expect(markup).toContain(NODE_SHORT)
  expect(markup).not.toContain(IN_TERMINAL)
})

test("a session open nowhere on this server says nothing of where it is", () => {
  expect(render(store({}), <SessionHolder id={ID} node={SELF_NODE} />)).not.toContain(STATUS_LINE)
})

test.each([
  [1, "1 subagent"],
  [NOT_LISTED, `${NOT_LISTED} subagents`],
])("%p running read as %p", (count, label) => {
  expect(subagentsLabel(count)).toBe(label)
})

test.each([
  [1, "1 shell running"],
  [NOT_LISTED, `${NOT_LISTED} shells running`],
])("%p shells read as %p", (count, label) => {
  expect(shellsLabel(count)).toBe(label)
})
