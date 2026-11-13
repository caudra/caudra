import { expect, test } from "bun:test"
import type { ReactNode } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { SidebarProvider } from "@/components/ui/sidebar"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import {
  IN_TERMINAL,
  moreSubagents,
  SessionHolder,
  SessionSubagents,
  shellsLabel,
  subagentsLabel,
} from "@/status/session-status"
import type { PaneState, SessionStatus as Status } from "@/events/stream"
import { createAppStore, OFFLINE, StoreContext, type AppStore } from "@/store"

const ID = "s1"
const MARKUP_NAME = "<b>explore</b>"
const STATUS_LINE = 'data-testid="session-status"'
const SUBAGENTS = 'data-testid="subagents"'
const SESSION_SHELLS = 'data-testid="session-shells"'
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
    held_by: { node: NODE, instance: "i1", kind, pid: 1 },
    offline,
  },
})

test("a session a linked node holds names that node until the hub lists its label", () => {
  const markup = render(store(heldOnNode("working", "tui")), <SessionHolder id={ID} node={SELF_NODE} />)

  expect(markup).toContain(IN_TERMINAL)
  expect(markup).toContain(NODE_NAME)
  expect(markup).toContain(NODE_SHORT)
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

test("subagents list by name as text, and the ones not listed are counted", () => {
  const subagents = [{ id: "t1", name: MARKUP_NAME, started_at_ms: 0 }]

  const markup = render(store(status("working", "server", subagents, NOT_LISTED)), <SessionSubagents id={ID} />)

  expect(markup).toContain("&lt;b&gt;explore&lt;/b&gt;")
  expect(markup).not.toContain(MARKUP_NAME)
  expect(markup).toContain(moreSubagents(NOT_LISTED))
  expect(markup).toContain('href="/sessions/s1?panel=tasks&amp;task=t1"')
})

test("a session that runs shells but no subagents lists the shells", () => {
  const statuses = { [ID]: { ...status("working", "server")[ID]!, shells: NOT_LISTED } }

  const markup = render(store(statuses), <SessionSubagents id={ID} />)

  expect(markup).toContain(SESSION_SHELLS)
  expect(markup).toContain(shellsLabel(NOT_LISTED))
})

test.each([
  ["says nothing of its shells", undefined],
  ["runs no shells", 0],
])("a session without subagents that %s lists none", (_, shells) => {
  const statuses = { [ID]: { ...status("working", "server")[ID]!, shells } }

  const markup = render(store(statuses), <SessionSubagents id={ID} />)

  expect(markup).not.toContain(SUBAGENTS)
  expect(markup).not.toContain(SESSION_SHELLS)
})
