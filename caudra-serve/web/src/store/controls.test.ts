import { expect, test } from "bun:test"
import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import {
  CANCEL_FEATURE,
  CANCEL_IDLE_TEXT,
  CANCEL_STALE_TEXT,
  COMPACT_FEATURE,
  COMPACT_PROMPT,
  NATIVE_QUESTION,
  QUESTION_RESOLVED,
  QUEUE_CHANGED,
  QUEUE_EDITING_TEXT,
  QUEUE_LANES_FEATURE,
  QUEUE_LIST,
  QUEUE_STALE_TEXT,
  SESSION_BOUNDARY,
  SESSION_CANCEL,
  questionReply,
} from "@/acp/controls"
import type { AcpSocket } from "@/acp/socket"
import { EDITING_TEXT } from "@/composer/lanes"
import { OwnerQueue } from "@/composer/owner-queue"
import { controlsOf, createAppStore, sessionFeatures, StoreContext, type AppStore } from "@/store"

const SESSION = "s1"
const DIR = "/proj"
const RUN = 7
const NEXT_RUN = 8
const REVISION = 3
const FEATURES = [QUEUE_LANES_FEATURE, CANCEL_FEATURE, COMPACT_FEATURE]
const QUEUE_MOVE = "_caudra/queue/move"
const QUESTION_ID = "q-1"
const ASKED = 41
const PHONE = "Phone"
const SETTLE_TIMEOUT_MS = 2000
const PLAIN_CANCEL = "session/cancel"
const HALF_WRITTEN = "half written"
const CANCEL_REQUEST = "$/cancel_request"
const ANSWERED_IN_TUI = "Question answered in the TUI."
const CLOSED_UNANSWERED = "Question closed without an answer."
const CANCELLATION_REPORTS_THE_OWNER_RECEIPT_AS_SUCCESS = {
  stale: { status: "stale", currentRunId: NEXT_RUN },
  idle: { status: "idle" },
}

type Request = { id?: number | string; method: string; params: Record<string, unknown> }

function adoptedListing(revision: number) {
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
    [QUEUE_LIST]: adoptedListing(REVISION),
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

  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...adoptedListing(REVISION + 1) } })
  await until(() => controlsOf(store.getState(), SESSION).queue?.revision === REVISION + 1)
  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...adoptedListing(REVISION) } })
  agent.push({ method: QUEUE_CHANGED, params: { sessionId: SESSION, ...adoptedListing(REVISION + 2), items: [] } })
  await until(() => controlsOf(store.getState(), SESSION).queue?.revision === REVISION + 2)

  expect(controlsOf(store.getState(), SESSION).queue?.items).toEqual([])
})

test.each([
  ["stale", { status: "stale", expectedRevision: REVISION, actualRevision: REVISION + 1 }, QUEUE_STALE_TEXT],
  ["beingEdited", { status: "notApplied", reason: "beingEdited", id: 1 }, QUEUE_EDITING_TEXT],
])("a queue change the owner answers %s shows the latest and says why", async (_, outcome, text) => {
  const [store, agent] = await opened()
  await store.getState().refreshQueue(SESSION)
  agent.answers[QUEUE_MOVE] = { outcome, queue: adoptedListing(REVISION + 1) }

  const applied = await store.getState().changeOwnerQueue(SESSION, { kind: "move", id: 1, up: true })

  expect(applied).toBe(false)
  expect(agent.requests(QUEUE_MOVE)).toEqual([{ sessionId: SESSION, expectedRevision: REVISION, id: 1, up: true }])
  expect(controlsOf(store.getState(), SESSION)).toMatchObject({ queue: { revision: REVISION + 1 }, queueNotice: text })
})

function runUpdate(runId: number) {
  return {
    method: "session/update",
    params: { sessionId: SESSION, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "hi" } }, _meta: { caudra: { runId } } },
  }
}

test.each([
  ["stale", CANCEL_STALE_TEXT],
  ["idle", CANCEL_IDLE_TEXT],
] as const)("stop names the run the page last saw, and says quietly when the owner answers %s", async (status, text) => {
  const [store, agent] = await opened()
  agent.answers[SESSION_CANCEL] = { _meta: { caudra: { cancel: CANCELLATION_REPORTS_THE_OWNER_RECEIPT_AS_SUCCESS[status] } } }
  agent.push(runUpdate(RUN))
  await until(() => controlsOf(store.getState(), SESSION).runId === RUN)

  store.getState().stop()
  await until(() => notices(store).length > 0)

  expect(agent.requests(SESSION_CANCEL)).toEqual([{ sessionId: SESSION, _meta: { caudra: { runId: RUN } } }])
  expect(agent.requests(PLAIN_CANCEL)).toEqual([])
  expect(notices(store)).toEqual([text])
  expect(store.getState().chatError).toBeNull()
})

test("stop in a session that fences no cancel cancels whatever runs", async () => {
  const agent = new OwnerAgent()
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features: [QUEUE_LANES_FEATURE] } } }
  const [store] = await opened(agent)

  store.getState().stop()
  await until(() => agent.requests(PLAIN_CANCEL).length === 1)

  expect(agent.requests(SESSION_CANCEL)).toEqual([])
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

test.each([
  ["answered", "user", ANSWERED_IN_TUI],
  ["closed", null, CLOSED_UNANSWERED],
] as const)("a native question resolved as %s in the TUI closes its card and says so without the value", async (status, by, text) => {
  const [store, agent] = await opened()
  agent.push(question(ASKED, QUESTION_ID))
  await until(() => store.getState().sessions[SESSION].asks.length === 1)

  agent.push({ method: CANCEL_REQUEST, params: { requestId: ASKED } })
  agent.push({ method: QUESTION_RESOLVED, params: { sessionId: SESSION, requestId: QUESTION_ID, status, by } })
  await until(() => notices(store).length > 0)

  expect(store.getState().sessions[SESSION].asks).toEqual([])
  expect(notices(store)).toEqual([text])
})

test("a boundary mutes controls, loads the session again, and keeps the draft", async () => {
  const [store, agent] = await opened()
  store.getState().setDraft(SESSION, draft(HALF_WRITTEN))
  agent.answers["session/load"] = { _meta: { caudra: { features: [QUEUE_LANES_FEATURE] } } }
  const seen = new Set<string>()
  store.subscribe((state) => void seen.add(state.sessions[SESSION].readiness))

  agent.push({ method: SESSION_BOUNDARY, params: { sessionId: SESSION, sequence: 4, epoch: 1, historyRevision: 2, runId: NEXT_RUN } })
  await until(() => agent.requests("session/load").length === 1)
  await until(() => store.getState().sessions[SESSION].readiness === "ready")

  expect(seen).toContain("loading")
  expect(controlsOf(store.getState(), SESSION).runId).toBe(NEXT_RUN)
  expect(sessionFeatures(store.getState(), SESSION)).toEqual([QUEUE_LANES_FEATURE])
  expect(store.getState().drafts[SESSION]).toEqual(draft(HALF_WRITTEN))
})

function draft(text: string) {
  return { text, attachments: [] }
}

function prompts(agent: OwnerAgent) {
  return agent.requests("session/prompt").map((params) => ({
    text: (params.prompt as { text: string }[])[0].text,
    delivery: (params._meta as { caudra: { delivery?: string } }).caudra.delivery,
  }))
}

test.each(["interrupt", "queue"] as const)("a prompt sent to %p while a run goes says so", async (delivery) => {
  const [store, agent] = await opened()
  store.getState().submitDraft(SESSION, draft("first"), "queue")

  expect(store.getState().submitDraft(SESSION, draft("next"), delivery)).toBe(true)
  await until(() => prompts(agent).length === 2)

  expect(prompts(agent)[1]).toEqual({ text: "next", delivery })
})

test.each([
  [FEATURES, true],
  [[QUEUE_LANES_FEATURE], false],
])("/compact while a run goes with controls %p waits in the queue: %p", async (features, queued) => {
  const agent = new OwnerAgent()
  agent.answers["session/new"] = { sessionId: SESSION, _meta: { caudra: { features } } }
  const [store] = await opened(agent)
  store.getState().submitDraft(SESSION, draft("first"), "queue")

  expect(store.getState().submitDraft(SESSION, draft(COMPACT_PROMPT), "queue")).toBe(queued)
})

test("the owner's queue shows each lane, who queued each prompt, and an entry open in the TUI", async () => {
  const [store] = await opened()
  store.getState().receiveOwnerQueue(SESSION, {
    revision: REVISION + 1,
    delivery: "batch",
    items: [
      { id: 1, messageId: "m1", lane: "steer", controller: { id: "c1", label: PHONE }, summary: "use the cache", editing: false },
      { id: 2, messageId: null, lane: "held", controller: null, summary: "later", editing: true },
    ],
  })

  store.getInitialState = store.getState
  const html = renderToStaticMarkup(createElement(StoreContext.Provider, { value: store }, createElement(OwnerQueue, { sessionId: SESSION })))

  for (const shown of ["Guide", "Held until sent", PHONE, EDITING_TEXT, "Mode: Together", "Replace current run"]) {
    expect(html).toContain(shown)
  }
})
