import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ShellContext, type Shell } from "#web/components/shell"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { MESSAGING_UNAVAILABLE, MessagingPage, NOT_CURRENT, NEW_TOPIC, THIS_HUB, UNLISTED_DETAIL, updatedText, VIEW_LABELS } from "#web/messaging/page"
import { appRouter, type AppRouter } from "#web/router"
import { INBOX_PATH, type InboxItem, type InboxPage } from "@/inbox/api"
import { createAppStore, DEVICE_TOKEN, StoreContext, type AppStore } from "@/store"
import type { Machine, Snapshot } from "@/store/messaging"

const SNAPSHOT_PATH = "/api/messaging"
const AGENTS_PATH = "/api/agents"
const STATUS_PATH = "/api/messaging/status"
const UNAVAILABLE = 503
const FAILED = 500
const HUB = "node_hub"
const LAPTOP = "node_laptop"
const SENT = Date.UTC(2026, 10, 1, 12)
const UNREAD = 2
const READ_FAILED = "the hub's history is locked"
const MACHINES: Machine[] = [
  { node: HUB, machine: "hub", online: true, mail: true },
  { node: LAPTOP, machine: "laptop", online: true, mail: true },
]
const SNAPSHOT: Omit<Snapshot, "agents"> & { next: null } = {
  participants: [],
  topics: [],
  groups: [],
  machines: MACHINES,
  activity: { items: [], next: null },
  unread: UNREAD,
  paused: false,
  next: null,
}
const STATUS = { facts: { hub: { status: { agents: [] } } } }
const HELD: InboxItem = {
  kind: "held", row: 7, agent: "agt_qa", alias: "qa", sender: null, reason: null, created_ms: SENT, expires_ms: null, finished_ms: null,
  attempts: 1, session: null, node: null, block: null, commission: null, work: null, budget: null,
}
const INBOX: InboxPage = { items: [HELD], next: null, more: { commission: 0, commission_failed: 0, work_review: 0 } }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** What the hub answers each path with; anything else waits forever, as an event stream does. */
type Answers = Record<string, () => Response>
const HUB_ANSWERS: Answers = {
  [SNAPSHOT_PATH]: () => Response.json(SNAPSHOT),
  [AGENTS_PATH]: () => Response.json([]),
  [STATUS_PATH]: () => Response.json(STATUS),
  [INBOX_PATH]: () => Response.json(INBOX),
}
const MAIL_UNAVAILABLE: Answers = {
  [SNAPSHOT_PATH]: () => Response.json({ error: "mail_unavailable" }, { status: UNAVAILABLE }),
  [AGENTS_PATH]: () => Response.json([]),
  [STATUS_PATH]: () => Response.json(STATUS),
  [INBOX_PATH]: () => Response.json({ error: "mail_unavailable" }, { status: UNAVAILABLE }),
}

function hubStore(answers: Answers): AppStore {
  const stored = new Map([[DEVICE_TOKEN, "token"]])
  return createAppStore({
    fetch: async (requested) => answers[String(requested)]?.() ?? new Promise<Response>(() => undefined),
    storage: { getItem: (key) => stored.get(key) ?? null, setItem: (key, value) => void stored.set(key, value), removeItem: (key) => void stored.delete(key) },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

/** Lets every read the page started answer. */
const settled = () => act(async () => { for (let turn = 0; turn < 5; turn++) await new Promise((resolve) => setTimeout(resolve, 0)) })

async function mount(address: string, answers: Answers = HUB_ANSWERS): Promise<{ router: AppRouter; store: AppStore }> {
  const router = appRouter(createMemoryHistory({ initialEntries: [address] }))
  await router.load()
  const store = hubStore(answers)
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <ShellContext.Provider value={{} as Shell}>
          <TooltipProvider>
            <MessagingPage />
          </TooltipProvider>
        </ShellContext.Provider>
      </StoreContext.Provider>
    </RouterContextProvider>,
  ))
  await settled()
  return { router, store }
}

const byTestId = (id: string) => document.querySelector<HTMLElement>(`[data-testid="${id}"]`)
const shownView = () => byTestId("messaging")!.getAttribute("data-view")
const current = () => [...document.querySelectorAll('nav [aria-current="page"]')].map((tab) => tab.textContent)
const search = (router: AppRouter) => router.state.location.search as Record<string, unknown>

async function click(element: HTMLElement | null) {
  await act(async () => element!.click())
  await settled()
}

async function back(router: AppRouter) {
  await act(async () => {
    router.history.back()
    await router.load()
  })
  await settled()
}

test("when messaging is unavailable the page offers nothing to send", async () => {
  await mount("/hub/messaging", MAIL_UNAVAILABLE)

  expect(byTestId("messaging-unavailable")!.textContent).toBe(MESSAGING_UNAVAILABLE)
  expect(byTestId("messaging-compose")).toBeNull()
  expect(document.querySelector(`nav[aria-label]`)).toBeNull()
})

test("the page opens on the overview, saying when it last heard from the hub", async () => {
  await mount("/hub/messaging")

  expect(shownView()).toBe("overview")
  expect(current()).toEqual([VIEW_LABELS.overview])
  expect(byTestId("messaging-overview")).not.toBeNull()
  expect(byTestId("messaging-freshness")!.textContent).toBe(updatedText(1, 1))
  expect(byTestId("messaging-new-topic")!.textContent).toBe(NEW_TOPIC)
})

test("a view tab keeps the machine scope and leaves the last view's selection behind, and Back restores it", async () => {
  const { router } = await mount(`/hub/messaging?view=topics&node=${LAPTOP}&topic=ci.failures&status=archived`)
  expect(current()).toEqual([VIEW_LABELS.topics])

  await click(byTestId("messaging-view-participants"))
  expect(search(router)).toEqual({ view: "participants", node: LAPTOP })
  expect(shownView()).toBe("participants")
  expect(current()).toEqual([VIEW_LABELS.participants])

  await back(router)
  expect(search(router)).toEqual({ view: "topics", node: LAPTOP, topic: "ci.failures", status: "archived" })
  expect(shownView()).toBe("topics")
})

test("an overview count opens its view through the address, which Back leaves", async () => {
  const { router } = await mount("/hub/messaging")

  await click(byTestId("overview-unread"))
  expect(search(router)).toEqual({ view: "inbox", box: "messages" })
  expect(byTestId("messaging-inbox")!.getAttribute("data-box")).toBe("messages")

  await back(router)
  expect(shownView()).toBe("overview")
})

test("Inbox shows the review the quick Inbox holds, counts what waits on the owner, and switches to the owner's messages", async () => {
  const { router } = await mount("/hub/messaging?view=inbox")

  expect(byTestId("messaging-inbox")!.getAttribute("data-box")).toBe("review")
  expect(document.querySelector('[data-testid="inbox-section"][data-kind="held"]')).not.toBeNull()
  expect(byTestId("messaging-view-inbox")!.textContent).toBe(`${VIEW_LABELS.inbox}${INBOX.items.length}`)

  await click(byTestId("messaging-box-messages"))
  expect(search(router)).toEqual({ view: "inbox", box: "messages" })
  expect(document.querySelector('[data-testid="inbox-section"]')).toBeNull()

  await click(byTestId("messaging-box-review"))
  expect(search(router)).toEqual({ view: "inbox" })
})

test("an address naming a review kind shows that kind's own queue, and All reviews leaves it", async () => {
  const { router } = await mount("/hub/messaging?view=inbox&kind=held", { ...HUB_ANSWERS, [`${INBOX_PATH}?kinds=held`]: () => Response.json(INBOX) })

  expect(document.querySelector('[data-testid="inbox-section"][data-kind="held"]')).not.toBeNull()
  await click(byTestId("inbox-all-reviews"))
  expect(search(router)).toEqual({ view: "inbox" })
})

test("a node page's self scopes the page to the hub by its own id", async () => {
  await mount("/hub/messaging?node=self")

  expect(byTestId("messaging-scope")!.textContent).toBe(THIS_HUB)
  expect([...document.querySelectorAll('[data-testid="overview-machine"]')].map((row) => row.textContent)).toEqual([expect.stringContaining("hub")])
  expect(byTestId("messaging-unlisted")).toBeNull()
})

test("an address naming a machine the hub does not list says so, and offers every machine", async () => {
  const { router } = await mount("/hub/messaging?view=participants&node=node_gone")

  expect(byTestId("messaging-unlisted")!.textContent).toContain(UNLISTED_DETAIL)
  await click(byTestId("messaging-all-machines"))
  expect(search(router)).toEqual({ view: "participants" })
})

test("a first read that fails says why, and trying again shows the page", async () => {
  let fails = true
  await mount("/hub/messaging", { ...HUB_ANSWERS, [SNAPSHOT_PATH]: () => (fails ? new Response(READ_FAILED, { status: FAILED }) : Response.json(SNAPSHOT)) })
  expect(byTestId("messaging-error")!.textContent).toContain(READ_FAILED)

  fails = false
  await click(byTestId("messaging-retry"))
  expect(byTestId("messaging-overview")).not.toBeNull()
})

test("a read that fails after one answered keeps the page and says it is not current", async () => {
  let fails = false
  await mount("/hub/messaging", { ...HUB_ANSWERS, [SNAPSHOT_PATH]: () => (fails ? new Response(READ_FAILED, { status: FAILED }) : Response.json(SNAPSHOT)) })

  fails = true
  await click(byTestId("messaging-refresh"))
  expect(byTestId("messaging-overview")).not.toBeNull()
  expect(byTestId("messaging-freshness")!.textContent).toBe(NOT_CURRENT)
  expect(byTestId("messaging-stale")!.textContent).toContain(READ_FAILED)
})

test.each(["messaging-compose", "messaging-new-topic"])("%s opens its dialog over the page", async (button) => {
  await mount("/hub/messaging")

  await click(byTestId(button))
  expect(document.querySelector('[role="dialog"]')).not.toBeNull()
  expect(byTestId("messaging-overview")).not.toBeNull()
})
