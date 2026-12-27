import { afterEach, expect, mock, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import {
  budgetPath,
  CHANGED_TEXT,
  COMMISSIONS_PATH,
  commissionPath,
  INBOX_PATH,
  ITEM_NOT_FOUND,
  itemPath,
  REVISION_CONFLICT,
  SPACE_GONE_TEXT,
  STALE_REVIEW,
  STALE_TEXT,
  WORK_CHANGED_TEXT,
  workPath,
  type CommissionPage,
  type CommissionView,
  type HeldReview,
  type InboxItem,
  type InboxPage,
  type InboxSummary,
  type Unlisted,
} from "@/inbox/api"
import { ShellContext, type Shell } from "#web/components/shell"
import { ALL_REVIEWS, InboxList, NEEDS_APPROVAL, QUEUE_EMPTY } from "#web/inbox/inbox-panel"
import { BUDGET_PUT_OFF, COMMISSION_DECIDED, COMMISSION_DISMISSED, EMPTY_INBOX, MESSAGING_UNAVAILABLE, NO_PAUSED_WORK, RAISE_BUDGET, SECTIONS, threadContext, WEBHOOK_LABEL, WORK_REVIEWED } from "@/inbox/model"
import { GUIDANCE_QUEUED } from "#web/watch/commission-guide"
import { createAppStore, DEVICE_TOKEN, StoreContext, type AppStore } from "@/store"

const NO_CONTENT = 204
const NOT_FOUND = 404
const CONFLICT = 409
const UNAVAILABLE = 503
const SENT = Date.UTC(2026, 10, 1, 12)
const ROW = 7
const NEXT = 3
const TOKEN = 11
const REVISION = "0123456789abcdef"
const TEXT = "Build 1042 failed"
const MACHINE = "laptop"
const THREAD_TOPIC = "ci.failures"
const ITEM = '[data-testid="inbox-item"]'
const COMMISSION_ITEM = '[data-testid="commission-item"]'
const COMMISSION_ID = "com_01m74j70wseejvse8rx38arjz7"
const COMMISSION_REVISION = 3
const REQUEST = "Fix the flaky linker step"
const REJECTION = "Not this week"
const WORK_NAME = "work-01"
const WORK_REVISION = 42
const SCREENING_PAUSE = "Content screening found possible instructions to an agent; retry it to hand it to a member with a caution"

const HELD: InboxItem = {
  kind: "held",
  row: ROW,
  agent: "agt_held",
  alias: "deployer",
  sender: { sender_name: "nightly-ci", sender_handle: null, sender_machine: { id: "node-laptop", label: MACHINE }, external: true, webhook: true, text: TEXT },
  reason: null,
  created_ms: SENT,
  expires_ms: SENT + 1,
  finished_ms: null,
  attempts: 1,
  session: null,
  node: null,
  block: null,
  commission: null,
  work: null,
  budget: null,
}
const COMMISSION: CommissionView = {
  id: COMMISSION_ID,
  requester: "agt_planner",
  assignee: "agt_builder",
  state: "requested",
  approval: "pending",
  deadline_ms: SENT + 60_000,
  result: null,
  reason: null,
  progress: null,
  revision: COMMISSION_REVISION,
  created_ms: SENT,
  updated_ms: SENT,
  text: REQUEST,
  requester_alias: "planner",
  assignee_alias: "builder",
  notes: [],
}
const AWAITING: InboxItem = { ...HELD, kind: "commission", row: null, agent: COMMISSION.assignee, alias: "builder", sender: null, commission: COMMISSION }
const RUNNING: CommissionView = { ...COMMISSION, id: "com_01m74j70wseejvse8rx38arjz8", state: "in_progress", approval: "none" }
const PROBLEM: InboxItem = { ...HELD, kind: "queue_problem", row: ROW + 1, reason: "No process of the agent's node is linked; its mail waits until one is" }
const APPROVAL: InboxItem = { ...HELD, kind: "approval", row: null, sender: null, session: "ses_1", node: "node-hub", block: "permission" }
const PAUSED: InboxItem = {
  ...HELD,
  kind: "work_review",
  row: null,
  agent: null,
  alias: null,
  sender: { ...HELD.sender!, sender_machine: null, webhook: false },
  reason: SCREENING_PAUSE,
  expires_ms: null,
  work: { group: "ci-triage", name: WORK_NAME, revision: WORK_REVISION },
}
const DECLINED: InboxItem = {
  ...AWAITING,
  kind: "commission_failed",
  reason: REJECTION,
  expires_ms: null,
  finished_ms: SENT,
  commission: { ...COMMISSION, state: "declined", approval: "approved", deadline_ms: null, reason: REJECTION },
}
const SPENT: InboxItem = {
  ...HELD,
  kind: "budget",
  row: null,
  agent: null,
  alias: null,
  sender: null,
  reason: `The space "Acme" has spent its budget of $20 a day; it starts over on 2026-11-02 (UTC).`,
  expires_ms: null,
  budget: { space: "spc_01m74j70wseejvse8rx38arjz9", name: "Acme", per: "day" },
}
const UNLISTED_FAILURES = 4
const FLAG = "chunk 1 of 1: 97% injection, 99% addressed to agent"
const REVIEW: HeldReview = { revision: REVISION, token: TOKEN, text: TEXT, summary: { sender_name: "nightly-ci", external: true, reason: "Held by the webhook's policy" } }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

const openBudget = mock()
const SHELL = { openBudget } as Partial<Shell> as Shell

type Asked = { method: string; path: string; body?: unknown }

/** A hub whose inbox answers `pages` by cursor, that records each request.
 * `decided` answers each decision, the first taking precedence. */
function fakeHub(pages: Record<string, InboxPage | CommissionPage | CommissionView>, decided: Response[] = [], review: HeldReview = REVIEW) {
  const asked: Asked[] = []
  const fetch = async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET"
    asked.push({ method, path, ...(init?.body ? { body: JSON.parse(String(init.body)) } : {}) })
    if (pages[path] !== undefined) return Response.json(pages[path])
    if (path.startsWith(COMMISSIONS_PATH) && method === "POST") return decided.shift() ?? Response.json(COMMISSION)
    if (path === itemPath(ROW, "review")) return Response.json(review)
    if (path === itemPath(ROW, "decision")) return decided.shift() ?? Response.json({ result: "queued" })
    if (path === workPath(WORK_NAME)) return decided.shift() ?? Response.json({ state: "pending" })
    if (path === budgetPath(SPENT.budget!.space)) return decided.shift() ?? new Response(null, { status: NO_CONTENT })
    return new Promise<Response>(() => undefined)
  }
  return { fetch, asked }
}

function hubStore(fetch: (path: string, init?: RequestInit) => Promise<Response>): AppStore {
  const stored = new Map([[DEVICE_TOKEN, "token"]])
  return createAppStore({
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
}

function mount(store: AppStore, element: ReactNode) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}><ShellContext.Provider value={SHELL}>{element}</ShellContext.Provider></StoreContext.Provider>))
}

async function click(element: Element | null | undefined) {
  await act(async () => (element as HTMLElement).click())
  await act(async () => undefined)
}

function byTestId(id: string): HTMLElement | null {
  return document.querySelector(`[data-testid="${id}"]`)
}

/** Opens the card's menu, and answers the labels of its items. */
async function openMenu(card: Element): Promise<(string | null)[]> {
  const trigger = card.querySelector<HTMLElement>('[aria-label^="Actions for"]')!
  await act(async () => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)
}

async function choose(card: Element, testId: string) {
  await openMenu(card)
  await click(byTestId(testId))
}

/** Opens the commission's review from its card. */
async function review(card: Element) {
  await click(card.querySelector('[data-testid="review-commission"]'))
  expect(byTestId("commission-review")).not.toBeNull()
}

const NOTHING_MORE: Unlisted = { commission: 0, commission_failed: 0, work_review: 0 }
const page = (items: InboxItem[], next: number | null = null, more: Unlisted = NOTHING_MORE): InboxPage => ({ items, next, more })

test.each([
  ["routes no mail", UNAVAILABLE],
  ["predates the inbox", NOT_FOUND],
])("a hub that %s shows the inbox as unavailable", async (_, status) => {
  const store = hubStore(async () => Response.json({ reason: "mail_unavailable" }, { status }))
  mount(store, <InboxList />)

  await act(() => store.getState().refreshInbox())

  expect(store.getState().inboxListing).toEqual({ kind: "unavailable" })
  expect(document.body.textContent).toContain(MESSAGING_UNAVAILABLE)
  expect(byTestId("inbox-error")).toBeNull()
})

test("an empty inbox says nothing waits", async () => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([]) }).fetch)
  mount(store, <InboxList />)

  await act(() => store.getState().refreshInbox())

  expect(document.body.textContent).toContain(EMPTY_INBOX)
})

test("items show under their kind's heading with sender, recipient, and why they wait", async () => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([PROBLEM, HELD, APPROVAL]) }).fetch)
  mount(store, <InboxList />)

  await act(() => store.getState().refreshInbox())

  const shown = [...document.querySelectorAll<HTMLElement>('[data-testid="inbox-section"]')].map((section) => section.dataset.kind)
  expect(shown).toEqual(SECTIONS.map((section) => section.kind).filter((kind) => ["approval", "held", "queue_problem"].includes(kind)))
  const [approval, held, problem] = [...document.querySelectorAll(ITEM)]
  expect(approval.querySelector('[data-testid="inbox-recipient"]')?.textContent).toBe("@deployer")
  expect(approval.querySelector('[data-testid="inbox-reason"]')?.textContent).toBe("Waits for a permission")
  expect(held.querySelector('[data-testid="inbox-sender"]')?.textContent).toBe(`From nightly-ci · ${WEBHOOK_LABEL} · ${MACHINE}`)
  expect(held.textContent).toContain(TEXT)
  expect(held.querySelector('[data-testid="review-held"]')).not.toBeNull()
  expect(problem.querySelector('[data-testid="inbox-reason"]')?.textContent).toBe(PROBLEM.reason!)
  expect(problem.querySelector('[data-testid="review-held"]')).toBeNull()
})

test.each([
  ["plan", "Waits for a plan review"],
  ["secret", "Waits for a secret"],
  ["provider", "Waits for its model provider"],
] as const)("an agent waiting on a %s says so", async (block, reason) => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([{ ...APPROVAL, block }]) }).fetch)
  mount(store, <InboxList />)

  await act(() => store.getState().refreshInbox())

  expect(document.querySelector(ITEM)?.querySelector('[data-testid="inbox-reason"]')?.textContent).toBe(reason)
})

test("a held thread reply names its thread, and reviewing it decides nothing", async () => {
  const reply: InboxItem = { ...HELD, sender: { ...HELD.sender!, thread_topic: THREAD_TOPIC } }
  const hub = fakeHub({ [INBOX_PATH]: page([reply]) })
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  expect(byTestId("inbox-thread")?.textContent).toBe(threadContext(reply.sender!)!)

  await click(byTestId("review-held"))

  expect(byTestId("held-thread")?.textContent).toContain(THREAD_TOPIC)
  expect(hub.asked.filter((asked) => asked.method !== "GET")).toEqual([])
  expect(store.getState().inboxListing).toMatchObject({ kind: "listed", items: [reply] })
})

test("approving a held message sends the review's token and revision, then says so after the item leaves", async () => {
  const pages = { [INBOX_PATH]: page([HELD]) }
  const hub = fakeHub(pages)
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await click(byTestId("review-held"))
  expect(byTestId("held-text")?.textContent).toBe(TEXT)
  pages[INBOX_PATH] = page([])

  await click(byTestId("approve-held"))

  expect(hub.asked).toContainEqual({ method: "POST", path: itemPath(ROW, "decision"), body: { decision: "approve", token: TOKEN, revision: REVISION } })
  expect(hub.asked.filter((asked) => asked.path === INBOX_PATH)).toHaveLength(2)
  expect(document.querySelector(ITEM)).toBeNull()
  expect(byTestId("review-said")?.textContent).toBe("Approved.")
})

test.each([
  ["no screening", undefined, null],
  ["a flag", { kind: "flagged", details: [FLAG] }, `flagged by screening · ${FLAG}`],
  ["an unfinished check", { kind: "incomplete", details: [] }, "screening incomplete"],
] as const)("a review shows the owner %s found by the holding machine", async (_, screening, shown) => {
  const review: HeldReview = { ...REVIEW, summary: { ...REVIEW.summary, ...(screening && { screening: { ...screening, details: [...screening.details] } }) } }
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([HELD]) }, [], review).fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())

  await click(byTestId("review-held"))

  expect(byTestId("held-screening")?.textContent ?? null).toBe(shown)
})

test("a decision under a stale review says so and reads the review again", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([HELD]) }, [Response.json({ reason: STALE_REVIEW }, { status: CONFLICT })])
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await click(byTestId("review-held"))

  await click(byTestId("reject-held"))

  expect(byTestId("review-said")?.textContent).toBe(STALE_TEXT)
  expect(hub.asked.filter((asked) => asked.path === itemPath(ROW, "review"))).toHaveLength(2)
  expect(byTestId("held-text")?.textContent).toBe(TEXT)
})

test("showing more reads the page after the last one", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([HELD], NEXT), [`${INBOX_PATH}?before=${NEXT}`]: page([PROBLEM]) })
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())

  await click(byTestId("inbox-more"))

  expect(document.querySelectorAll(ITEM)).toHaveLength(2)
  expect(byTestId("inbox-more")).toBeNull()
})

test("a commission awaiting approval shows who asked whom and what, and approving it from its review sends the revision read", async () => {
  const pages: Record<string, InboxPage> = { [INBOX_PATH]: page([AWAITING, HELD]) }
  const hub = fakeHub(pages)
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  const card = document.querySelector(COMMISSION_ITEM)!
  expect(card.querySelector('[data-testid="commission-parties"]')?.textContent).toBe("@planner → @builder")
  expect(card.textContent).toContain(NEEDS_APPROVAL)
  expect(card.textContent).toContain(REQUEST)
  expect(card.querySelector('[data-testid="commission-deadline"]')).not.toBeNull()
  pages[INBOX_PATH] = page([HELD])
  await review(card)
  expect(byTestId("commission-text")?.textContent).toBe(REQUEST)

  await click(byTestId("approve-commission"))

  expect(hub.asked).toContainEqual({ method: "POST", path: commissionPath(COMMISSION_ID, "approve"), body: { revision: COMMISSION_REVISION } })
  expect(hub.asked.filter((asked) => asked.path === INBOX_PATH)).toHaveLength(2)
  expect(document.querySelector(COMMISSION_ITEM)).toBeNull()
  expect(byTestId("commission-review")).toBeNull()
  expect(byTestId("commission-said")?.textContent).toBe(COMMISSION_DECIDED.approve)
})

test("a failed commission waits under its heading with how many more do, until the owner dismisses it", async () => {
  const pages: Record<string, InboxPage> = { [INBOX_PATH]: page([AWAITING, DECLINED], null, { ...NOTHING_MORE, commission_failed: UNLISTED_FAILURES }) }
  const hub = fakeHub(pages)
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  const failed = document.querySelector('[data-testid="inbox-section"][data-kind="commission_failed"]')!
  expect(failed.querySelector('[data-testid="commission-note"]')?.textContent).toBe(REJECTION)
  expect(failed.querySelector('[data-testid="inbox-unlisted"]')?.textContent).toBe(`${UNLISTED_FAILURES} more`)
  pages[INBOX_PATH] = page([AWAITING])

  await choose(failed, "dismiss-commission")

  expect(hub.asked).toContainEqual({ method: "POST", path: commissionPath(COMMISSION_ID, "dismiss") })
  expect(document.querySelector('[data-kind="commission_failed"]')).toBeNull()
  expect(byTestId("inbox-unlisted")).toBeNull()
  expect(byTestId("commission-said")?.textContent).toBe(COMMISSION_DISMISSED)
})

test("rejecting a commission asks why and sends the reason", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([AWAITING]) })
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await review(document.querySelector(COMMISSION_ITEM)!)
  await click(byTestId("reject-commission"))
  expect(byTestId("commission-review")).toBeNull()
  const reason = byTestId("commission-reason") as HTMLTextAreaElement
  expect((byTestId("confirm-commission") as HTMLButtonElement).disabled).toBe(true)

  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(reason, REJECTION)
    reason.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(byTestId("confirm-commission"))

  expect(hub.asked).toContainEqual({ method: "POST", path: commissionPath(COMMISSION_ID, "reject"), body: { revision: COMMISSION_REVISION, reason: REJECTION } })
  expect(byTestId("commission-said")?.textContent).toBe(COMMISSION_DECIDED.reject)
})

test("a decision on a commission that changed meanwhile says so", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([AWAITING]) }, [Response.json({ reason: REVISION_CONFLICT }, { status: CONFLICT })])
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await review(document.querySelector(COMMISSION_ITEM)!)

  await click(byTestId("approve-commission"))

  expect(byTestId("commission-said")?.textContent).toBe(CHANGED_TEXT)
})

test("the commissions filter lists every commission and cancels a running one, reading the list again", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([HELD]), [COMMISSIONS_PATH]: { items: [RUNNING], next: null } })
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())

  await click(byTestId("inbox-filter-commissions"))

  expect(document.querySelector(ITEM)).toBeNull()
  const card = document.querySelector(COMMISSION_ITEM)!
  expect(card.getAttribute("data-state")).toBe("in_progress")
  expect(card.querySelector('[data-testid="review-commission"]')).toBeNull()
  expect(store.getState().commissionListing?.items).toEqual([RUNNING])
  await choose(card, "cancel-commission")
  const reason = byTestId("commission-reason") as HTMLTextAreaElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(reason, REJECTION)
    reason.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(byTestId("confirm-commission"))

  expect(hub.asked).toContainEqual({ method: "POST", path: commissionPath(RUNNING.id, "cancel"), body: { revision: COMMISSION_REVISION, reason: REJECTION } })
  expect(hub.asked.filter((asked) => asked.path === COMMISSIONS_PATH)).toHaveLength(2)
  expect(byTestId("commission-said")?.textContent).toBe(COMMISSION_DECIDED.cancel)
})

const WATCHED: CommissionView = { ...RUNNING, live: { session: "ses_worker", node: "node-hub", attempt: 1, claimed_ms: SENT }, watch: { node: "self", machine: MACHINE } }
const GUIDANCE = "Leave the lockfile alone"
const CONFLICT_DETAIL = "The commission changed since it was read; show it again and retry"

async function guideFrom(card: Element, text: string) {
  await choose(card, "guide-commission")
  const field = card.querySelector<HTMLTextAreaElement>('[data-testid="guide-text"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(card.querySelector('[data-testid="send-guidance"]'))
}

test("a running commission offers Watch and Guide, and guidance goes out at the revision read", async () => {
  const guided = Response.json({ commission: { ...WATCHED, revision: COMMISSION_REVISION + 1 }, note: { seq: 1, kind: "guidance", author: null, body: GUIDANCE, created_ms: SENT } })
  const hub = fakeHub({ [INBOX_PATH]: page([HELD]), [COMMISSIONS_PATH]: { items: [WATCHED], next: null } }, [guided])
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await click(byTestId("inbox-filter-commissions"))
  const card = document.querySelector(COMMISSION_ITEM)!

  await guideFrom(card, GUIDANCE)

  expect(hub.asked).toContainEqual({ method: "POST", path: commissionPath(WATCHED.id, "guide"), body: { text: GUIDANCE, revision: COMMISSION_REVISION } })
  expect(card.querySelector('[data-testid="guide-said"]')?.textContent).toBe(GUIDANCE_QUEUED)
  expect(store.getState().commissionViews[WATCHED.id]?.revision).toBe(COMMISSION_REVISION + 1)
  await click(card.querySelector('[data-testid="watch-commission"]'))
  expect(store.getState().watching?.commission).toBe(WATCHED.id)
})

test("guidance at a stale revision shows the hub's words and reads the commission again", async () => {
  const stale = Response.json({ reason: REVISION_CONFLICT, detail: CONFLICT_DETAIL }, { status: CONFLICT })
  const hub = fakeHub({ [INBOX_PATH]: page([HELD]), [COMMISSIONS_PATH]: { items: [WATCHED], next: null }, [commissionPath(WATCHED.id)]: { ...WATCHED, revision: COMMISSION_REVISION + 1 } }, [stale])
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await click(byTestId("inbox-filter-commissions"))
  const card = document.querySelector(COMMISSION_ITEM)!

  await guideFrom(card, GUIDANCE)

  expect(card.querySelector('[data-testid="guide-said"]')?.textContent).toBe(CONFLICT_DETAIL)
  expect(hub.asked).toContainEqual({ method: "GET", path: commissionPath(WATCHED.id) })
  expect(store.getState().commissionViews[WATCHED.id]?.revision).toBe(COMMISSION_REVISION + 1)
})

test("a commission awaiting approval offers Review and only Cancel in its menu", async () => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([AWAITING]) }).fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  const card = document.querySelector(COMMISSION_ITEM)!

  expect(card.querySelector('[data-testid="review-commission"]')).not.toBeNull()
  expect(byTestId("watch-commission")).toBeNull()
  expect(await openMenu(card)).toEqual(["Cancel…"])
})

test.each(["retry", "cancel"] as const)("paused group work shows its group and why, and %s sends the revision read", async (action) => {
  const pages: Record<string, InboxPage> = { [INBOX_PATH]: page([PAUSED, HELD]) }
  const hub = fakeHub(pages)
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  const card = document.querySelector(`${ITEM}[data-kind="work_review"]`)!
  expect(card.querySelector('[data-testid="inbox-recipient"]')?.textContent).toBe("Group ci-triage")
  expect(card.querySelector('[data-testid="inbox-reason"]')?.textContent).toBe(SCREENING_PAUSE)
  expect(card.textContent).toContain(TEXT)
  pages[INBOX_PATH] = page([HELD])

  if (action === "retry") await click(card.querySelector('[data-testid="retry-work"]'))
  else await choose(card, "cancel-work")

  expect(hub.asked).toContainEqual({ method: "POST", path: workPath(WORK_NAME), body: { action, revision: WORK_REVISION } })
  expect(hub.asked.filter((asked) => asked.path === INBOX_PATH)).toHaveLength(2)
  expect(document.querySelector(`${ITEM}[data-kind="work_review"]`)).toBeNull()
  expect(byTestId("commission-said")?.textContent).toBe(WORK_REVIEWED[action])
})

test("a review of paused work that changed meanwhile says so", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([PAUSED]) }, [Response.json({ reason: STALE_REVIEW }, { status: CONFLICT })])
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())

  await click(byTestId("retry-work"))

  expect(byTestId("commission-said")?.textContent).toBe(WORK_CHANGED_TEXT)
})

test.each([
  ["day", "Continue tomorrow"],
  ["week", "Continue next week"],
  ["month", "Continue next month"],
] as const)("a budget spent for the %s asks once, and %s takes it out of the inbox", async (per, button) => {
  const spent: InboxItem = { ...SPENT, budget: { ...SPENT.budget!, per } }
  const pages: Record<string, InboxPage> = { [INBOX_PATH]: page([spent, HELD]) }
  const hub = fakeHub(pages)
  const putOff = { method: "POST", path: budgetPath(SPENT.budget!.space) }
  const store = hubStore(async (path, init) => {
    const answer = await hub.fetch(path, init)
    if (path === putOff.path) pages[INBOX_PATH] = page([HELD])
    return answer
  })
  const cards = () => document.querySelectorAll(`${ITEM}[data-kind="budget"]`)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  await act(() => store.getState().refreshInbox())
  expect(cards().length).toBe(1)
  const card = cards()[0]!
  expect(card.querySelector('[data-testid="inbox-recipient"]')?.textContent).toBe("Acme")
  expect(card.querySelector('[data-testid="inbox-reason"]')?.textContent).toBe(SPENT.reason!)
  expect(byTestId("put-off-budget")?.textContent).toBe(button)

  await click(byTestId("put-off-budget"))

  expect(hub.asked).toContainEqual(putOff)
  expect(cards().length).toBe(0)
  expect(byTestId("commission-said")?.textContent).toBe(BUDGET_PUT_OFF)
})

test("a spent budget can be raised in the editor of its space", async () => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([SPENT]) }).fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  expect(byTestId("raise-budget")?.textContent).toBe(RAISE_BUDGET)

  await click(byTestId("raise-budget"))

  expect(openBudget).toHaveBeenCalledWith(SPENT.budget!.space)
})

test("an answer about a space that was deleted meanwhile says so", async () => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page([SPENT]) }, [Response.json({ reason: ITEM_NOT_FOUND }, { status: NOT_FOUND })]).fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())

  await click(byTestId("put-off-budget"))

  expect(byTestId("commission-said")?.textContent).toBe(SPACE_GONE_TEXT)
})

test.each([
  ["lists only paused work", [PAUSED, HELD], ["work_review"]],
  ["says when none waits", [HELD], []],
])("the paused work filter %s", async (_, items, kinds) => {
  const store = hubStore(fakeHub({ [INBOX_PATH]: page(items) }).fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())

  await click(byTestId("inbox-filter-work"))

  expect([...document.querySelectorAll<HTMLElement>(ITEM)].map((item) => item.dataset.kind)).toEqual(kinds)
  expect(document.body.textContent?.includes(NO_PAUSED_WORK)).toBe(kinds.length === 0)
})

const HELD_WAITING = 3
const SUMMARY: InboxSummary = { held: HELD_WAITING, commission: 1, commission_failed: 0, work_review: 0, budget: 0, approvals: [] }
const HELD_QUEUE = `${INBOX_PATH}?kinds=held`
const LATER_HELD: InboxItem = { ...HELD, row: ROW - 1 }

test("a queue shortcut counts what waits in all and opens that kind alone, paged by the hub, with a way back", async () => {
  const hub = fakeHub({ [INBOX_PATH]: page([AWAITING], NEXT), [HELD_QUEUE]: page([HELD], NEXT), [`${INBOX_PATH}?before=${NEXT}&kinds=held`]: page([LATER_HELD]) })
  const store = hubStore(hub.fetch)
  mount(store, <InboxList />)
  await act(() => store.getState().refreshInbox())
  act(() => store.setState({ inboxSummary: SUMMARY }))
  expect([...document.querySelectorAll('[data-testid^="inbox-queue-"]')].map((shortcut) => shortcut.getAttribute("aria-label"))).toEqual(["Commissions to approve: 1", `Held for review: ${HELD_WAITING}`])

  await click(byTestId("inbox-queue-held"))
  expect([...document.querySelectorAll<HTMLElement>(ITEM)].map((item) => item.dataset.kind)).toEqual(["held"])
  expect(document.querySelector(COMMISSION_ITEM)).toBeNull()
  expect(byTestId("inbox-filter-everything")).toBeNull()

  await click(byTestId("inbox-more"))
  expect(document.querySelectorAll(ITEM)).toHaveLength(2)
  expect(hub.asked.some((asked) => asked.path === `${INBOX_PATH}?before=${NEXT}`)).toBe(false)

  await click(byTestId("inbox-all-reviews"))
  expect(byTestId("inbox-all-reviews")).toBeNull()
  expect(document.querySelector(COMMISSION_ITEM)).not.toBeNull()
})

test("the sheet opens on the queue it is given, and an empty one says so", async () => {
  const store = hubStore(fakeHub({ [HELD_QUEUE]: page([]) }).fetch)
  mount(store, <InboxList initialKind="held" />)
  await act(async () => undefined)

  expect(byTestId("inbox-all-reviews")?.textContent).toBe(ALL_REVIEWS)
  expect(document.body.textContent).toContain(QUEUE_EMPTY)
})

test("a decision in a queue reads that queue again", async () => {
  const pages: Record<string, InboxPage> = { [HELD_QUEUE]: page([HELD]) }
  const hub = fakeHub(pages)
  const store = hubStore(hub.fetch)
  mount(store, <InboxList initialKind="held" />)
  await act(async () => undefined)
  await click(byTestId("review-held"))
  pages[HELD_QUEUE] = page([])

  await click(byTestId("approve-held"))

  expect(hub.asked.filter((asked) => asked.path === HELD_QUEUE)).toHaveLength(2)
  expect(document.querySelector(ITEM)).toBeNull()
})
