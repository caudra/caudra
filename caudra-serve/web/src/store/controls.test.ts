import { expect, test } from "bun:test"
import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"

import {
  CANCEL_FEATURE,
  CANCEL_STALE_TEXT,
  NATIVE_QUESTION,
  QUESTION_RESOLVED,
  QUEUE_CHANGED,
  QUEUE_LANES_FEATURE,
  QUEUE_LIST,
  QUEUE_STALE_TEXT,
  SESSION_BOUNDARY,
  SESSION_CANCEL,
  questionReply,
} from "@/acp/controls"
import type { AcpSocket } from "@/acp/socket"
import { controlsOf, createAppStore, sessionFeatures, type AppStore } from "@/store"

const SESSION = "s1"
const DIR = "/proj"
const RUN = 7
const NEXT_RUN = 8
const REVISION = 3
const FEATURES = [QUEUE_LANES_FEATURE, CANCEL_FEATURE]
const QUEUE_MOVE = "_caudra/queue/move"
const QUESTION_ID = "q-1"
const ASKED = 41
const PHONE = "Phone"
const SETTLE_TIMEOUT_MS = 2000

type Request = { id?: number | string; method: string; params: Record<string, unknown> }

function ownerQueue(revision: number) {
  return {
    revision,
    delivery: "separate",
    items: [{ id: 1, messageId: "m1", lane: "queue", controller: { id: "c1", label: PHONE }, summary: "next", editing: false }],
  }
}

/** An adopted owner's server, which answers each control as `answers` says. */
class OwnerAgent {
  received: Request[] = []
  replies: AnyMessage[] = []
  answers: Record<string, unknown> = {
    initialize: { protocolVersion: PROTOCOL_VERSION, agentCapabilities: {} },
    "session/new": { sessionId: SESSION, _meta: { caudra: { features: FEATURES } } },
    "session/load": { _meta: { caudra: { features: FEATURES } } },
    [QUEUE_LIST]: ownerQueue(REVISION),
  }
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
        if ("id" in message && request.method in this.answers) {
          this.controller.enqueue({ jsonrpc: "2.0", id: message.id, result: this.answers[request.method] } as AnyMessage)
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

async function until(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await new Promise((resolve) => setTimeout(resolve, 0))
  }
}

async function opened(agent = new OwnerAgent()): Promise<[AppStore, OwnerAgent]> {
  const store = createAppStore({
    fetch: async () => Response.json({ ticket: "ticket" }),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: async () => agent.socket(),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  await store.getState().newSession(DIR)
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  return [store, agent]
}

function notices(store: AppStore): string[] {
  return store.getState().sessions[SESSION].items.flatMap((item) => (item.type === "notice" ? [item.text] : []))
}

test("a session's own controls stand in for what its server lists", async () => {
  const [store] = await opened()

  expect(sessionFeatures(store.getState(), SESSION)).toEqual(FEATURES)
})

test("an owner's queue changes only forward", async () => {
  const [store, agent] = await opened()

  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...ownerQueue(REVISION + 1) } })
  await until(() => controlsOf(store.getState(), SESSION).queue?.revision === REVISION + 1)
  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...ownerQueue(REVISION) } })
  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...ownerQueue(REVISION + 2), items: [] } })
  await until(() => controlsOf(store.getState(), SESSION).queue?.revision === REVISION + 2)

  expect(controlsOf(store.getState(), SESSION).queue?.items).toEqual([])
})

test("a queue change sent at a stale revision shows the latest and says why", async () => {
  const [store, agent] = await opened()
  await store.getState().refreshQueue(SESSION)
  agent.answers[QUEUE_MOVE] = {
    outcome: { status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 },
    queue: ownerQueue(REVISION + 1),
  }

  const applied = await store.getState().changeOwnerQueue(SESSION, { kind: "move", id: 1, up: true })

  expect(applied).toBe(false)
  expect(agent.requests(QUEUE_MOVE)).toEqual([{ sessionId: SESSION, expectedRevision: REVISION, id: 1, up: true }])
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queue: { revision: REVISION + 1 }, notice: QUEUE_STALE_TEXT })
})

test("a cancel names the run the page last saw, and one that ended says so quietly", async () => {
  const [store, agent] = await opened()
  agent.answers[SESSION_CANCEL] = { _meta: { caudra: { cancel: { status: "stale", currentRunId: NEXT_RUN } } } }
  agent.push({
    method: "session/update",
    params: { sessionId: SESSION, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "hi" } }, _meta: { caudra: { runId: RUN } } },
  })
  await until(() => controlsOf(store.getState(), SESSION).runId === RUN)

  await store.getState().cancelRun(SESSION)

  expect(agent.requests(SESSION_CANCEL)).toEqual([{ sessionId: SESSION, _meta: { caudra: { runId: RUN } } }])
  expect(controlsOf(store.getState(), SESSION).notice).toBe(CANCEL_STALE_TEXT)
})

test("a prompt another controller sent carries its label", async () => {
  const [store, agent] = await opened()

  agent.push({
    method: "session/update",
    params: {
      sessionId: SESSION,
      update: { sessionUpdate: "user_message_chunk", messageId: "m9", content: { type: "text", text: "from the phone" } },
      _meta: { caudra: { controller: { id: "c1", label: PHONE } } },
    },
  })
  await until(() => store.getState().attributions[SESSION] !== undefined)

  expect(store.getState().attributions[SESSION]).toEqual({ m9: PHONE })
})

function question(id: number | string, requestId: string) {
  return {
    id,
    method: NATIVE_QUESTION,
    params: {
      sessionId: SESSION,
      question: { request_id: requestId, questions: [{ question: "Deploy?", header: "Deploy", options: [{ label: "Yes", description: "" }], multiple: false }] },
      subagentId: null,
    },
  }
}

test("a native question answered here replies its labels and announces nothing", async () => {
  const [store, agent] = await opened()
  agent.push(question(ASKED, QUESTION_ID))
  await until(() => store.getState().sessions[SESSION].asks.length === 1)
  const [ask] = store.getState().sessions[SESSION].asks

  store.getState().answer(ask.requestId, questionReply([["Yes"]]))
  await until(() => agent.replies.length === 1)
  agent.push({ method: QUESTION_RESOLVED, params: { sessionId: SESSION, requestId: QUESTION_ID, status: "answered", by: { controller: { label: "Web" } } } })
  agent.push({ method: QUESTION_RESOLVED, params: { sessionId: SESSION, requestId: "q-2", status: "answered", by: { controller: { label: PHONE } } } })
  await until(() => notices(store).length > 0)

  expect(ask).toMatchObject({ kind: "question", nativeId: QUESTION_ID })
  expect(agent.replies[0]).toMatchObject({ id: ASKED, result: { reply: '[["Yes"]]' } })
  expect(notices(store)).toEqual([`Question answered from ${PHONE}.`])
})

test("a boundary loads the session again", async () => {
  const [store, agent] = await opened()

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 4, epoch: 1, historyRevision: 2, runId: NEXT_RUN } })
  await until(() => agent.requests("session/load").length === 1)
  await until(() => store.getState().sessions[SESSION].readiness === "ready")

  expect(controlsOf(store.getState(), SESSION).runId).toBe(NEXT_RUN)
})
