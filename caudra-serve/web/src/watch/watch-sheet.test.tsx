import { afterEach, expect, test } from "bun:test"
import { PROTOCOL_VERSION } from "@agentclientprotocol/sdk"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { COMMISSION_SPAN, OBSERVE_FEATURE, SESSION_OBSERVE } from "@/acp/observe"
import { commissionPath, REVISION_CONFLICT, type CommissionView } from "@/inbox/api"
import { remoteTitle } from "@/inbox/model"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"
import { NOT_CLAIMED, spanText, unavailableText } from "@/watch/machine"
import { OwnerAgent, until } from "#web/test/owner-agent"
import { toastNotifier } from "#web/lib/toast"
import { SHOW_COMMISSION, SHOW_WHOLE } from "@/watch/presentation"
import { WatchSheet } from "#web/watch/watch-sheet"

const COMMISSION = "com_01"
const SESSION = "worker-session"
const HUB = "studio"
const NOTE = "Halfway through the failing tests"
const REASON = "Not needed any more"
const CONFLICT = 409
const CONFLICT_DETAIL = "The commission changed since it was read; show it again and retry"
const RUNNING: CommissionView = {
  id: COMMISSION, requester: "req", assignee: "asg", state: "in_progress", approval: "none", deadline_ms: null,
  result: null, reason: null, progress: null, revision: 3, created_ms: 1, updated_ms: 2, text: "Fix the build",
  requester_alias: "lead", assignee_alias: "fixer", notes: [{ seq: 1, kind: "progress", author: "asg", body: NOTE, created_ms: 2 }],
  live: { session: SESSION, node: "hub", attempt: 1, claimed_ms: 2 },
  watch: { node: SELF_NODE, machine: HUB },
}
const UNCLAIMED: CommissionView = { ...RUNNING, state: "accepted", live: undefined, watch: undefined }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function hub(view: CommissionView, cancelled: Response | null = null) {
  const agent = new OwnerAgent()
  agent.answers.initialize = { protocolVersion: PROTOCOL_VERSION, agentCapabilities: { _meta: { caudra: { features: [OBSERVE_FEATURE] } } } }
  agent.answers[SESSION_OBSERVE] = { sessionId: SESSION, live: true, commission: COMMISSION, spans: [] }
  const posted: string[] = []
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
      const path = String(input)
      if (path === commissionPath(COMMISSION)) return Response.json(view)
      if (init?.method === "POST" && path.startsWith(commissionPath(COMMISSION))) {
        posted.push(path)
        return cancelled ?? Response.json({ ...view, state: "cancelled" })
      }
      return Response.json({ ticket: "ticket" })
    },
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: async () => agent.socket(),
    notify: toastNotifier,
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}>{<WatchSheet />}</StoreContext.Provider>))
  return { store, agent, posted }
}

function byTestId(id: string): HTMLElement | null {
  return document.querySelector(`[data-testid="${id}"]`)
}

async function settle(store: AppStore, check: (store: AppStore) => boolean) {
  await act(() => until(() => check(store)))
}

async function click(id: string) {
  await act(async () => byTestId(id)!.click())
}

test("the live view says whose untrusted output it shows, and appends the session's work as it arrives", async () => {
  const { store, agent } = hub(RUNNING)
  act(() => store.getState().watchCommission(COMMISSION))
  await settle(store, (shown) => shown.getState().watching?.availability.kind === "live")

  expect(byTestId("watch-title")?.textContent).toBe(remoteTitle(RUNNING, HUB))
  expect(byTestId("watch-notes")?.textContent).toContain(NOTE)
  const span = { sessionId: SESSION, commission: COMMISSION, attempt: 1, kind: "claim", atMs: 3 } as const
  act(() => agent.push({ method: COMMISSION_SPAN, params: span }))
  await act(() => until(() => byTestId("watch-transcript")?.textContent?.includes(spanText(span)) === true))
  expect(byTestId("guide-text")).not.toBeNull()
})

test("show whole conversation observes the session again without the commission", async () => {
  const { store, agent } = hub(RUNNING)
  act(() => store.getState().watchCommission(COMMISSION))
  await settle(store, (shown) => shown.getState().watching?.availability.kind === "live")

  expect(byTestId("watch-scope")?.textContent).toBe(SHOW_WHOLE)
  await click("watch-scope")
  await act(() => until(() => agent.requests(SESSION_OBSERVE).length === 2))

  expect(agent.requests(SESSION_OBSERVE)).toEqual([{ sessionId: SESSION, commission: COMMISSION }, { sessionId: SESSION }])
  expect(byTestId("watch-scope")?.textContent).toBe(SHOW_COMMISSION)
})

test("a commission no machine started yet says why there is no live view, and still shows the hub's word", async () => {
  const { store } = hub(UNCLAIMED)
  act(() => store.getState().watchCommission(COMMISSION))
  await settle(store, (shown) => shown.getState().watching?.availability.kind === "unavailable")

  expect(byTestId("watch-availability")?.textContent).toBe(unavailableText(NOT_CLAIMED))
  expect(byTestId("watch-notes")?.textContent).toContain(NOTE)
  expect(byTestId("watch-scope")).toBeNull()
  expect(byTestId("guide-text")).not.toBeNull()
})

test("a cancel the hub refuses as stale shows its words plainly", async () => {
  const { store, posted } = hub(RUNNING, Response.json({ reason: REVISION_CONFLICT, detail: CONFLICT_DETAIL }, { status: CONFLICT }))
  act(() => store.getState().watchCommission(COMMISSION))
  await settle(store, (shown) => shown.getState().watching?.view !== null)

  await click("watch-cancel")
  const reason = byTestId("commission-reason") as HTMLTextAreaElement
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(reason, REASON)
    reason.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click("confirm-commission")
  await act(() => until(() => byTestId("watch-said") !== null))

  expect(posted).toEqual([commissionPath(COMMISSION, "cancel")])
  expect(byTestId("watch-said")?.textContent).toBe(CONFLICT_DETAIL)
})

test("closing the live view leaves the commission alone", async () => {
  const { store, posted } = hub(RUNNING)
  act(() => store.getState().watchCommission(COMMISSION))
  await settle(store, (shown) => shown.getState().watching?.availability.kind === "live")

  act(() => store.getState().closeWatch())

  expect(byTestId("watch-view")).toBeNull()
  expect(posted).toEqual([])
})
