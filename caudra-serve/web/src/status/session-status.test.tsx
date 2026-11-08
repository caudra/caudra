import { expect, test } from "bun:test"
import type { ReactNode } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { SidebarProvider } from "@/components/ui/sidebar"
import { nodeIdSchema } from "@/lib/node"
import { OFFLINE } from "@/nodes/nodes-panel"
import {
  IDLE,
  IN_A_TERMINAL,
  IN_TERMINAL,
  moreSubagents,
  SessionStatus,
  SessionSubagents,
  STOPPING,
  WORKING,
} from "@/status/session-status"
import type { PaneState, SessionStatus as Status } from "@/status/stream"
import { createAppStore, StoreContext, type AppStore } from "@/store"

const ID = "s1"
const SPINNER = 'data-testid="status-spinner"'
const MARKUP_NAME = "<b>explore</b>"
const STATUS_LINE = 'data-testid="session-status"'
const SUBAGENTS = 'data-testid="subagents"'
const NOT_LISTED = 3
const NODE = nodeIdSchema.parse("r".repeat(43))
const NODE_SHORT = "rrrrrrrr…"
const NODE_NAME = 'data-testid="status-node"'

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

const status = (state: PaneState | null, holder: Status["holder"], subagents: Status["subagents"] = [], more = 0) => ({
  [ID]: { session: ID, state, subagents, more, holder },
})

test.each([
  ["working", WORKING, true],
  [{ blocked: "permission" }, "Blocked: permission", false],
  [{ blocked: "question" }, "Blocked: question", false],
  ["idle", IDLE, false],
  ["done", IDLE, false],
] as const)("a server session doing %p reads %p", (state, label, spinning) => {
  const markup = render(store(status(state, "server")), <SessionStatus id={ID} />)

  expect(markup).toContain(label)
  expect(markup.includes(SPINNER)).toBe(spinning)
  expect(markup).not.toContain(IN_TERMINAL)
})

test("a server session still stopping reads stopping, whatever it last did", () => {
  const markup = render(
    store({ [ID]: { session: ID, state: "working", subagents: [], more: 0, holder: "server", stopping: true } }),
    <SessionStatus id={ID} />
  )

  expect(markup).toContain(STOPPING)
  expect(markup).not.toContain(WORKING)
  expect(markup).not.toContain(SPINNER)
})

test("a terminal's session is marked in terminal", () => {
  const markup = render(store(status("working", "terminal")), <SessionStatus id={ID} />)

  expect(markup).toContain(WORKING)
  expect(markup).toContain(IN_TERMINAL)
})

test("a session held where nothing says what it does shows only where it is open", () => {
  const markup = render(store({}, { [ID]: null }), <SessionStatus id={ID} />)

  expect(markup).toContain(IN_A_TERMINAL)
  expect(markup).not.toContain('data-testid="status-label"')
})

test("a live stream that says a held session closed outweighs the held list", () => {
  const markup = render(store({}, { [ID]: null }, true), <SessionStatus id={ID} />)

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
    held_by: { node: NODE, instance: "i1", kind, pid: 1 },
    offline,
  },
})

test("a session a linked node holds names that node until the hub lists its label", () => {
  const markup = render(store(heldOnNode("working", "tui")), <SessionStatus id={ID} />)

  expect(markup).toContain(WORKING)
  expect(markup).toContain(IN_TERMINAL)
  expect(markup).toContain(NODE_NAME)
  expect(markup).toContain(NODE_SHORT)
})

test("a linked node's session whose holder went offline says only that", () => {
  const markup = render(store(heldOnNode("working", "headless", true)), <SessionStatus id={ID} />)

  expect(markup).toContain(OFFLINE)
  expect(markup).toContain('data-offline="true"')
  expect(markup).toContain(NODE_NAME)
  expect(markup).not.toContain(WORKING)
  expect(markup).not.toContain(SPINNER)
})

test("a session the server's own node holds names no node", () => {
  expect(render(store(status("working", "server")), <SessionStatus id={ID} />)).not.toContain(NODE_NAME)
})

test("a session open nowhere shows no status", () => {
  expect(render(store({}), <SessionStatus id={ID} />)).not.toContain(STATUS_LINE)
})

test("subagents list by name as text, and the ones not listed are counted", () => {
  const subagents = [{ id: "t1", name: MARKUP_NAME, started_at_ms: 0 }]

  const markup = render(store(status("working", "server", subagents, NOT_LISTED)), <SessionSubagents id={ID} />)

  expect(markup).toContain("&lt;b&gt;explore&lt;/b&gt;")
  expect(markup).not.toContain(MARKUP_NAME)
  expect(markup).toContain(moreSubagents(NOT_LISTED))
  expect(markup).toContain('href="/sessions/s1?panel=tasks&amp;task=t1"')
})

test("a session without subagents lists none", () => {
  expect(render(store(status("working", "server")), <SessionSubagents id={ID} />)).not.toContain(SUBAGENTS)
})
