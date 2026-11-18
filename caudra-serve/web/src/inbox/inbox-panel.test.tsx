import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { INBOX_PATH, inboxEvents, itemPath, STALE_REVIEW, STALE_TEXT, type HeldReview, type InboxItem, type InboxPage } from "@/inbox/api"
import { EMPTY_INBOX, InboxList, MESSAGING_OFF } from "@/inbox/inbox-panel"
import { SECTIONS, WEBHOOK_LABEL } from "@/inbox/model"
import { createAppStore, DEVICE_TOKEN, StoreContext, type AppStore } from "@/store"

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
const ITEM = '[data-testid="inbox-item"]'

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
}
const PROBLEM: InboxItem = { ...HELD, kind: "queue_problem", row: ROW + 1, reason: "No process of the agent's node is linked; its mail waits until one is" }
const APPROVAL: InboxItem = { ...HELD, kind: "approval", row: null, sender: null, session: "ses_1", node: "node-hub", block: "permission" }
const REVIEW: HeldReview = { revision: REVISION, token: TOKEN, text: TEXT, summary: { sender_name: "nightly-ci", external: true, reason: "Held by the webhook's policy" } }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

type Asked = { method: string; path: string; body?: unknown }

/** A hub whose inbox answers `pages` by cursor, that records each request.
 * `decided` answers each decision, the first taking precedence. */
function fakeHub(pages: Record<string, InboxPage>, decided: Response[] = []) {
  const asked: Asked[] = []
  const fetch = async (path: string, init?: RequestInit) => {
    const method = init?.method ?? "GET"
    asked.push({ method, path, ...(init?.body ? { body: JSON.parse(String(init.body)) } : {}) })
    if (path.startsWith(INBOX_PATH) && pages[path] !== undefined) return Response.json(pages[path])
    if (path === itemPath(ROW, "review")) return Response.json(REVIEW)
    if (path === itemPath(ROW, "decision")) return decided.shift() ?? Response.json({ result: "queued" })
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
  act(() => root.render(<StoreContext.Provider value={store}>{element}</StoreContext.Provider>))
}

async function click(element: Element | null | undefined) {
  await act(async () => (element as HTMLElement).click())
  await act(async () => undefined)
}

function byTestId(id: string): HTMLElement | null {
  return document.querySelector(`[data-testid="${id}"]`)
}

const page = (items: InboxItem[], next: number | null = null): InboxPage => ({ items, next })

test.each([
  ["routes no mail", UNAVAILABLE],
  ["predates the inbox", NOT_FOUND],
])("a hub that %s shows the inbox off", async (_, status) => {
  const store = hubStore(async () => Response.json({ reason: "mail_unavailable" }, { status }))
  mount(store, <InboxList />)

  await act(() => store.getState().refreshInbox())

  expect(store.getState().inboxListing).toEqual({ kind: "off" })
  expect(document.body.textContent).toContain(MESSAGING_OFF)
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
  expect(held.querySelector('[data-testid="inbox-sender"]')?.textContent).toBe(`From nightly-ci${WEBHOOK_LABEL}${MACHINE}`)
  expect(held.textContent).toContain(TEXT)
  expect(held.querySelector('[data-testid="review-held"]')).not.toBeNull()
  expect(problem.querySelector('[data-testid="inbox-reason"]')?.textContent).toBe(PROBLEM.reason!)
  expect(problem.querySelector('[data-testid="review-held"]')).toBeNull()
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

test.each([
  ["event: inbox\ndata: {\"version\":1}\n\n", 1, ""],
  ["event: inbox\ndata: {\"version\":1}\n\n: keep-alive\n\nevent: inbox\ndata: {\"version\":2}\n\nevent: in", 2, "event: in"],
  ["event: other\ndata: {}\n\n", 0, ""],
])("the event stream %p tells %p changes", (text, count, rest) => {
  expect(inboxEvents(text)).toEqual({ count, rest })
})
