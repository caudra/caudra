import { beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router, useIsFocused } from "expo-router"

import { commissionPath, COMMISSIONS_PATH, INBOX_EVENTS_PATH, INBOX_PATH, itemPath, REVISION_CONFLICT, workPath, type CommissionView, type HeldReview, type InboxItem } from "@/inbox/api"
import { COMMISSION_DECIDED, COMMISSION_DISMISSED, HELD_DECIDED, WORK_REVIEWED } from "@/inbox/model"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import type { PageLocation } from "@/store/connect"
import { GUIDANCE_SENT } from "~/inbox/commission-row"
import { Inbox } from "~/inbox/inbox-screen"
import { watchHref } from "~/navigation/routes"
import { useForeground } from "~/terminal/use-foreground"

const PAGE: PageLocation = { protocol: "https:", host: "caudra.test", assign: () => undefined }
const SENT = Date.UTC(2026, 10, 18, 9)
const ROW = 7
const TOKEN = 11
const REVISION = 3
const REVIEW_REVISION = "0123456789abcdef"
const HELD_TEXT = "Build 1042 failed"
const WORK_NAME = "work-01"
const REASON = "Not this week"
const GUIDANCE = "Leave the lockfile alone"
const CONFLICT = 409
const UNLISTED_FAILURES = 2
const CONFLICT_DETAIL = "The commission changed since it was read; show it again and retry"
const BEFORE = "page-2"

const HELD: InboxItem = {
  kind: "held", row: ROW, agent: "agt_held", alias: "deployer",
  sender: { sender_name: "nightly-ci", sender_handle: null, sender_machine: null, external: true, webhook: true, text: HELD_TEXT },
  reason: null, created_ms: SENT, expires_ms: null, finished_ms: null, attempts: 1, session: null, node: null, block: null, commission: null, work: null,
}
const ASKED: CommissionView = {
  id: "com_01", requester: "agt_planner", assignee: "agt_builder", state: "requested", approval: "pending", deadline_ms: null,
  result: null, reason: null, progress: null, revision: REVISION, created_ms: SENT, updated_ms: SENT, text: "Fix the linker",
  requester_alias: "planner", assignee_alias: "builder", notes: [],
}
const RUNNING: CommissionView = { ...ASKED, id: "com_02", state: "in_progress", approval: "none", live: { session: "ses_w", node: "hub", attempt: 1, claimed_ms: SENT } }
const AWAITING: InboxItem = { ...HELD, kind: "commission", row: null, sender: null, commission: ASKED }
const DECLINED: InboxItem = { ...AWAITING, kind: "commission_failed", reason: REASON, commission: { ...ASKED, state: "declined", approval: "approved", reason: REASON } }
const PAUSED: InboxItem = { ...HELD, kind: "work_review", row: null, sender: null, reason: "Paused for review", work: { group: "ci", name: WORK_NAME, revision: REVISION } }
const REVIEW: HeldReview = { revision: REVIEW_REVISION, token: TOKEN, text: HELD_TEXT, summary: { sender_name: "nightly-ci", external: true, reason: "Held by policy" } }

type Asked = { method: string; path: string; body?: unknown }

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useIsFocused: jest.fn() }))
jest.mock("~/terminal/use-foreground", () => ({ useForeground: jest.fn() }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

beforeEach(() => {
  jest.mocked(useIsFocused).mockReturnValue(true)
  jest.mocked(useForeground).mockReturnValue(true)
})

/** A hub holding `items`, answering a commission POST with `posted` when given, recording each request. */
function hub(items: InboxItem[], posted?: () => Response, more = { commission: 0, commission_failed: 0, work_review: 0 }) {
  const asked: Asked[] = []
  const streams: AbortSignal[] = []
  const store: AppStore = createAppStore({
    fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input)
      const method = init?.method ?? "GET"
      asked.push({ method, path, ...(init?.body ? { body: JSON.parse(String(init.body)) } : {}) })
      if (path === INBOX_PATH) return Response.json({ items, next: null, more })
      if (path === INBOX_EVENTS_PATH) {
        streams.push(init!.signal!)
        return new Promise<Response>(() => undefined)
      }
      if (path === itemPath(ROW, "review")) return Response.json(REVIEW)
      if (path === itemPath(ROW, "decision")) return Response.json({ result: "queued" })
      if (path === workPath(WORK_NAME)) return Response.json({ state: "pending" })
      if (path === COMMISSIONS_PATH) return Response.json({ items: [RUNNING], next: BEFORE })
      if (path === `${COMMISSIONS_PATH}?before=${BEFORE}`) return Response.json({ items: [ASKED], next: null })
      if (path.endsWith("/guide")) return posted?.() ?? Response.json({ commission: RUNNING, note: { seq: 1, kind: "guidance", author: null, body: GUIDANCE, created_ms: SENT } })
      if (method === "POST") return posted?.() ?? Response.json(ASKED)
      return Response.json(RUNNING)
    },
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: queueMicrotask,
    newPromptId: () => "prompt",
    setTimeout: () => () => undefined,
    page: PAGE,
  })
  return { store, asked, streams }
}

async function shown(store: AppStore) {
  const view = () => <StoreContext value={store}><Inbox /></StoreContext>
  const { rerender } = await render(view())
  await act(async () => undefined)
  return async () => {
    await rerender(view())
    await act(async () => undefined)
  }
}

async function press(testID: string) {
  await act(async () => fireEvent.press(screen.getByTestId(testID)))
}

async function type(testID: string, text: string) {
  await act(async () => fireEvent.changeText(screen.getByTestId(testID), text))
}

test("a commission awaiting approval is approved at the revision read", async () => {
  const { store, asked } = hub([AWAITING])
  await shown(store)

  await press("review-commission")
  await press("approve-commission")

  expect(asked).toContainEqual({ method: "POST", path: commissionPath(ASKED.id, "approve"), body: { revision: REVISION } })
  expect(screen.getByTestId("inbox-said")).toHaveTextContent(COMMISSION_DECIDED.approve)
})

test("rejecting a commission asks why and sends the reason", async () => {
  const { store, asked } = hub([AWAITING])
  await shown(store)

  await press("review-commission")
  await press("reject-commission")
  await type("commission-reason", REASON)
  await press("confirm-commission")

  expect(asked).toContainEqual({ method: "POST", path: commissionPath(ASKED.id, "reject"), body: { revision: REVISION, reason: REASON } })
  expect(screen.getByTestId("inbox-said")).toHaveTextContent(COMMISSION_DECIDED.reject)
})

test("a failed commission says how many more failed and is dismissed", async () => {
  const { store, asked } = hub([DECLINED], undefined, { commission: 0, commission_failed: UNLISTED_FAILURES, work_review: 0 })
  await shown(store)

  expect(screen.getByTestId("inbox-unlisted-commission_failed")).toHaveTextContent(`${UNLISTED_FAILURES} more`)
  await press("dismiss-commission")

  expect(asked).toContainEqual({ method: "POST", path: commissionPath(ASKED.id, "dismiss") })
  expect(screen.getByTestId("inbox-said")).toHaveTextContent(COMMISSION_DISMISSED)
})

test("a held message is read, then released with the review's token and revision", async () => {
  const { store, asked } = hub([HELD])
  await shown(store)

  await press("review-held")
  expect(screen.getByTestId("held-text")).toHaveTextContent(HELD_TEXT)
  await press("approve-held")

  expect(asked).toContainEqual({ method: "POST", path: itemPath(ROW, "decision"), body: { decision: "approve", token: TOKEN, revision: REVIEW_REVISION } })
  expect(screen.getByTestId("inbox-said")).toHaveTextContent(HELD_DECIDED.approve)
})

test.each(["retry", "cancel"] as const)("paused work is sent %s at the revision read", async (action) => {
  const { store, asked } = hub([PAUSED])
  await shown(store)

  await press(`${action}-work`)

  expect(asked).toContainEqual({ method: "POST", path: workPath(WORK_NAME), body: { action, revision: REVISION } })
  expect(screen.getByTestId("inbox-said")).toHaveTextContent(WORK_REVIEWED[action])
})

test("a running commission opens Watch and takes guidance here", async () => {
  const { store, asked } = hub([])
  await shown(store)
  await press("show-commissions")

  expect(screen.queryByText(/in the web app/)).toBeNull()
  await press("watch-commission")
  expect(router.push).toHaveBeenCalledWith(watchHref(RUNNING.id))
  await press("commission-more")
  await type("guide-text", GUIDANCE)
  await act(async () => fireEvent(screen.getByTestId("guide-interrupt"), "valueChange", true))
  await press("send-guidance")

  expect(asked).toContainEqual({ method: "POST", path: commissionPath(RUNNING.id, "guide"), body: { text: GUIDANCE, interrupt: true, revision: REVISION } })
  expect(screen.getByTestId("inbox-said")).toHaveTextContent(GUIDANCE_SENT)
})

test("guidance the hub refuses as stale shows its words plainly", async () => {
  const { store } = hub([], () => Response.json({ reason: REVISION_CONFLICT, detail: CONFLICT_DETAIL }, { status: CONFLICT }))
  await shown(store)
  await press("show-commissions")

  await press("commission-more")
  await type("guide-text", GUIDANCE)
  await press("send-guidance")

  expect(screen.getByTestId("inbox-said")).toHaveTextContent(CONFLICT_DETAIL)
})

test("Show more appends the next commission page and stops at the last page", async () => {
  const { store } = hub([])
  await shown(store)
  await press("show-commissions")
  expect(screen.queryByTestId(`commission-${ASKED.id}`)).toBeNull()
  await press("commissions-more")
  expect(screen.getByTestId(`commission-${RUNNING.id}`)).toBeOnTheScreen()
  expect(screen.getByTestId(`commission-${ASKED.id}`)).toBeOnTheScreen()
  expect(screen.queryByTestId("commissions-more")).toBeNull()
})

test.each([["blur", useIsFocused], ["background", useForeground]] as const)("the inbox closes its events stream on %s and opens it again, reading the inbox, when shown", async (_, visibility) => {
  const { store, asked, streams } = hub([AWAITING])
  const redraw = await shown(store)
  expect(streams.map((stream) => stream.aborted)).toEqual([false])

  jest.mocked(visibility).mockReturnValue(false)
  await redraw()
  expect(streams.map((stream) => stream.aborted)).toEqual([true])

  jest.mocked(visibility).mockReturnValue(true)
  await redraw()
  expect(streams.map((stream) => stream.aborted)).toEqual([true, false])
  expect(asked.filter(({ path }) => path === INBOX_PATH)).toHaveLength(2)
})
