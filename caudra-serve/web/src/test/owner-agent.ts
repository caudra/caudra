import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"

import { TEST_PAGE } from "@/test/page"
import { CANCEL_FEATURE, COMPACT_FEATURE, QUEUE_LANES_FEATURE, QUEUE_LIST, type OwnerQueue } from "@/acp/controls"
import type { AcpSocket } from "@/acp/socket"
import { createAppStore, type AppStore } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"
import { itemsOf } from "@/chat/reducer"
import { toastNotifier } from "#web/lib/toast"

export const SESSION = "s1"
export const REVISION = 3
export const FEATURES = [QUEUE_LANES_FEATURE, CANCEL_FEATURE, COMPACT_FEATURE]
export const PHONE = "Phone"
export const HEADLESS_SESSION_FEATURES_EXCLUDE_CONTROLS_ITS_GATE_REFUSES = [
  "session/rename",
  "session/rewind",
  "session/compact",
  "queue",
  "queue/messageId",
  "session/fork",
  "session/retry",
  "session/cancel",
]
export const ADOPTION_DOES_NOT_ADVERTISE_A_FORK_WITHOUT_OWNER_HANDOFF = [
  "workflow",
  "automation",
  "goal",
  "autopilot",
  "session/revert",
  "session/unrevert",
  "session/liveSwitch",
  "session/retryNow",
  "session/compact",
  "session/cancel",
  "queue/lanes",
  "btw/tasks",
]
const DIR = "/proj"
const QUEUE_PLACE = "_caudra/queue/place"
const SETTLE_TIMEOUT_MS = 2000
const NO_STORAGE: TokenStorage = { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }

type Request = { id?: number | string; method: string; params: Record<string, unknown> }

export function adoptedListing(revision: number) {
  return {
    revision,
    delivery: "separate",
    items: [{ id: 1, messageId: "m1", lane: "queue", controller: { id: "c1", label: PHONE }, summary: "next", editing: false }],
  }
}

/** An adopted owner's server, which answers each control as `answers` says:
 * a value, or a function of the request's params for an answer that changes. */
export class OwnerAgent {
  received: Request[] = []
  replies: AnyMessage[] = []
  answers: Record<string, unknown> = {
    initialize: { protocolVersion: PROTOCOL_VERSION, agentCapabilities: {} },
    "session/new": { sessionId: SESSION, _meta: { caudra: { features: FEATURES } } },
    "session/load": { _meta: { caudra: { features: FEATURES } } },
    [QUEUE_LIST]: adoptedListing(REVISION),
  }
  /** The error each method fails with, as the owner refuses it. */
  refusals: Record<string, { code: number; message: string; data?: unknown }> = {}
  private controller!: ReadableStreamDefaultController<AnyMessage>

  socket(): AcpSocket {
    const readable = new ReadableStream<AnyMessage>({ start: (opened) => void (this.controller = opened) })
    const writable = new WritableStream<AnyMessage>({
      write: (message) => {
        if (!("method" in message)) {
          this.replies.push(message)
          return
        }
        const request = message as Request
        this.received.push(request)
        if ("id" in message && request.method in this.refusals) {
          this.controller.enqueue({ jsonrpc: "2.0", id: message.id, error: this.refusals[request.method] } as AnyMessage)
        } else if ("id" in message && request.method in this.answers) {
          const answer = this.answers[request.method]
          const result = typeof answer === "function" ? answer(request.params) : answer
          this.controller.enqueue({ jsonrpc: "2.0", id: message.id, result } as AnyMessage)
        }
      },
    })
    return { stream: { readable, writable }, closed: new Promise(() => undefined), close: () => undefined }
  }

  push(message: Record<string, unknown>) {
    this.controller.enqueue({ jsonrpc: "2.0", ...message } as AnyMessage)
  }

  requests(method: string): Record<string, unknown>[] {
    return this.received.filter((request) => request.method === method).map((request) => request.params)
  }
}

/** An owner whose session lists `features`. */
export function listing(features: string[]): OwnerAgent {
  const agent = new OwnerAgent()
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features } } }
  agent.answers["session/load"] = { _meta: { caudra: { features } } }
  return agent
}

type PlaceParams = { expectedRevision: number; id: number; before: number | null }

/** Makes `agent` an owner that holds `start` and places entries as asked,
 * answering stale to a revision it moved past and refusing the places `refuses` picks. */
export function placing(agent: OwnerAgent, start: OwnerQueue, refuses = (_: PlaceParams) => false) {
  let held = start
  agent.answers[QUEUE_PLACE] = (params: PlaceParams) => {
    if (params.expectedRevision !== held.revision)
      return { outcome: { status: "stale", expectedRevision: params.expectedRevision, actualRevision: held.revision }, queue: held }
    if (refuses(params)) return { outcome: { status: "notApplied", reason: "crossesCompact" }, queue: held }
    const entry = held.items.find((item) => item.id === params.id)!
    const items = held.items.filter((item) => item !== entry)
    items.splice(params.before === null ? items.length : items.findIndex((item) => item.id === params.before), 0, entry)
    held = { ...held, revision: held.revision + 1, items }
    return { outcome: { status: "applied" }, queue: held }
  }
}

export async function until(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await new Promise((resolve) => setTimeout(resolve, 0))
  }
}

export async function opened(agent = new OwnerAgent(), storage: TokenStorage = NO_STORAGE, fetch: Fetch = async () => Response.json({ ticket: "ticket" })): Promise<[AppStore, OwnerAgent]> {
  const store = createAppStore({
    page: TEST_PAGE,
    fetch,
    storage,
    openSocket: async () => agent.socket(),
    notify: toastNotifier,
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  await store.getState().newSession(DIR)
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  return [store, agent]
}

export function notices(store: AppStore): string[] {
  return itemsOf(store.getState().sessions[SESSION]).flatMap((item) => (item.type === "notice" ? [item.text] : []))
}
