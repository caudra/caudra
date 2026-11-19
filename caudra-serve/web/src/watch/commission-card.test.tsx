import { afterEach, expect, test } from "bun:test"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { toolOutputSchema, type ToolOutput } from "@/acp/structured"
import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { COMMISSIONS_PATH, commissionPath, type CommissionView } from "@/inbox/api"
import { STATE_LABELS } from "@/inbox/model"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { TEST_PAGE } from "@/test/page"
import { runAt, sessionOf } from "@/test/transcript"
import { requestedIn } from "@/watch/requested"
import { MessageList } from "#web/chat/message-list"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { toastNotifier } from "#web/lib/toast"
import { until } from "#web/test/owner-agent"
import { REMOTE_COMMISSIONS, RemoteCommissions } from "#web/watch/remote-commissions"

const COMMISSION = "com_01"
const OTHER = "com_02"
const SESSION = "planner"
const ASSIGNEE = "agt_builder"
const REQUESTER_ALIAS = "lead"
const HUB = "studio"
const PROGRESS = "Two of five tests pass"
const RESULT = "Linker step fixed"
const CARD = '[data-testid="commission-card"]'
const SETTLE_STEPS = 20
/** A commission tool output as the agent stores it, with the fields the hub routes by. */
const STORED = {
  Peers: {
    kind: "commission",
    commission: {
      id: COMMISSION, requester: "agt_planner", requester_route: "route", assignee: ASSIGNEE, key: "k", state: "in_progress",
      approval: "none", deadline_ms: null, chain: null, result: null, evidence: [], reason: null, progress: PROGRESS, revision: 2,
      mail_row: 4, work: "w", created_ms: 1, updated_ms: 2,
      live: { route: "r", session: "worker", node: "hub", generation: "g", attempt: 1, claimed_ms: 2 },
    },
    receipt: null,
    alias: REQUESTER_ALIAS,
  },
}
const VIEW: CommissionView = {
  id: COMMISSION, requester: "agt_planner", assignee: ASSIGNEE, state: "in_progress", approval: "none", deadline_ms: null,
  result: null, reason: null, progress: PROGRESS, revision: 2, created_ms: 1, updated_ms: 2, text: "Fix the linker",
  requester_alias: REQUESTER_ALIAS, assignee_alias: "builder", notes: [],
  live: { session: "worker", node: "hub", attempt: 1, claimed_ms: 2 },
  watch: { node: SELF_NODE, machine: HUB },
}
const DONE: CommissionView = { ...VIEW, id: OTHER, state: "completed", result: RESULT, live: undefined, watch: undefined }

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function hubStore(answers: Record<string, unknown>): AppStore {
  return createAppStore({
    page: TEST_PAGE,
    fetch: async (input: RequestInfo | URL) => {
      const path = String(input)
      return path in answers ? Response.json(answers[path]) : Response.json({ reason: "commission_not_found" }, { status: 404 })
    },
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    notify: toastNotifier,
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
}

function mount(store: AppStore, node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<StoreContext.Provider value={store}>{node}</StoreContext.Provider>))
  return container
}

function commissionCall(output: ToolOutput): ToolItem {
  return {
    type: "tool", key: "tool:commission", id: "commission", early: null,
    call: { title: "commission", toolName: "commission", kind: null, ...runAt("completed"), content: [], rawInput: null, rawOutput: null, subagentId: null, structured: { output } },
  }
}

/** Lets the page draw until `check` holds, as state set outside a render arrives. */
async function rendered(check: () => boolean) {
  for (let step = 0; step < SETTLE_STEPS && !check(); step++) await act(async () => undefined)
  expect(check()).toBe(true)
}

const output = (): ToolOutput => toolOutputSchema.parse(STORED)

test("a commission tool call shows its assignee on the machine it runs on, its state and latest word, and opens the live view", async () => {
  const store = hubStore({ [commissionPath(COMMISSION)]: VIEW })
  const container = mount(store, <OutputBody output={output()} scope="commission" />)
  await act(() => until(() => container.querySelector('[data-testid="commission-assignee"]')?.textContent === "@builder on studio"))

  const card = container.querySelector(CARD)!
  expect(card.textContent).toContain(STATE_LABELS.in_progress)
  expect(card.querySelector('[data-testid="commission-latest"]')?.textContent).toBe(PROGRESS)
  await act(async () => card.querySelector<HTMLElement>('[data-testid="watch-commission"]')!.click())
  expect(store.getState().watching?.commission).toBe(COMMISSION)
})

test("a commission the hub cannot read shows what the tool saw", async () => {
  const store = hubStore({})
  const container = mount(store, <OutputBody output={output()} scope="commission" />)
  await act(async () => undefined)

  expect(container.querySelector('[data-testid="commission-assignee"]')?.textContent).toBe(ASSIGNEE)
  expect(container.querySelector('[data-testid="commission-latest"]')?.textContent).toBe(PROGRESS)
  expect(container.querySelector('[data-testid="watch-commission"]')).not.toBeNull()
})

test("the session's commissions are read by the name it requested them under", () => {
  expect(requestedIn([commissionCall(output())])).toEqual({ requester: REQUESTER_ALIAS, ids: [COMMISSION] })
  expect(requestedIn([])).toEqual({ requester: null, ids: [] })
})

test("the Tasks panel lists every commission the session requested, the finished ones without Watch", async () => {
  const store = hubStore({ [`${COMMISSIONS_PATH}?requester=${REQUESTER_ALIAS}`]: { items: [DONE, VIEW], next: null } })
  act(() => store.setState({ sessions: { [SESSION]: sessionOf([commissionCall(output())], SESSION) } }))
  const container = mount(store, <RemoteCommissions sessionId={SESSION} />)
  await rendered(() => container.querySelectorAll(CARD).length === 2)

  expect(container.querySelector("h3")?.textContent).toBe(REMOTE_COMMISSIONS)
  const [done, running] = [...container.querySelectorAll(CARD)]
  expect(done.getAttribute("data-state")).toBe("completed")
  expect(done.querySelector('[data-testid="commission-latest"]')?.textContent).toBe(RESULT)
  expect(done.querySelector('[data-testid="watch-commission"]')).toBeNull()
  expect(running.querySelector('[data-testid="watch-commission"]')).not.toBeNull()
})

test("a session that requested no commission shows no remote section", () => {
  const store = hubStore({})
  act(() => store.setState({ sessions: { [SESSION]: sessionOf([], SESSION) } }))
  const container = mount(store, <RemoteCommissions sessionId={SESSION} />)

  expect(container.querySelector('[data-testid="remote-commissions"]')).toBeNull()
})

test("a report from the assignee shows the commission's card under it, and Watch opens the live view", async () => {
  const store = hubStore({ [commissionPath(COMMISSION)]: VIEW })
  const reported = reduce(emptySession(SESSION, null), [{
    type: "update",
    update: { sessionUpdate: "user_message_chunk", messageId: "msg_report", content: { type: "text", text: PROGRESS }, _meta: { caudra: { peerCommission: COMMISSION } } },
  }])
  const container = mount(store, <MessageList transcript={fixedTranscript(reported)} />)
  await rendered(() => container.querySelector('[data-testid="user-message"] [data-testid="watch-commission"]') !== null)

  const report = container.querySelector('[data-testid="user-message"]')!
  expect(report.querySelector(CARD)?.getAttribute("data-state")).toBe("in_progress")
  await act(async () => report.querySelector<HTMLElement>('[data-testid="watch-commission"]')!.click())
  expect(store.getState().watching?.commission).toBe(COMMISSION)
})
