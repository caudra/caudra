import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { RefreshControl } from "react-native"
import { router } from "expo-router"

import type { BlockKind, SessionStatus } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { RECEIPT_LABEL } from "@/receipt/review"
import type { ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS, planLabel, planLine, planProgress, planSteps, PLANNING } from "@/sessions/organization"
import { BLOCKERS } from "@/sessions/triage"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { savedCopyText } from "~/servers/saved-copy-note"
import { INBOX_EMPTY, SessionList, STATUS_STALE } from "~/sessions/session-list"
import { receiptHref } from "~/receipt/link"
import { SESSION_ARCHIVED } from "~/sessions/session-row"
import { quietStore } from "~/test/quiet-store"

const SAVED_AT = Date.UTC(2026, 10, 18, 9, 30)
const SAVED: ListedSession = { id: "saved", cwd: "/repo", title: "Fix the flaky test", name: "saved" }
const LIVE: ListedSession = { id: "live", cwd: "/repo", title: "Ship the release", name: "live" }
const BLOCKED: ListedSession = { id: "blocked", cwd: "/repo", title: "Rotate the keys", name: "blocked", updatedAt: new Date(SAVED_AT).toISOString() }
const DONE: ListedSession = { id: "done", cwd: "/repo", title: "Bump the version", name: "done", updatedAt: new Date(SAVED_AT + 60_000).toISOString(), lastReply: "The version is bumped." }
const OTHER: ListedSession = { id: "other", cwd: "/elsewhere", title: "Tidy the docs", name: "other" }
const CONNECTION: { reconnect: () => Promise<void> } = { reconnect: async () => undefined }
const mockServerName = "Studio"
const REMOTE: LinkedNode = { id: testNodeId("remote"), kind: "remote", label: "Laptop", online: true, created_at: null, last_seen: null,
  revoked_at: null, sessions: { total: 0, offline: 0 }, scopes: [], instances: [] }

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useFocusEffect: () => undefined }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => mockServerName }))

// VirtualizedList batches cell updates on a timer, even for these short lists.
beforeEach(() => { jest.useFakeTimers() })
afterEach(async () => {
  await act(() => jest.runOnlyPendingTimers())
  jest.useRealTimers()
})

function blocked(session: string, kind: BlockKind = "permission"): SessionStatus {
  return { session, state: { blocked: kind }, subagents: [], more: 0, holder: "server" }
}

async function show(store: AppStore, connection = CONNECTION) {
  await render(
    <StoreContext value={store}>
      <SessionList connection={connection} />
    </StoreContext>
  )
}

test("before the server lists its sessions, the list shows the saved copy and says so, until the server's own list replaces it", async () => {
  const store = quietStore()
  store.setState({ listed: null, savedCopy: { savedAt: SAVED_AT, listed: [SAVED], transcripts: [] } })
  await show(store)

  expect(screen.getByTestId("saved-copy")).toHaveTextContent(savedCopyText(SAVED_AT))
  expect(screen.getByTestId(`session-${SAVED.id}`)).toBeOnTheScreen()

  await act(async () => store.setState({ listed: [LIVE] }))
  expect(screen.queryByTestId("saved-copy")).toBeNull()
  expect(screen.queryByTestId(`session-${SAVED.id}`)).toBeNull()
  expect(screen.getByTestId(`session-${LIVE.id}`)).toBeOnTheScreen()
})

test("with no saved copy, the list waits for the server", async () => {
  await show(quietStore())

  expect(screen.queryByTestId("saved-copy")).toBeNull()
  expect(screen.queryByTestId("start-first-session")).toBeNull()
})

test.each([
  ["permission", "approval"],
  ["secret", "secret"],
] as const)("a home with a session waiting on a %s opens on Needs you, with what it waits for, and All lists the rest", async (kind, attention) => {
  const store = quietStore()
  store.setState({ listed: [BLOCKED, LIVE], statuses: { [BLOCKED.id]: blocked(BLOCKED.id, kind) } })
  await show(store)

  expect(screen.getByTestId(`session-${BLOCKED.id}`)).toHaveTextContent(ATTENTION_LABELS[attention], { exact: false })
  expect(screen.getByTestId(`blocker-${BLOCKED.id}`)).toHaveTextContent(new RegExp(`^${BLOCKERS[attention]!}.* · repo$`))
  expect(screen.queryByTestId(`session-${LIVE.id}`)).toBeNull()

  await fireEvent.press(screen.getByTestId("filter-all"))
  expect(screen.getByTestId(`session-${LIVE.id}`)).toBeOnTheScreen()
})

test.each(["needs", "working", "finished", "all"] as const)("tapping the picked %s filter again shows All", async (filter) => {
  const store = quietStore()
  store.setState({ listed: [LIVE] })
  await show(store)

  await fireEvent.press(screen.getByTestId(`filter-${filter}`))
  expect(screen.getByTestId(`filter-${filter}`)).toBeSelected()
  await fireEvent.press(screen.getByTestId(`filter-${filter}`))

  expect(screen.getByTestId("filter-all")).toBeSelected()
  expect(screen.getByTestId(`session-${LIVE.id}`)).toBeOnTheScreen()
})

test("once nothing waits, Needs you says the inbox is empty", async () => {
  const store = quietStore()
  store.setState({ listed: [LIVE] })
  await show(store)

  await fireEvent.press(screen.getByTestId("filter-needs"))

  expect(screen.getByTestId("inbox-empty")).toHaveTextContent(INBOX_EMPTY, { exact: false })
})

test("Finished since you looked lists what changed after the last look, with what it came to", async () => {
  const store = quietStore()
  store.setState({ listed: [BLOCKED, DONE], looked: { since: SAVED_AT - 60_000, at: { [BLOCKED.id]: SAVED_AT + 1 } } })
  await show(store)

  await fireEvent.press(screen.getByTestId("filter-finished"))

  expect(screen.getByTestId(`session-${DONE.id}`)).toHaveTextContent(DONE.lastReply!, { exact: false })
  expect(screen.queryByTestId(`session-${BLOCKED.id}`)).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: `${RECEIPT_LABEL}: ${DONE.title}` }))
  expect(router.push).toHaveBeenCalledWith(receiptHref(SELF_NODE, DONE.id))
})

test("archiving a row goes through the store's change, which offers the Undo", async () => {
  const store = quietStore()
  const changeSession = jest.fn<AppState["changeSession"]>(async () => undefined)
  store.setState({ listed: [LIVE], changeSession })
  await show(store)

  await fireEvent(screen.getByTestId(`session-${LIVE.id}`), "accessibilityAction", { nativeEvent: { actionName: "archive" } })

  expect(changeSession).toHaveBeenCalledWith(LIVE, { archived: true }, SESSION_ARCHIVED)
})

test("while the live status reconnects, the list says it may be out of date", async () => {
  const store = quietStore()
  store.setState({ listed: [LIVE], connection: "online", statusLive: false })
  await show(store)

  expect(screen.getByTestId("status-stale")).toHaveTextContent(STATUS_STALE)
})

test("pulling the list down reconnects, saying nothing of the status it drops meanwhile, then lists the sessions again", async () => {
  const store = quietStore()
  const reconnected = Promise.withResolvers<void>()
  const reconnect = jest.fn(() => reconnected.promise)
  const refreshSessions = jest.fn<AppState["refreshSessions"]>(async () => undefined)
  store.setState({ listed: [LIVE], connection: "online", statusLive: true, refreshSessions })
  await show(store, { reconnect })
  const { latestRef } = RefreshControl as typeof RefreshControl & { latestRef: RefreshControl }

  let pulled!: Promise<void>
  await act(async () => {
    pulled = Promise.resolve(latestRef.props.onRefresh!())
  })
  await act(async () => store.setState({ statusLive: false }))
  expect(reconnect).toHaveBeenCalledTimes(1)
  expect(screen.queryByTestId("status-stale")).toBeNull()
  expect(refreshSessions).not.toHaveBeenCalled()

  await act(async () => {
    reconnected.resolve()
    await pulled
  })
  expect(refreshSessions).toHaveBeenCalled()
})

test("grouped by project, each project's heading stays at the top while its sessions scroll under it", async () => {
  const store = quietStore()
  store.setState({ listed: [LIVE, OTHER] })
  await show(store)
  expect(screen.queryAllByRole("header")).toHaveLength(0)

  await fireEvent.press(screen.getByTestId("grouping"))

  expect(screen.getAllByRole("header").map((header) => header.props.children)).toEqual(["repo", "elsewhere"])
  expect(screen.getByTestId("sessions").props.stickyHeaderIndices).toHaveLength(2)
})

test("once the server links another machine, a row of its own names the server", async () => {
  const store = quietStore()
  store.setState({ listed: [LIVE] })
  await show(store)
  expect(screen.getByTestId(`session-${LIVE.id}`)).not.toHaveTextContent(mockServerName, { exact: false })

  await act(async () => store.setState({ nodeListing: { kind: "listed", nodes: [REMOTE] } }))

  expect(screen.getByTestId(`session-${LIVE.id}`)).toHaveTextContent(`repo · ${mockServerName}`, { exact: false })
})

const PLAN_STEPS = [
  { text: "Read the parser", status: "completed" as const },
  { text: "Fix the parser", status: "in_progress" as const },
  { text: "Run the suite", status: "pending" as const },
]
const PLAN_DONE = 1

function working(session: string): SessionStatus {
  return {
    session,
    state: "working",
    subagents: [],
    more: 0,
    holder: "server",
    todos: { items: PLAN_STEPS, first: 0, done: PLAN_DONE, cancelled: 0, total: PLAN_STEPS.length, focus: PLAN_DONE },
  }
}

test("a session that plans says so and spins in the plan colour, one that builds in the build colour", async () => {
  const store = quietStore()
  store.setState({ listed: [LIVE, OTHER], statuses: { [LIVE.id]: { ...working(LIVE.id), mode: "plan" }, [OTHER.id]: working(OTHER.id) } })
  await show(store)

  expect(screen.getByTestId(`session-${LIVE.id}`)).toHaveTextContent(PLANNING, { exact: false })
  expect(screen.getByTestId(`session-${OTHER.id}`)).toHaveTextContent(ATTENTION_LABELS.working, { exact: false })
  expect(within(screen.getByTestId(`session-${LIVE.id}`)).getByTestId("session-glyph-working-plan", { includeHiddenElements: true })).toBeOnTheScreen()
  expect(within(screen.getByTestId(`session-${OTHER.id}`)).getByTestId("session-glyph-working-build", { includeHiddenElements: true })).toBeOnTheScreen()
})

test("a working session's row draws its plan as dots, and a tap on them lists the steps without opening the session", async () => {
  const store = quietStore()
  store.setState({ listed: [LIVE, OTHER], statuses: { [LIVE.id]: working(LIVE.id), [OTHER.id]: { ...working(OTHER.id), state: "idle" } } })
  await show(store)
  jest.mocked(router.push).mockClear()

  const line = screen.getByTestId(`plan-line-${LIVE.id}`)
  expect(line).toHaveTextContent(planSteps(PLAN_DONE, PLAN_STEPS.length))
  expect(line).toHaveAccessibleName(planLabel(planLine(store.getState(), LIVE.id)!))
  for (const step of PLAN_STEPS) expect(screen.getByTestId(`plan-line-${LIVE.id}-${step.status}`)).toBeOnTheScreen()
  expect(screen.queryByTestId(`plan-line-${OTHER.id}`)).toBeNull()

  await fireEvent.press(line)

  expect(router.push).not.toHaveBeenCalled()
  const sheet = screen.getByTestId("todo-sheet")
  expect(sheet).toHaveTextContent(planProgress(PLAN_DONE, PLAN_STEPS.length), { exact: false })
  for (const step of PLAN_STEPS) expect(sheet).toHaveTextContent(step.text, { exact: false })
})

const LONG_STEPS = 20
const LONG_FOCUS = 10
const LONG_PLAN = Array.from({ length: LONG_STEPS }, (_, index) => ({
  text: `Step ${index + 1}`,
  status: index < LONG_FOCUS ? ("completed" as const) : index === LONG_FOCUS ? ("in_progress" as const) : ("pending" as const),
}))
/** What a dot, a link and a stack of three take on the phone, in points. */
const DOT_PT = 8
const LINK_PT = 6
const STACK_PT = 14
const NARROW_DOTS = 5
const dotsWidth = (count: number) => count * DOT_PT + (count - 1) * LINK_PT

test.each([
  ["stacks the steps a narrow row has no room for", dotsWidth(NARROW_DOTS) + 2 * (STACK_PT + LINK_PT), NARROW_DOTS, true],
  ["shows every step a wide row holds", dotsWidth(LONG_STEPS), LONG_STEPS, false],
])("a long plan's line %s, keeping the step in progress", async (_, width, dots, stacked) => {
  const store = quietStore()
  const told = working(LIVE.id)
  store.setState({ listed: [LIVE], statuses: { [LIVE.id]: { ...told, todos: { items: LONG_PLAN, first: 0, done: LONG_FOCUS, cancelled: 0, total: LONG_STEPS, focus: LONG_FOCUS } } } })
  await show(store)
  const id = `plan-line-${LIVE.id}`

  await fireEvent(screen.getByTestId(id), "layout", { nativeEvent: { layout: { width } } })

  const drawn = ["completed", "in_progress", "pending"].flatMap((status) => screen.queryAllByTestId(`${id}-${status}`))
  expect(drawn).toHaveLength(dots)
  expect(screen.getByTestId(`${id}-in_progress`)).toBeOnTheScreen()
  expect(screen.queryByTestId(`${id}-stack-before`) !== null).toBe(stacked)
  expect(screen.queryByTestId(`${id}-stack-after`) !== null).toBe(stacked)
})
