import { afterEach, expect, test } from "bun:test"
import { PROTOCOL_VERSION } from "@agentclientprotocol/sdk"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { OBSERVE_FEATURE, SESSION_OBSERVE } from "@/acp/observe"
import { toolOutputSchema, type ToolOutput } from "@/acp/structured"
import { emptySession, reduce } from "@/chat/reducer"
import { fixedTranscript } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { EVENTS_PATH } from "@/events/stream"
import { COMMISSIONS_PATH, commissionPath, type CommissionView } from "@/inbox/api"
import { STATE_LABELS, UNTRUSTED } from "@/inbox/model"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import type { Fetch } from "@/store/shell"
import { TEST_PAGE } from "@/test/page"
import { runAt, sessionOf } from "@/test/transcript"
import { requestedIn } from "@/watch/requested"
import { MessageList } from "#web/chat/message-list"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { toastNotifier } from "#web/lib/toast"
import { opened, OwnerAgent, SESSION as CHAT_SESSION, until } from "#web/test/owner-agent"
import { CommissionCard, LIVE_WORK } from "#web/watch/commission-card"
import { REMOTE_COMMISSIONS } from "@/watch/presentation"
import { RemoteCommissions } from "#web/watch/remote-commissions"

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
const FINISHED: CommissionView = { ...VIEW, state: "completed", result: RESULT, live: undefined, watch: undefined }
const DONE: CommissionView = { ...FINISHED, id: OTHER }
const UNCLAIMED: CommissionView = { ...VIEW, state: "accepted", progress: null, live: undefined, watch: undefined }
const WORKER = VIEW.live!.session
const REPLY = "The linker flag was missing."
const TOOL_TITLE = "Read build.rs"
const CHANGED = 'event: inbox\ndata: {"version":1}\n\n'
const ENCODER = new TextEncoder()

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

/** A hub holding the commission as `view` says, whose page events stream tells its changes,
 * and whose assignee's session the agent serves to observers. */
class LiveHub {
  view: CommissionView
  readonly agent = new OwnerAgent()
  streams = 0
  /** How many observer sockets the page closed. */
  closed = 0
  private stream: ReadableStreamDefaultController<Uint8Array> | null = null

  constructor(view: CommissionView) {
    this.view = view
    this.agent.answers.initialize = { protocolVersion: PROTOCOL_VERSION, agentCapabilities: { _meta: { caudra: { features: [OBSERVE_FEATURE] } } } }
    this.agent.answers[SESSION_OBSERVE] = { sessionId: WORKER, live: true, commission: COMMISSION, spans: [] }
  }

  fetch: Fetch = async (input) => {
    const path = String(input)
    if (path === EVENTS_PATH) {
      this.streams++
      return new Response(new ReadableStream<Uint8Array>({ start: (opened) => void (this.stream = opened) }))
    }
    return path === commissionPath(COMMISSION) ? Response.json(this.view) : Response.json({ ticket: "ticket" })
  }

  changed() {
    this.stream!.enqueue(ENCODER.encode(CHANGED))
  }

  store(): AppStore {
    const store = createAppStore({
      page: TEST_PAGE,
      fetch: this.fetch,
      storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
      openSocket: async () => ({ ...this.agent.socket(), close: () => void this.closed++ }),
      notify: toastNotifier,
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
    store.getState().followEvents()
    return store
  }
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

const card = (container: HTMLElement) => container.querySelector<HTMLElement>(CARD)!
const toggle = (container: HTMLElement) => [...card(container).querySelectorAll<HTMLElement>("summary")].find((summary) => summary.textContent === LIVE_WORK)

test("a card shown before an agent claims the commission gains Watch once the hub says it changed", async () => {
  const hub = new LiveHub(UNCLAIMED)
  const store = hub.store()
  const container = mount(store, <CommissionCard id={COMMISSION} />)
  await rendered(() => card(container).getAttribute("data-state") === "accepted" && hub.streams === 1)
  expect(container.querySelector('[data-testid="watch-commission"]')).toBeNull()
  expect(toggle(container)).toBeUndefined()

  hub.view = VIEW
  act(() => hub.changed())
  await rendered(() => container.querySelector('[data-testid="watch-commission"]') !== null)

  expect(card(container).getAttribute("data-state")).toBe("in_progress")
  expect(toggle(container)).toBeDefined()
})

test("a report on the commission in the chat reads it again, so the card shows its state and latest word", async () => {
  const hub = new LiveHub(VIEW)
  const [store, agent] = await opened(hub.agent, undefined, hub.fetch)
  const container = mount(store, <CommissionCard id={COMMISSION} />)
  await rendered(() => card(container).getAttribute("data-state") === "in_progress")

  hub.view = FINISHED
  act(() => agent.push({
    method: "session/update",
    params: { sessionId: CHAT_SESSION, update: { sessionUpdate: "user_message_chunk", messageId: "msg_outcome", content: { type: "text", text: RESULT }, _meta: { caudra: { peerCommission: COMMISSION } } } },
  }))
  await rendered(() => card(container).getAttribute("data-state") === "completed")

  expect(container.querySelector('[data-testid="commission-latest"]')?.textContent).toBe(RESULT)
  expect(container.querySelector('[data-testid="watch-commission"]')).toBeNull()
})

test("live work opens under the card on one read-only connection, shows the assignee's messages and calls, and closes with it", async () => {
  const hub = new LiveHub(VIEW)
  const store = hub.store()
  const container = mount(store, <CommissionCard id={COMMISSION} />)
  await rendered(() => toggle(container) !== undefined)
  expect(card(container).textContent).toContain(UNTRUSTED)

  // Loaded ahead, as a lazy module that loads inside act only shows once act returns.
  await import("#web/watch/inline-work")
  await act(async () => toggle(container)!.click())
  await rendered(() => hub.agent.requests(SESSION_OBSERVE).length === 1)
  act(() => {
    hub.agent.push({ method: "session/update", params: { sessionId: WORKER, update: { sessionUpdate: "agent_message_chunk", messageId: "m1", content: { type: "text", text: REPLY } } } })
    hub.agent.push({ method: "session/update", params: { sessionId: WORKER, update: { sessionUpdate: "tool_call", toolCallId: "call_1", title: TOOL_TITLE, kind: "read", status: "completed" } } })
  })
  const transcript = () => card(container).querySelector('[data-testid="inline-transcript"]')
  await rendered(() => transcript()?.textContent?.includes(REPLY) === true && transcript()?.querySelector(".tool-header") != null)

  expect(hub.agent.requests(SESSION_OBSERVE)).toEqual([{ sessionId: WORKER, commission: COMMISSION }])
  expect(hub.agent.requests("initialize")).toHaveLength(1)
  expect(card(container).querySelector('[data-testid="guide-text"]')).not.toBeNull()
  expect(card(container).querySelector('[data-testid="watch-cancel"]')).not.toBeNull()
  expect(container.querySelector('[data-testid="composer"]')).toBeNull()

  await act(async () => toggle(container)!.click())
  await rendered(() => hub.closed === 1)
  expect(card(container).querySelector('[data-testid="inline-work"]')).toBeNull()
  expect(store.getState().inlineWatches).toEqual({})
})
