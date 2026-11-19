import { expect, test } from "bun:test"
import { PROTOCOL_VERSION } from "@agentclientprotocol/sdk"

import { COMMISSION_SPAN, OBSERVE_FEATURE, SESSION_OBSERVE } from "@/acp/observe"
import { itemsOf } from "@/chat/reducer"
import { commissionPath, InboxRefused, REVISION_CONFLICT, type CommissionView } from "@/inbox/api"
import { SELF_NODE } from "@/lib/node"
import { createAppStore, type AppStore } from "@/store"
import type { TokenStorage } from "@/store/shell"
import { TEST_PAGE } from "@/test/page"
import { spanText } from "@/watch/machine"
import { toastNotifier } from "#web/lib/toast"
import { OwnerAgent, until } from "#web/test/owner-agent"

const COMMISSION = "com_01"
const SESSION = "worker-session"
const HUB = "hub-box"
const REPLY = "Found it."
const CONFLICT = 409
const CONFLICT_DETAIL = "The commission changed since it was read"
const GUIDANCE = "Leave the lockfile alone"
const NO_STORAGE: TokenStorage = { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }
const OBSERVER_METHODS = new Set(["initialize", SESSION_OBSERVE])

function commission(revision: number, change: Partial<CommissionView> = {}): CommissionView {
  return {
    id: COMMISSION, requester: "req", assignee: "asg", state: "in_progress", approval: "none", deadline_ms: null,
    result: null, reason: null, progress: null, revision, created_ms: 1, updated_ms: 2, text: "Fix the build",
    requester_alias: "lead", assignee_alias: "fixer", notes: [],
    live: { session: SESSION, node: "hub", attempt: 1, claimed_ms: 2 },
    watch: { node: SELF_NODE, machine: HUB },
    ...change,
  }
}

/** A hub holding the commission at `held.revision`, which refuses any change sent at another one. */
class Hub {
  held = commission(3)
  posted: { path: string; body: Record<string, unknown> }[] = []
  readonly agent = new OwnerAgent()

  constructor() {
    this.agent.answers.initialize = { protocolVersion: PROTOCOL_VERSION, agentCapabilities: { _meta: { caudra: { features: [OBSERVE_FEATURE] } } } }
    this.agent.answers[SESSION_OBSERVE] = { sessionId: SESSION, live: true, commission: COMMISSION, spans: [] }
  }

  fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const path = String(input)
    if (path === commissionPath(COMMISSION)) return Response.json(this.held)
    if (init?.method !== "POST" || !path.startsWith(commissionPath(COMMISSION))) return Response.json({ ticket: "ticket" })
    const body = JSON.parse(String(init.body)) as Record<string, unknown>
    this.posted.push({ path, body })
    if (body.revision !== this.held.revision) return Response.json({ reason: REVISION_CONFLICT, detail: CONFLICT_DETAIL }, { status: CONFLICT })
    if (path === commissionPath(COMMISSION, "cancel")) {
      this.held = commission(this.held.revision + 1, { state: "cancelled" })
      return Response.json(this.held)
    }
    this.held = commission(this.held.revision + 1)
    return Response.json({ commission: this.held, note: { seq: 1, kind: "guidance", author: null, body: body.text, created_ms: 3 } })
  }

  store(): AppStore {
    return createAppStore({
      page: TEST_PAGE,
      fetch: this.fetch,
      storage: NO_STORAGE,
      openSocket: async () => this.agent.socket(),
      notify: toastNotifier,
      route: { read: () => null, write: () => undefined },
      schedule: (flush) => queueMicrotask(flush),
      newPromptId: () => crypto.randomUUID(),
      setTimeout: () => () => undefined,
    })
  }
}

async function watching(hub = new Hub()): Promise<[AppStore, Hub]> {
  const store = hub.store()
  store.getState().watchCommission(COMMISSION)
  await until(() => store.getState().watching?.availability.kind === "live")
  return [store, hub]
}

function texts(store: AppStore): string[] {
  return itemsOf(store.getState().watching!.transcript).flatMap((item) => (item.type === "message" || item.type === "notice" ? [item.text] : []))
}

test("the live view observes the commission on a connection that only initializes and observes", async () => {
  const [store, hub] = await watching()
  hub.agent.push({ method: "session/update", params: { sessionId: SESSION, update: { sessionUpdate: "agent_message_chunk", messageId: "m1", content: { type: "text", text: REPLY } } } })
  const span = { sessionId: SESSION, commission: COMMISSION, attempt: 1, kind: "finish", atMs: 4 } as const
  hub.agent.push({ method: COMMISSION_SPAN, params: span })
  await until(() => texts(store).length === 2)

  expect(texts(store)).toEqual([REPLY, spanText(span)])
  expect(hub.agent.requests(SESSION_OBSERVE)).toEqual([{ sessionId: SESSION, commission: COMMISSION }])
  store.getState().scopeWatch("whole")
  await until(() => hub.agent.requests(SESSION_OBSERVE).length === 2)
  expect(hub.agent.requests(SESSION_OBSERVE)[1]).toEqual({ sessionId: SESSION })
  expect(hub.agent.received.every((request) => OBSERVER_METHODS.has(request.method))).toBe(true)
})

test("guidance at a stale revision shows the hub's refusal and reads the commission again", async () => {
  const [store, hub] = await watching()
  const read = store.getState().watching!.view!
  hub.held = commission(read.revision + 1)

  const sent = store.getState().guideCommission(read, { text: GUIDANCE, interrupt: true })
  await expect(sent).rejects.toThrow(CONFLICT_DETAIL)
  expect(await sent.catch((error: unknown) => (error as InboxRefused).reason)).toBe(REVISION_CONFLICT)
  await until(() => store.getState().watching?.view?.revision === hub.held.revision)

  await store.getState().guideCommission(store.getState().watching!.view!, { text: GUIDANCE, interrupt: true })
  expect(hub.posted.map(({ body }) => body)).toEqual([
    { text: GUIDANCE, interrupt: true, revision: read.revision },
    { text: GUIDANCE, interrupt: true, revision: hub.held.revision - 1 },
  ])
})

test("a cancel at a stale revision is refused, and the view keeps the hub's latest word", async () => {
  const [store, hub] = await watching()
  const read = store.getState().watching!.view!
  hub.held = commission(read.revision + 1, { progress: "half done" })

  await expect(store.getState().decideCommission(read, "cancel", "not needed")).rejects.toThrow(CONFLICT_DETAIL)
  await until(() => store.getState().watching?.view?.progress === "half done")

  const cancelled = await store.getState().decideCommission(store.getState().watching!.view!, "cancel", "not needed")
  expect(cancelled.state).toBe("cancelled")
  await until(() => store.getState().watching?.view?.state === "cancelled")
  expect(store.getState().watching?.availability.kind).toBe("live")
})

test("closing the view leaves the commission alone", async () => {
  const [store, hub] = await watching()
  store.getState().closeWatch()
  expect(store.getState().watching).toBeNull()
  expect(hub.posted).toEqual([])
})
