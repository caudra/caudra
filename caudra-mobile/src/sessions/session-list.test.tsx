import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"

import type { BlockKind, SessionStatus } from "@/events/stream"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { RECEIPT_LABEL } from "@/receipt/review"
import type { ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS } from "@/sessions/organization"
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
const CONNECTION = { wake: async () => undefined }
const mockServerName = "Studio"
const REMOTE: LinkedNode = { id: nodeIdSchema.parse("a".repeat(43)), kind: "remote", label: "Laptop", online: true, created_at: null, last_seen: null,
  revoked_at: null, sessions: { total: 0, offline: 0 }, scopes: [], instances: [] }

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useFocusEffect: () => undefined }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => mockServerName }))

function blocked(session: string, kind: BlockKind = "permission"): SessionStatus {
  return { session, state: { blocked: kind }, subagents: [], more: 0, holder: "server" }
}

async function show(store: AppStore) {
  await render(
    <StoreContext value={store}>
      <SessionList connection={CONNECTION} />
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
