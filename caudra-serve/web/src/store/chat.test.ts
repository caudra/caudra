import { expect, test } from "bun:test"
import { createMemoryHistory } from "@tanstack/react-router"
import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { TOO_BIG_CLOSE, type AcpSocket } from "@/acp/socket"
import {
  INTERRUPTION_ENDED,
  REQUEST_RESOLVED,
  REQUEST_REFUSED,
  SESSION_CLOSE,
  SESSION_CLOSED,
  SESSION_READ,
  SESSION_UNFOLLOW,
  SESSION_UNSHOWN,
  STEER_DELIVERY,
  TURN_ENDED,
  TURN_STARTED,
} from "@/acp/wire"
import { PermissionCard } from "@/chat/ask-card"
import { ChatPane } from "@/chat/chat-pane"
import { RESUMED_TITLE, interruptedDetail } from "@/chat/interrupted-banner"
import { emptySession, NOT_FOLLOWED_TEXT, UNSHOWN_TEXT } from "@/chat/reducer"
import { appRouter, routerSessionRoute } from "@/router"
import {
  CLOSED_REFUSAL,
  createAppStore,
  INFO_PATH,
  UNAUTHORIZED,
  EPHEMERAL_REFUSAL,
  RECONNECTING_REFUSAL,
  RETRY_FIRST_MS,
  StoreContext,
  terminalRefusal,
  type AppStore,
  type StoreDeps,
  type TokenStorage,
} from "@/store"
import { LINK_END_TEXT, LINK_LOST_CLOSE, LINK_REFUSED_CLOSE, LINK_VERSION_CLOSE } from "@/lib/link-end"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { SNAPSHOT_EVENT, STATUS_PATH } from "@/status/stream"
import { instanceKey, NEW_SESSIONS_OFF } from "@/nodes/routing"
import { projectsPath } from "@/projects/api"
import { heldPath, sessionPath, takeOverPath } from "@/sessions/api"
import { terminalsPath } from "@/terminal/api"
import {
  CLOSE_UNANSWERED,
  DIRECTORY_ASKS_AT_ONCE,
  linkEndedText,
  NOT_CONNECTED,
  openFailure,
  SESSION_IN_USE,
  TRY_AGAIN_ATTEMPTS,
  TRY_AGAIN_FIRST_MS,
  TRY_AGAIN,
  TOO_BIG_TO_SHOW,
} from "@/store/chat"

const HELD_PATH = heldPath()
const TERMINALS_PATH = terminalsPath()
const LINKED = nodeIdSchema.parse("L".repeat(43))
const INSTANCE = "i-linked"
const LINKED_KEY = instanceKey(LINKED, INSTANCE)
const SECOND_INSTANCE = "i-second"

const SESSION = "s1"
const REFUSED = "still sending an earlier replay"
const PAUSED = "Remote control is paused in this process"
const BUSY = "busy starting other sessions"
const DIR = "/proj"
const LINKED_NODE: LinkedNode = {
  id: LINKED, label: "Linked machine", kind: "remote", online: true,
  instances: [{ instance: INSTANCE, process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: "ask", services: [], roots: [DIR] } }],
  sessions: { total: 1, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const LINKED_DIR = "/somewhere-a-link-chose"
const PICKED_DIR = "/picked"
const FIRST_PROMPT = "first"
const STEER_PROMPT = "steer"
const SAID = "earlier prompt"
const REPLIED = "earlier reply"
const LISTED_TITLE = "Explain the build"
const LIVE = "said after the load"
const MODE_OPTION = {
  id: "mode",
  name: "Mode",
  type: "select" as const,
  currentValue: "build",
  options: [{ value: "build", name: "Build" }],
}
const HELD_EVENTS = 50_000
const LARGE_REPLAY_TIMEOUT_MS = 15_000
/** What each load replays: one prompt and its reply. */
const REPLAYED_EVENTS = 2
/** How many array iterator steps one held event may cost the store at most:
 * a few, where copying the batch held so far for each event costs thousands. */
const STEPS_PER_HELD_EVENT = 16
const SETTLE_TIMEOUT_MS = 2000
const MISSING_SESSION = "s9"
const ASKED = "ask-1"
const TURN_PROMPT = "prompt-before-the-reload"
const ALLOW = { optionId: "allow", name: "Allow", kind: "allow_once" as const }
const ALLOWED = { outcome: { outcome: "selected" as const, optionId: ALLOW.optionId } }
const REJECTS = [
  { optionId: "reject_once", name: "Reject once", kind: "reject_once" as const },
  { optionId: "reject_always", name: "Reject always", kind: "reject_always" as const },
]
const STOOD_IN = "[message, 9.0 MiB, not shown in the browser]"
const CANCELLED = { outcome: { outcome: "cancelled" as const } }
const CAUTION = "Decision engine caution: May delete files (91%)."
/** JSON-RPC's code for a request the agent failed to answer. */
const INTERNAL_ERROR = -32603
const HELD_SESSION = "s7"
const HOLDER_PID = 4242
const STREAMED_MESSAGE = "m-streamed"
const STREAMED = "Streamed so far"
const STORED = "Streamed so far, and stored"
const STORED_HEAD = "The stored copy, "
const STORED_TAIL = "in two chunks"
const MARK_ID = "mark-1"
const TOO_MANY_FOLLOWED = "too many sessions are followed on this server"
const IN_USE = "session is in use by another process"
const INVALID_PARAMS = -32602
const BARE_INVALID = "Invalid params"
const NO_DIRECTORY = "No such file or directory (os error 2)"
const OTHER_SESSION = "s8"
const CHAT_STATUS = '[data-testid="chat-status"]'
const INTERRUPTED_NOTICE = '[data-testid="interrupted-notice"]'
const INTERRUPTED = { main: true, tasks: ["task-1", "task-2"], resumed: true }
const WORKTREE = "/work/app.worktrees/login"
const MOVED_DIR = "/work/app"
const NOT_SAVED = "there is no saved session s1"
const NOT_FOUND = 404
const SESSIONS_PREFIX = "/api/n/self/sessions/"
const REMOTE_CWD = "."
const SECOND_SESSION = "s2"
const WRITE_VERSION = 3
const KEPT = "The terminal holding this session (pid 4242) did not let go of it within 10 s, so it keeps it."
const GATEWAY_TIMEOUT = 504
const moved = () => Response.json({ cwd: MOVED_DIR, remote: false })
/** More waits than a load and a read may take together, so a retry that
 * never gives up fails the test instead of hanging it. */
const WAITS_BOUND = 4 * TRY_AGAIN_ATTEMPTS
/** The codes a socket closes with when the page closes it, and when it
 * drops with no close frame. */
const NORMAL_CLOSE = 1000
const DROPPED_CLOSE = 1006

type Request = { id: number; method: string; params: Record<string, unknown> }
type Listed = { sessionId: string; cwd: string; title?: string; _meta?: unknown }
type RefusedWith = { code: number; message: string; data?: unknown }

function chunk(sessionId: string, sessionUpdate: string, text: string): AnyMessage {
  return {
    jsonrpc: "2.0",
    method: "session/update",
    params: { sessionId, update: { sessionUpdate, content: { type: "text", text } } },
  }
}

function permission(sessionId: string): AnyMessage {
  return {
    jsonrpc: "2.0",
    id: ASKED,
    method: "session/request_permission",
    params: { sessionId, toolCall: { toolCallId: "edit", title: "Edit the build" }, options: [ALLOW] },
  }
}

function turnStarted(sessionId: string): AnyMessage {
  return { jsonrpc: "2.0", method: TURN_STARTED, params: { sessionId, promptId: TURN_PROMPT } }
}

/** An agent that opens sessions, never ends a turn, and records what it got.
 * A load replays each session's transcript, one prompt and its reply; the
 * session list serves `listed` a page at a time. */
class ScriptedAgent {
  received: Request[] = []
  /** What the page answered the agent's own requests. */
  answers: AnyMessage[] = []
  listed: Listed[][] = [[]]
  /** How many loads to come the agent refuses for now, and why. */
  refusals = 0
  refusedWith = REFUSED
  /** How many reads to come the agent refuses for now, as it does loads. */
  readRefusals = 0
  /** How many new sessions to come the agent refuses as busy starting others. */
  busyStarts = 0
  /** Answers to loads held back until released, when set: each answers
   * its load, or refuses it with `error`. */
  heldLoads: ((error?: RefusedWith) => void)[] | null = null
  /** Reads answered only once a test calls them, while not null. */
  heldReads: ((error?: RefusedWith) => void)[] | null = null
  /** What a read answers in place of `{}`. */
  readResult: unknown = {}
  /** Answers to session list pages held back until released, when set. */
  heldLists: (() => void)[] | null = null
  /** Answers to session closes held back until released, when set. */
  heldCloses: (() => void)[] | null = null
  /** The pickers a load answers with. */
  loadedOptions: unknown[] = []
  /** The `_meta` a load answers with. */
  loadedMeta: unknown = undefined
  /** The prompts and replies a load replays. */
  replayedTurns: [string, string][] = [[SAID, REPLIED]]
  /** Sessions another process holds, whose loads are refused as in use. */
  heldElsewhere = new Set<string>()
  /** What every load to come fails with, when set. */
  failedLoads: RefusedWith | null = null
  private opened = 0
  private controllers: ReadableStreamDefaultController<AnyMessage>[] = []
  private closers: ((code: number) => void)[] = []

  socket(): AcpSocket {
    let controller!: ReadableStreamDefaultController<AnyMessage>
    let close!: (code: number) => void
    const closed = new Promise<number>((resolve) => (close = resolve))
    const readable = new ReadableStream<AnyMessage>(
      { start: (opened) => void (controller = opened) },
      { highWaterMark: 0 }
    )
    const writable = new WritableStream<AnyMessage>({
      write: (message) => {
        if (!("method" in message)) {
          this.answers.push(message)
          return
        }
        const request = message as Request
        this.received.push(request)
        if (request.method === "session/load" && this.refusals > 0) {
          this.refusals--
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: TRY_AGAIN, message: this.refusedWith } })
          return
        }
        if (request.method === SESSION_READ && this.readRefusals > 0) {
          this.readRefusals--
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: TRY_AGAIN, message: this.refusedWith } })
          return
        }
        if (request.method === "session/load" && this.failedLoads !== null) {
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: this.failedLoads } as AnyMessage)
          return
        }
        if (request.method === "session/load" && this.heldElsewhere.has(request.params.sessionId as string)) {
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: SESSION_IN_USE, message: IN_USE } })
          return
        }
        if (request.method === "session/new" && this.busyStarts > 0) {
          this.busyStarts--
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: TRY_AGAIN, message: BUSY } })
          return
        }
        if (request.method === "session/load" || request.method === SESSION_READ) {
          const sessionId = request.params.sessionId as string
          for (const [said, replied] of this.replayedTurns) {
            controller.enqueue(chunk(sessionId, "user_message_chunk", said))
            controller.enqueue(chunk(sessionId, "agent_message_chunk", replied))
          }
        }
        const result = this.answer(request)
        if ("id" in message && result !== undefined) {
          const reply = (error?: RefusedWith) =>
            controller.enqueue((error ? { jsonrpc: "2.0", id: message.id, error } : { jsonrpc: "2.0", id: message.id, result }) as AnyMessage)
          if (request.method === "session/load" && this.heldLoads !== null) {
            this.heldLoads.push(reply)
          } else if (request.method === SESSION_READ && this.heldReads !== null) {
            this.heldReads.push(reply)
          } else if (request.method === "session/list" && this.heldLists !== null) {
            this.heldLists.push(reply)
          } else if (request.method === SESSION_CLOSE && this.heldCloses !== null) {
            this.heldCloses.push(reply)
          } else {
            reply()
          }
        }
      },
    })
    this.controllers.push(controller)
    this.closers.push(close)
    return { stream: { readable, writable }, closed, close: () => close(NORMAL_CLOSE) }
  }

  private answer({ method, params }: Request): unknown {
    switch (method) {
      case "initialize":
        return { protocolVersion: PROTOCOL_VERSION, agentCapabilities: {} }
      case "session/new":
        return { sessionId: `s${++this.opened}` }
      case "session/load":
        return { configOptions: this.loadedOptions, _meta: this.loadedMeta }
      case "_caudra/queue/list":
        return { items: [] }
      case SESSION_READ:
        return this.readResult
      case SESSION_UNFOLLOW:
      case SESSION_CLOSE:
        return {}
      case "session/list": {
        const page = Number(params.cursor ?? 0)
        const nextCursor = page + 1 < this.listed.length ? String(page + 1) : null
        return { sessions: this.listed[page], nextCursor }
      }
      default:
        return undefined
    }
  }

  dropLatest(code = DROPPED_CLOSE) {
    this.closers.at(-1)!(code)
  }

  /** Sends `message` on the latest socket, as the agent would unasked. */
  push(message: AnyMessage) {
    this.controllers.at(-1)!.enqueue(message)
  }

  /** How many messages the latest socket holds that the page has not read yet. */
  unread(): number {
    return -this.controllers.at(-1)!.desiredSize!
  }

  methods(): string[] {
    return this.received.map((request) => request.method)
  }

  loads(): Request["params"][] {
    return this.requests("session/load")
  }

  requests(method: string): Request["params"][] {
    return this.received.filter((request) => request.method === method).map((request) => request.params)
  }
}

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return {
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

function start(agent: ScriptedAgent, overrides: Partial<StoreDeps> = {}) {
  const retries: number[] = []
  const timers: { ms: number; run: () => void }[] = []
  const store = createAppStore({
    fetch: async () => Response.json({ ticket: "ticket" }),
    storage: memoryStorage(),
    openSocket: async () => agent.socket(),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: (run, ms) => {
      retries.push(ms)
      const timer = { ms, run }
      timers.push(timer)
      return () => {
        const index = timers.indexOf(timer)
        if (index >= 0) {
          timers.splice(index, 1)
        }
      }
    },
    ...overrides,
  })
  return {
    store,
    retries,
    pendingTimers: () => timers.map((timer) => timer.ms),
    fireTimers: () => timers.splice(0).forEach((timer) => timer.run()),
  }
}

async function until(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) {
      throw new Error("timed out")
    }
    await new Promise((resolve) => setTimeout(resolve, 0))
  }
}

async function running(store: AppStore, agent: ScriptedAgent) {
  await store.getState().newSession(DIR)
  void store.getState().send(FIRST_PROMPT)
  await until(() => agent.methods().includes("session/prompt") && store.getState().sessions[SESSION]?.turn !== null)
}

const OPENED_TERMINAL = 7
const CHOSEN_MODEL = "local/qwen"

test.each([
  ["created", (store: AppStore) => store.getState().newSession(DIR)],
  ["opened", (store: AppStore) => store.getState().open({ id: SESSION, cwd: DIR, title: null })],
])("a session %s asks the projects to cover its directory", async (_, opening) => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  const covered: string[] = []
  store.setState({ refreshProjectsFor: async (cwd) => void covered.push(cwd) })

  await opening(store)
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")

  expect(covered).toEqual([DIR])
})

test.each([
  ["the server's default", undefined, {}],
  ["the chosen model", CHOSEN_MODEL, { _meta: { caudra: { model: CHOSEN_MODEL } } }],
])("a new session opens on %s", async (_, model, meta) => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)

  await store.getState().newSession(DIR, model)

  expect(agent.requests("session/new")).toEqual([{ cwd: DIR, mcpServers: [], ...meta }])
})

test("the originating tab shows sent images before the server replays the prompt", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().newSession(DIR)
  const image = { type: "image" as const, mimeType: "image/png", data: "aGVsbG8=" }
  expect(store.getState().sendContent(SESSION, FIRST_PROMPT, [{ type: "text", text: FIRST_PROMPT }, image])).toBe(true)
  expect(store.getState().sessions[SESSION].items[0]).toMatchObject({
    type: "message", role: "user", text: FIRST_PROMPT,
    media: [{ kind: "image", title: "Attached image", source: { type: "base64", media_type: image.mimeType, data: image.data } }],
  })
  await until(() => agent.methods().includes("session/prompt"))
  expect(agent.requests("session/prompt")[0].prompt).toEqual([{ type: "text", text: FIRST_PROMPT }, image])
})

/** A server that starts each terminal it is asked for, and says whether the
 * chat had closed `sessionId` by then. */
function terminalServer(agent: ScriptedAgent, sessionId: string) {
  const started: { body: unknown; closedFirst: boolean }[] = []
  const fetch = (async (path: string, init?: RequestInit) => {
    if (path === HELD_PATH) {
      return Response.json([{ id: sessionId, pid: HOLDER_PID }])
    }
    if (path === TERMINALS_PATH && init?.method === "POST") {
      const body = JSON.parse(String(init.body)) as { cwd: string }
      started.push({ body, closedFirst: agent.requests(SESSION_CLOSE).some((params) => params.sessionId === sessionId) })
      return Response.json({ id: OPENED_TERMINAL, cwd: body.cwd, command: null, exited: false }, { status: 201 })
    }
    return Response.json({ ticket: "ticket" })
  }) as typeof globalThis.fetch
  return { fetch, started }
}

test("a turn told it was not all shown says so, and a permission standing in for one is marked", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)
  const asked = permission(SESSION) as { params: Record<string, unknown> }

  agent.push({ jsonrpc: "2.0", method: SESSION_UNSHOWN, params: { sessionId: SESSION } })
  agent.push({ ...asked, params: { ...asked.params, _meta: { caudra: { replaced: true } } } } as AnyMessage)
  await until(() => store.getState().sessions[SESSION]!.asks.length === 1)

  const session = store.getState().sessions[SESSION]!
  expect(session.items.at(-1)).toMatchObject({ type: "notice", text: UNSHOWN_TEXT })
  expect(session.asks[0]).toMatchObject({ kind: "permission", replaced: true })
})

test("a permission asked again as a stand-in after a change shown shortened offers only reject and Dismiss", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)
  const asked = permission(SESSION) as { params: Record<string, unknown> }
  const asks = () => store.getState().sessions[SESSION]!.asks
  agent.push({ ...asked, params: { ...asked.params, options: [ALLOW, ...REJECTS] } } as AnyMessage)
  await until(() => asks().length === 1)
  agent.push({
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId: SESSION,
      update: {
        sessionUpdate: "tool_call_update",
        toolCallId: "edit",
        content: [{ type: "content", content: { type: "text", text: STOOD_IN } }],
      },
    },
  })
  agent.push({
    ...asked,
    params: {
      sessionId: SESSION,
      toolCall: { toolCallId: "edit", title: STOOD_IN },
      options: REJECTS,
      _meta: { caudra: { replaced: true } },
    },
  } as AnyMessage)
  await until(() => asks()[0]?.replaced === true)

  const [ask] = asks()
  if (ask?.kind !== "permission") throw new Error("a permission")
  const card = document.createElement("div")
  card.innerHTML = renderToStaticMarkup(createElement(PermissionCard, { ask, answer: () => undefined }))
  store.getState().answer(ASKED, CANCELLED)

  expect(asks()).toHaveLength(1)
  const labels = [...card.querySelectorAll("button")].map((button) => button.textContent)
  expect(labels).toEqual(["Reject once", "Reject always", "Dismiss"])
  const cancelled = { jsonrpc: "2.0" as const, id: ASKED, result: CANCELLED }
  expect(await answered(agent, 2)).toEqual([cancelled, cancelled])
})

test("a paused answer is reopened by refusal and can be answered once after resume", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)
  const asks = () => store.getState().sessions[SESSION]!.asks
  agent.push(permission(SESSION))
  await until(() => asks().length === 1)
  store.getState().answer(ASKED, ALLOWED)
  await answered(agent)
  await until(() => asks().length === 0)

  agent.push({ jsonrpc: "2.0", method: REQUEST_REFUSED, params: { sessionId: SESSION, requestId: ASKED, kind: "paused", message: PAUSED } })
  agent.push(permission(SESSION))
  await until(() => asks().length === 1)

  expect(store.getState().sessions[SESSION]!.items).toContainEqual(expect.objectContaining({ type: "notice", text: PAUSED }))
  expect(agent.answers).toEqual([{ jsonrpc: "2.0", id: ASKED, result: ALLOWED }])
  store.getState().answer(ASKED, ALLOWED)
  expect(await answered(agent, 2)).toEqual([
    { jsonrpc: "2.0", id: ASKED, result: ALLOWED },
    { jsonrpc: "2.0", id: ASKED, result: ALLOWED },
  ])
  agent.push({ jsonrpc: "2.0", method: REQUEST_RESOLVED, params: { requestId: ASKED } })
  await until(() => asks().length === 0)
})

test("a permission asked again with a change shows the change, and the answer goes to each time it was asked", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)
  const asked = permission(SESSION) as { params: { toolCall: Record<string, unknown> } }
  const asks = () => store.getState().sessions[SESSION]!.asks
  const caution = [{ type: "content" as const, content: { type: "text" as const, text: CAUTION } }]
  agent.push(asked as unknown as AnyMessage)
  await until(() => asks().length === 1)

  agent.push({ ...asked, params: { ...asked.params, toolCall: { ...asked.params.toolCall, content: caution } } } as AnyMessage)
  const shown = () => {
    const [ask] = asks()
    return ask?.kind === "permission" ? ask.toolCall.content : undefined
  }
  await until(() => shown() !== undefined)
  expect(shown()).toEqual(caution)
  store.getState().answer(ASKED, ALLOWED)

  const allowed = { jsonrpc: "2.0" as const, id: ASKED, result: ALLOWED }
  expect(await answered(agent, 2)).toEqual([allowed, allowed])
  await until(() => asks().length === 0)
})

/** The page answers a permission, then is asked it again under its id as a
 * stand-in, as a change that crossed the answer is, told it is resolved after
 * that where `resolved`. */
async function answeredBeforeItsStandIn(resolved: boolean) {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)
  const asked = permission(SESSION) as { params: Record<string, unknown> }
  agent.push(asked as AnyMessage)
  await until(() => store.getState().sessions[SESSION]!.asks.length === 1)
  store.getState().answer(ASKED, ALLOWED)
  agent.push({
    ...asked,
    params: { ...asked.params, options: REJECTS, _meta: { caudra: { replaced: true } } },
  } as AnyMessage)
  if (resolved) {
    agent.push({ jsonrpc: "2.0", method: REQUEST_RESOLVED, params: { requestId: ASKED } })
  }
  await until(() => agent.unread() === 0)
  await tick()
  return { asks: store.getState().sessions[SESSION]!.asks, answers: await answered(agent, 2) }
}

for (const resolved of [true, false]) {
  test(
    `a stand-in that crosses the answer to its permission shows no card and waits on nothing (resolved: ${resolved})`,
    async () => {
      const { asks, answers } = await answeredBeforeItsStandIn(resolved)

      expect(asks).toEqual([])
      expect(answers).toEqual([
        { jsonrpc: "2.0", id: ASKED, result: ALLOWED },
        { jsonrpc: "2.0", id: ASKED, result: CANCELLED },
      ])
    }
  )
}

test("a permission answered as its session was released is shown when the reopened session is asked it again", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)
  agent.push(permission(SESSION))
  await until(() => store.getState().sessions[SESSION]!.asks.length === 1)
  store.getState().answer(ASKED, ALLOWED)
  await answered(agent)
  await store.getState().release(SESSION)
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")

  agent.push(permission(SESSION))
  await until(() => agent.unread() === 0)
  await tick()

  expect(store.getState().sessions[SESSION]!.asks).toEqual([expect.objectContaining({ requestId: ASKED })])
  expect(agent.answers).toEqual([{ jsonrpc: "2.0", id: ASKED, result: ALLOWED }])
})

test("open in terminal closes the session the chat holds, then runs Caudra on it in a terminal", async () => {
  const agent = new ScriptedAgent()
  agent.heldCloses = []
  const server = terminalServer(agent, SESSION)
  const { store } = start(agent, { fetch: server.fetch })
  await store.getState().newSession(DIR)

  const opening = store.getState().openInTerminal(SESSION)
  await until(() => agent.heldCloses!.length === 1)
  const startedBeforeTheClose = [...server.started]
  agent.heldCloses.splice(0).forEach((reply) => reply())
  await opening

  expect(startedBeforeTheClose).toEqual([])
  expect(server.started).toEqual([{ body: { cwd: DIR, resume: SESSION }, closedFirst: true }])
  expect(agent.requests(SESSION_CLOSE)).toEqual([{ sessionId: SESSION }])
  expect(store.getState().sessions[SESSION]).toBeUndefined()
  expect(store.getState().activeSessionId).toBeNull()
  expect(store.getState().view).toEqual({ kind: "terminal", id: OPENED_TERMINAL })
})

test("a session the chat holds opens in no terminal while the chat reconnects", async () => {
  const agent = new ScriptedAgent()
  const server = terminalServer(agent, SESSION)
  const { store } = start(agent, { fetch: server.fetch })
  await store.getState().newSession(DIR)
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")

  const refusal = terminalRefusal(store.getState(), store.getState().sessions[SESSION]!)
  await store.getState().openInTerminal(SESSION)
  const released = store.getState().release(SESSION)

  expect(refusal).toBe(RECONNECTING_REFUSAL)
  await expect(released).rejects.toThrow(NOT_CONNECTED)
  expect(server.started).toEqual([])
  expect(store.getState().sessions[SESSION]?.readiness).toBe("ready")
})

test("a session the chat holds opens in no terminal when the socket drops before the close is answered", async () => {
  const agent = new ScriptedAgent()
  agent.heldCloses = []
  const server = terminalServer(agent, SESSION)
  const { store } = start(agent, { fetch: server.fetch })
  await store.getState().newSession(DIR)

  const opening = store.getState().openInTerminal(SESSION)
  await until(() => agent.heldCloses!.length === 1)
  agent.dropLatest()
  await opening

  expect(server.started).toEqual([])
  expect(store.getState().terminalError).toBe(CLOSE_UNANSWERED)
  expect(store.getState().sessions[SESSION]).toBeDefined()
})

test("a session on an ephemeral server opens in no terminal", async () => {
  const agent = new ScriptedAgent()
  const server = terminalServer(agent, SESSION)
  const { store } = start(agent, { fetch: server.fetch })
  await store.getState().newSession(DIR)
  store.setState({ info: { version: "0", pid: HOLDER_PID, started_at: "", ephemeral: true } })

  const refusal = terminalRefusal(store.getState(), store.getState().sessions[SESSION]!)
  await store.getState().openInTerminal(SESSION)

  expect(refusal).toBe(EPHEMERAL_REFUSAL)
  expect(server.started).toEqual([])
  expect(agent.requests(SESSION_CLOSE)).toEqual([])
})

test("a session another process holds opens in no terminal until it lets go", async () => {
  const agent = new ScriptedAgent()
  agent.heldElsewhere.add(HELD_SESSION)
  const server = terminalServer(agent, HELD_SESSION)
  const { store } = start(agent, { fetch: server.fetch })
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[HELD_SESSION]?.readiness === "held")

  await store.getState().openInTerminal(HELD_SESSION)

  expect(server.started).toEqual([])
  expect(agent.requests(SESSION_CLOSE)).toEqual([])
  expect(store.getState().sessions[HELD_SESSION]?.readiness).toBe("held")
})

test("a session with a running turn opens in no terminal", async () => {
  const agent = new ScriptedAgent()
  const server = terminalServer(agent, SESSION)
  const { store } = start(agent, { fetch: server.fetch })
  await running(store, agent)

  await store.getState().openInTerminal(SESSION)

  expect(server.started).toEqual([])
  expect(agent.requests(SESSION_CLOSE)).toEqual([])
})

test("a prompt sent while a turn runs steers it", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)

  void store.getState().send(STEER_PROMPT)
  await until(() => agent.methods().filter((method) => method === "session/prompt").length === 2)

  const [first, steer] = agent.received.filter((request) => request.method === "session/prompt")
  const messageId = expect.stringMatching(/^[1-9A-HJ-NP-Za-km-z]{16,22}$/)
  expect(first!.params._meta).toEqual({ promptId: expect.any(String), caudra: { messageId } })
  expect(steer!.params._meta).toEqual({ promptId: expect.any(String), caudra: { delivery: STEER_DELIVERY, messageId } })
})

test("stop cancels the running turn", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)

  store.getState().stop()
  await until(() => agent.methods().includes("session/cancel"))

  expect(agent.received.at(-1)!.params).toEqual({ sessionId: SESSION })
})

test("a dropped socket backs off, reconnects, and loads the session again", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, fireTimers } = start(agent)
  await store.getState().newSession(DIR)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.methods().includes("session/load"))

  expect(retries).toEqual([RETRY_FIRST_MS])
  expect(store.getState().chatConnection).toBe("open")
  expect(agent.methods()).toEqual(["initialize", "session/new", "initialize", "session/load", "_caudra/queue/list"])
})

test("a session whose load closed the socket as too big shows why and loads again only once opened again", async () => {
  const agent = new ScriptedAgent()
  agent.heldLoads = []
  const { store, retries, fireTimers, pendingTimers } = start(agent)
  const loadsOf = (sessionId: string) => agent.loads().filter((params) => params.sessionId === sessionId).length
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => agent.heldLoads!.length === 1)
  store.getState().open({ id: OTHER_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldLoads!.length === 2)
  agent.heldLoads[1]!()
  await until(() => store.getState().sessions[OTHER_SESSION]?.readiness === "ready")

  agent.heldLoads = null
  agent.dropLatest(TOO_BIG_CLOSE)
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => loadsOf(OTHER_SESSION) === 2 && store.getState().sessions[OTHER_SESSION]?.readiness === "ready")
  const failed = store.getState().sessions[SESSION]

  expect(retries).toEqual([RETRY_FIRST_MS])
  expect(pendingTimers()).toEqual([])
  expect(loadsOf(SESSION)).toBe(1)
  expect(failed?.readiness).toBe("failed")
  expect(failed?.failure).toBe(TOO_BIG_TO_SHOW)

  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  expect(loadsOf(SESSION)).toBe(2)
})

test("each reconnect shows every open session's transcript once", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = start(agent)
  await store.getState().newSession(DIR)
  await store.getState().newSession(DIR)

  for (const reloads of [2, 4]) {
    agent.dropLatest()
    await until(() => store.getState().chatConnection === "reconnecting")
    fireTimers()
    await until(() => agent.loads().length === reloads && store.getState().chatConnection === "open")
  }
  await until(() => Object.values(store.getState().sessions).every((session) => session.items.length > 0))

  for (const session of Object.values(store.getState().sessions)) {
    const said = session.items.map((item) => (item.type === "message" ? [item.role, item.text] : item.type))
    expect(said).toEqual([
      ["user", SAID],
      ["agent", REPLIED],
    ])
  }
  expect(Object.keys(store.getState().sessions).sort()).toEqual(["s1", "s2"])
})

/** One macrotask, after every message already on its way has arrived. */
const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

const transcript = (store: AppStore) =>
  store.getState().sessions[SESSION]!.items.map((item) => (item.type === "message" ? [item.role, item.text] : item.type))

/** A store showing session `SESSION`'s replayed transcript, its socket just dropped. */
async function reloaded(agent: ScriptedAgent, overrides: Partial<StoreDeps> = {}) {
  const started = start(agent, overrides)
  await started.store.getState().newSession(DIR)
  agent.dropLatest()
  await until(() => started.store.getState().chatConnection === "reconnecting")
  started.fireTimers()
  await until(() => transcript(started.store).length === 2)
  agent.dropLatest()
  await until(() => started.store.getState().chatConnection === "reconnecting")
  started.retries.splice(0)
  return started
}

test.each([
  ["earlier replays arrive", REFUSED],
  ["the server starts other sessions", BUSY],
])("a load refused while %s keeps the view, catches up, and tries again", async (_, refusedWith) => {
  const agent = new ScriptedAgent()
  const { store, retries, fireTimers } = await reloaded(agent)
  const shown = transcript(store)
  agent.refusals = 2
  agent.refusedWith = refusedWith

  fireTimers()
  await until(() => agent.loads().length === 2 && store.getState().sessions[SESSION]!.catchingUp)
  await tick()
  expect(transcript(store)).toEqual(shown)
  fireTimers()
  await until(() => agent.loads().length === 3 && retries.length === 2)
  await tick()
  expect(transcript(store)).toEqual(shown)
  fireTimers()
  await until(() => agent.loads().length === 4 && !store.getState().sessions[SESSION]!.catchingUp)
  await tick()

  expect(retries).toEqual([TRY_AGAIN_FIRST_MS, 2 * TRY_AGAIN_FIRST_MS])
  expect(transcript(store)).toEqual(shown)
  expect(store.getState().chatError).toBeNull()
})

test("a new session the server is too busy to start opens once it can", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, fireTimers } = start(agent)
  agent.busyStarts = 2

  const opening = store.getState().newSession(DIR)
  for (const waits of [1, 2]) {
    await until(() => retries.length === waits)
    fireTimers()
  }
  await opening

  expect(retries).toEqual([TRY_AGAIN_FIRST_MS, 2 * TRY_AGAIN_FIRST_MS])
  expect(agent.methods()).toEqual(["initialize", "session/new", "session/new", "session/new"])
  expect(store.getState()).toMatchObject({ activeSessionId: SESSION, chatError: null })
  expect(store.getState().sessions[SESSION]!.readiness).toBe("ready")
})

test("a new session refused every time gives up after its last attempt and says why", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, fireTimers } = start(agent)
  agent.busyStarts = TRY_AGAIN_ATTEMPTS

  const opening = store.getState().newSession(DIR)
  for (let waits = 1; waits < TRY_AGAIN_ATTEMPTS; waits++) {
    await until(() => retries.length === waits)
    fireTimers()
  }
  await opening

  expect(agent.methods().filter((method) => method === "session/new")).toHaveLength(TRY_AGAIN_ATTEMPTS)
  expect(store.getState()).toMatchObject({ activeSessionId: null, chatError: BUSY, sessions: {} })
})

test("a load refused every time gives up after its last attempt and says why", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  agent.refusals = TRY_AGAIN_ATTEMPTS

  fireTimers()
  for (let attempt = 1; attempt < TRY_AGAIN_ATTEMPTS; attempt++) {
    await until(() => agent.loads().length === 1 + attempt && store.getState().sessions[SESSION]!.catchingUp)
    fireTimers()
  }
  await until(() => store.getState().sessions[SESSION]!.failure !== null)

  expect(agent.loads().length).toBe(1 + TRY_AGAIN_ATTEMPTS)
  expect(store.getState().sessions[SESSION]).toMatchObject({
    catchingUp: false,
    readiness: "failed",
    failure: openFailure(DIR, REFUSED),
  })
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
})

test("a socket dropped while a load waits to try again reconnects and loads afresh", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  const shown = transcript(store)
  agent.refusals = 2

  fireTimers()
  await until(() => agent.loads().length === 2 && store.getState().sessions[SESSION]!.catchingUp)
  fireTimers()
  await until(() => agent.loads().length === 3)
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting" && !store.getState().sessions[SESSION]!.catchingUp)
  fireTimers()
  await until(() => agent.loads().length === 4 && store.getState().chatConnection === "open")
  await tick()

  expect(agent.methods().filter((method) => method === "initialize").length).toBe(4)
  expect(store.getState().sessions[SESSION]!.catchingUp).toBe(false)
  expect(transcript(store)).toEqual(shown)
  expect(store.getState().chatError).toBeNull()
})

test("a socket dropped while a load waits to try again stops the wait's timer", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, pendingTimers, fireTimers } = await reloaded(agent)
  agent.refusals = 1

  fireTimers()
  await until(() => retries.length === 1 && store.getState().sessions[SESSION]!.catchingUp)
  expect(pendingTimers()).toEqual([TRY_AGAIN_FIRST_MS])
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting" && !store.getState().sessions[SESSION]!.catchingUp)

  expect(pendingTimers()).toEqual([RETRY_FIRST_MS])
})

test.each([
  ["answers", undefined],
  ["fails", { code: INTERNAL_ERROR, message: REFUSED }],
])("a dropped socket's load that %s after the next socket's load began changes nothing", async (_, error) => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  agent.heldLoads = []
  fireTimers()
  await until(() => agent.heldLoads!.length === 1)
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.heldLoads!.length === 2)
  const [dropped, next] = agent.heldLoads

  dropped!(error)
  await tick()
  agent.push(chunk(SESSION, "user_message_chunk", LIVE))
  await until(() => agent.unread() === 0)
  await tick()
  expect(transcript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
  ])
  expect(store.getState().sessions[SESSION]).toMatchObject({ catchingUp: false, readiness: "loading" })
  expect(store.getState().chatError).toBeNull()
  next!()
  await until(() => store.getState().sessions[SESSION]!.readiness === "ready")

  expect(transcript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
    ["user", LIVE],
  ])
})

test("a session takes no prompt, stop, or option change until its load shows, then takes one prompt", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  agent.heldLoads = []
  fireTimers()
  await until(() => agent.heldLoads!.length === 1)
  const refused = ["session/prompt", "session/cancel", "session/set_config_option"]

  expect(store.getState().sessions[SESSION]!.readiness).toBe("loading")
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
  store.getState().stop()
  await store.getState().setOption(MODE_OPTION.id, MODE_OPTION.currentValue)
  await tick()
  expect(agent.methods().filter((method) => refused.includes(method))).toEqual([])
  agent.heldLoads.shift()!()
  await until(() => store.getState().sessions[SESSION]!.readiness === "ready")
  expect(store.getState().send(FIRST_PROMPT)).toBe(true)
  await until(() => agent.methods().includes("session/prompt"))
  await tick()

  expect(agent.methods().filter((method) => refused.includes(method))).toEqual(["session/prompt"])
  expect(transcript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
    ["user", FIRST_PROMPT],
  ])
})

test("a session a reconnect loads again takes no prompt, though the load before it has not painted yet", async () => {
  const agent = new ScriptedAgent()
  const paints: (() => void)[] = []
  let painting = true
  const { store, fireTimers } = start(agent, {
    schedule: (flush) => (painting ? queueMicrotask(flush) : void paints.push(flush)),
  })
  await store.getState().newSession(DIR)
  agent.heldLoads = []
  const reconnect = async () => {
    agent.dropLatest()
    await until(() => store.getState().chatConnection === "reconnecting")
    fireTimers()
    await until(() => agent.heldLoads!.length === 1)
  }
  await reconnect()

  painting = false
  agent.heldLoads.shift()!()
  await until(() => agent.unread() === 0)
  await tick()
  await reconnect()
  paints.splice(0).forEach((paint) => paint())

  expect(store.getState().sessions[SESSION]!.readiness).toBe("loading")
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
})

test("a load the host cut short counts the settings it left out", async () => {
  const omitted = 4
  const agent = new ScriptedAgent()
  agent.loadedMeta = { caudra: { omitted } }
  const { store, fireTimers } = await reloaded(agent)

  fireTimers()
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")

  expect(store.getState().sessions[SESSION]!.configOmitted).toBe(omitted)
})

const readyIn = (tab: AppStore) => tab.getState().sessions[SESSION]?.readiness === "ready"
const interruptedIn = (tab: AppStore) => paneText(tab, INTERRUPTED_NOTICE)
const TOLD = RESUMED_TITLE + interruptedDetail(INTERRUPTED)
/** What a load answers while what a restart cut off is still open. */
const STILL_OPEN = { caudra: { interruptionOpen: true } }

function interruptionEnded(sessionId: unknown): AnyMessage {
  return { jsonrpc: "2.0", method: INTERRUPTION_ENDED, params: { sessionId } }
}

/** Sends `message`, then waits for a notice sent after it to show, so the
 * tab took `message` in. */
async function sentBefore(agent: ScriptedAgent, store: AppStore, message: AnyMessage) {
  agent.push(message)
  agent.push({ jsonrpc: "2.0", method: SESSION_UNSHOWN, params: { sessionId: SESSION } })
  await until(() => store.getState().sessions[SESSION]!.items.some((item) => item.type === "notice"))
}

/** A tab showing `SESSION`, whose load was told what a restart cut off;
 * later loads are told only that it is still open, as the host says what it
 * was once. */
async function toldTab(overrides: Partial<StoreDeps> = {}) {
  const agent = new ScriptedAgent()
  agent.loadedMeta = { caudra: { interrupted: INTERRUPTED, interruptionOpen: true } }
  const started = start(agent, overrides)
  started.store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => readyIn(started.store))
  agent.loadedMeta = STILL_OPEN
  return { agent, ...started }
}

/** Drops `agent`'s socket and waits for the tab to load again. */
async function reconnected(agent: ScriptedAgent, store: AppStore, fireTimers: () => void) {
  const loads = agent.loads().length
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.loads().length === loads + 1 && readyIn(store))
}

test("the tab the host tells what a restart cut off says it through a reload while it is open, until its next prompt", async () => {
  const { agent, store, fireTimers } = await toldTab()
  const other = new ScriptedAgent()
  other.loadedMeta = STILL_OPEN
  const second = start(other)
  second.store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => readyIn(second.store))
  expect([store, second.store].map(interruptedIn)).toEqual([TOLD, null])

  await reconnected(agent, store, fireTimers)
  expect(interruptedIn(store)).toBe(TOLD)

  expect(store.getState().send(FIRST_PROMPT)).toBe(true)
  await until(() => store.getState().sessions[SESSION]!.turn !== null)
  expect(interruptedIn(store)).toBeNull()
})

test.each([
  ["a compaction shortened what it replays", [] as [string, string][], undefined],
  ["it replays as much as before", [[SAID, REPLIED]] as [string, string][], undefined],
  ["its open marker is malformed", [[SAID, REPLIED]] as [string, string][], { caudra: { interruptionOpen: "true" } }],
])("a reconnect whose load says nothing is open drops the notice of what a restart cut off, though %s", async (_, replayed, meta) => {
  const { agent, store, fireTimers } = await toldTab()
  agent.replayedTurns = replayed
  agent.loadedMeta = meta

  await reconnected(agent, store, fireTimers)

  expect(transcript(store)).toHaveLength(2 * replayed.length)
  expect(interruptedIn(store)).toBeNull()
})

test.each([
  ["a turn another tab starts", turnStarted(SESSION)],
  ["a run that starts unprompted", interruptionEnded(SESSION)],
])("%s ends the notice of what a restart cut off", async (_, ended) => {
  const { agent, store } = await toldTab()

  await sentBefore(agent, store, ended)

  expect(interruptedIn(store)).toBeNull()
})

test("an interruption end that names no session ends no notice", async () => {
  const { agent, store } = await toldTab()

  await sentBefore(agent, store, interruptionEnded(7))

  expect(interruptedIn(store)).toBe(TOLD)
})

test("the told tab shows no notice of what a restart cut off once another process holds the session", async () => {
  const { agent, store, fireTimers } = await toldTab({
    fetch: (async (path: string | URL | Request) =>
      path === HELD_PATH
        ? Response.json([{ id: SESSION, pid: HOLDER_PID, takeOver: true }])
        : Response.json({ ticket: "ticket" })) as typeof globalThis.fetch,
  })
  agent.heldElsewhere.add(SESSION)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => store.getState().sessions[SESSION]!.readiness === "held")

  expect(interruptedIn(store)).toBeNull()
})

test("the told tab shows no notice of what a restart cut off once a worktree removal closed the session", async () => {
  const { agent, store } = await toldTab()

  agent.push({ jsonrpc: "2.0", method: SESSION_CLOSED, params: { sessionId: SESSION, worktree: WORKTREE } })
  await until(() => store.getState().sessions[SESSION]!.readiness === "closed")

  expect(interruptedIn(store)).toBeNull()
})

test.each([
  ["a turn that starts", turnStarted(SESSION)],
  ["a run that starts unprompted", interruptionEnded(SESSION)],
])("%s while the told load waits ends its notice", async (_, ended) => {
  const agent = new ScriptedAgent()
  agent.loadedMeta = { caudra: { interrupted: INTERRUPTED, interruptionOpen: true } }
  agent.heldLoads = []
  let held = 0
  const { store } = start(agent, { held: (_, count) => (held = count) })

  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => agent.heldLoads!.length === 1 && held === REPLAYED_EVENTS)
  agent.push(ended)
  await until(() => held === REPLAYED_EVENTS + 1)
  agent.heldLoads.shift()!()
  await until(() => readyIn(store))

  expect(interruptedIn(store)).toBeNull()
})

test("what a load replays shows before what the agent says after the load answers", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  agent.heldLoads = []
  agent.loadedOptions = [MODE_OPTION]

  fireTimers()
  await until(() => agent.heldLoads!.length === 1)
  agent.heldLoads.shift()!()
  await until(() => store.getState().sessions[SESSION]!.configOptions.length === 1)
  agent.push(chunk(SESSION, "user_message_chunk", LIVE))
  await until(() => transcript(store).length === 3)
  await tick()

  expect(transcript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
    ["user", LIVE],
  ])
})

async function iteratorSteps(run: () => Promise<void>): Promise<number> {
  const arrayIterator = Object.getPrototypeOf([][Symbol.iterator]()) as { next: (...args: unknown[]) => unknown }
  const next = arrayIterator.next
  let steps = 0
  arrayIterator.next = function (this: unknown, ...args: unknown[]) {
    steps++
    return next.apply(this, args)
  }
  try {
    await run()
  } finally {
    arrayIterator.next = next
  }
  return steps
}

test("a large held replay shows at a cost that grows with its length, not its square", async () => {
  const agent = new ScriptedAgent()
  let held = 0
  const { store, fireTimers } = await reloaded(agent, { held: (_, count) => (held = count) })
  agent.heldLoads = []
  fireTimers()
  await until(() => agent.heldLoads!.length === 1)
  for (let event = 0; event < HELD_EVENTS; event++) {
    agent.push(chunk(SESSION, "agent_message_chunk", "."))
  }
  await until(() => held === REPLAYED_EVENTS + HELD_EVENTS)

  const steps = await iteratorSteps(async () => {
    agent.heldLoads!.shift()!()
    await until(() => transcript(store).length === 2 && store.getState().sessions[SESSION]!.items[1]!.type === "message")
    await tick()
  })

  expect(steps).toBeLessThan(HELD_EVENTS * STEPS_PER_HELD_EVENT)
}, LARGE_REPLAY_TIMEOUT_MS)

test("a reconnect loads its sessions one after another", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = start(agent)
  await store.getState().newSession(DIR)
  await store.getState().newSession(DIR)
  agent.heldLoads = []

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.loads().length === 1)
  await tick()
  expect(agent.loads().length).toBe(1)
  agent.heldLoads.shift()!()
  await until(() => agent.loads().length === 2)
  await tick()

  expect(agent.loads().map((load) => load.sessionId)).toEqual(["s1", "s2"])
})

test("a session opened while a reconnect loads another keeps its running turn and question, loaded once", async () => {
  const agent = new ScriptedAgent()
  let named: string | null = null
  const { store, fireTimers } = start(agent, { route: { read: () => named, write: () => undefined } })
  const missing = () => store.getState().sessions[MISSING_SESSION]!
  await store.getState().newSession(DIR)
  named = MISSING_SESSION
  store.getState().resume()
  await until(() => store.getState().sessions[MISSING_SESSION]?.missing === true)
  agent.heldLoads = []
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.heldLoads!.length === 1)

  store.getState().openIn(PICKED_DIR)
  await until(() => agent.heldLoads!.length === 2)
  agent.push(turnStarted(MISSING_SESSION))
  agent.push(permission(MISSING_SESSION))
  await until(() => agent.unread() === 0)
  const [first, opened] = agent.heldLoads
  agent.heldLoads = null
  opened!()
  await until(() => missing().readiness === "ready")
  first!()
  await until(() => store.getState().sessions[SESSION]!.readiness === "ready")
  await tick()

  expect(agent.loads().filter((load) => load.sessionId === MISSING_SESSION)).toHaveLength(1)
  expect(missing().turn).toMatchObject({ promptId: TURN_PROMPT })
  expect(missing().asks).toEqual([expect.objectContaining({ requestId: ASKED })])
})

/** Every answer the page gave the agent's own requests, once `count` came
 * and the page had the chance to send more. */
async function answered(agent: ScriptedAgent, count = 1) {
  await until(() => agent.answers.length >= count)
  await tick()
  return agent.answers
}

test("a question is answered while its session loads", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  agent.heldLoads = []
  fireTimers()
  await until(() => agent.heldLoads!.length === 1)
  agent.push(permission(SESSION))
  await until(() => agent.unread() === 0)
  await tick()

  expect(store.getState().sessions[SESSION]!.readiness).toBe("loading")
  store.getState().answer(ASKED, ALLOWED)

  expect(await answered(agent)).toEqual([{ jsonrpc: "2.0", id: ASKED, result: ALLOWED }])
})

test("a question is answered while its session catches up", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, fireTimers } = await reloaded(agent)
  agent.refusals = 1
  fireTimers()
  await until(() => retries.length === 1 && store.getState().sessions[SESSION]!.catchingUp)
  agent.push(permission(SESSION))
  await until(() => store.getState().sessions[SESSION]!.asks.length === 1)

  expect(store.getState().sessions[SESSION]!.readiness).toBe("loading")
  store.getState().answer(ASKED, ALLOWED)

  expect(await answered(agent)).toEqual([{ jsonrpc: "2.0", id: ASKED, result: ALLOWED }])
})

function routeAt(path: string) {
  return routerSessionRoute(appRouter(createMemoryHistory({ initialEntries: [path] })), memoryStorage())
}

test("a session the address names loads where the server lists it, never where the link says", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [[{ sessionId: "other", cwd: "/other" }], [{ sessionId: SESSION, cwd: DIR }]]
  const { store } = start(agent, { route: routeAt(`/sessions/${SESSION}?cwd=${LINKED_DIR}`) })

  store.getState().resume()
  await until(() => agent.loads().length === 1)

  expect(agent.loads()[0]).toMatchObject({ sessionId: SESSION, cwd: DIR })
  expect(JSON.stringify(agent.received)).not.toContain(LINKED_DIR)
  expect(store.getState().sessions[SESSION]).toMatchObject({ cwd: DIR, missing: false })
})

test("a session the address names shows the title the server lists for it", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [[{ sessionId: SESSION, cwd: DIR, title: LISTED_TITLE }]]
  const { store } = start(agent, { route: routeAt(`/sessions/${SESSION}`) })

  store.getState().resume()
  await until(() => store.getState().sessions[SESSION]?.items.length === 2)

  expect(store.getState().sessions[SESSION]!.title).toBe(LISTED_TITLE)
})

test("a session the server does not list waits for the user to pick its directory", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent, { route: routeAt(`/sessions/${SESSION}?cwd=${LINKED_DIR}`) })

  store.getState().resume()
  await until(() => store.getState().sessions[SESSION]?.missing === true)
  expect(agent.loads()).toEqual([])
  expect(store.getState().sessions[SESSION]!.readiness).toBe("failed")

  store.getState().openIn(PICKED_DIR)
  await until(() => store.getState().sessions[SESSION]!.readiness === "ready")
  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: PICKED_DIR })])
})

test("a directory picked while a reconnect still looks the session up keeps the session it opened", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = start(agent, { route: routeAt(`/sessions/${SESSION}`) })
  store.getState().resume()
  await until(() => store.getState().sessions[SESSION]?.missing === true)
  agent.heldLists = []
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.heldLists!.length === 1)

  store.getState().openIn(PICKED_DIR)
  await until(() => store.getState().sessions[SESSION]!.readiness === "ready")
  agent.heldLists.shift()!()
  await until(() => agent.unread() === 0)
  await tick()

  expect(store.getState().sessions[SESSION]).toMatchObject({ cwd: PICKED_DIR, missing: false, readiness: "ready" })
  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: PICKED_DIR })])
  expect(store.getState().chatError).toBeNull()
})

/** A store whose server says another process, `HOLDER_PID`, holds `HELD_SESSION`. */
function heldStart(agent: ScriptedAgent, overrides: Partial<StoreDeps> = {}) {
  agent.heldElsewhere.add(HELD_SESSION)
  const fetch = async (path: string | URL | Request) =>
    path === HELD_PATH
      ? Response.json([{ id: HELD_SESSION, pid: HOLDER_PID, takeOver: true }])
      : Response.json({ ticket: "ticket" })
  return start(agent, { fetch: fetch as typeof globalThis.fetch, ...overrides })
}

const heldSession = (store: AppStore) => store.getState().sessions[HELD_SESSION]!
const heldTranscript = (store: AppStore) =>
  heldSession(store).items.map((item) => (item.type === "message" ? [item.role, item.text] : item.type))

test("a session another process holds shows read-only from storage and names that process", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)

  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  expect(agent.received.filter((request) => request.method !== "initialize").map(({ method, params }) => [method, params])).toEqual([
    ["session/load", { sessionId: HELD_SESSION, cwd: DIR, mcpServers: [] }],
    [SESSION_READ, { sessionId: HELD_SESSION, cwd: DIR, follow: true }],
  ])
  expect(heldTranscript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
  ])
  expect(heldSession(store).heldBy).toEqual({ pid: HOLDER_PID, takeOver: true })
  expect(store.getState().chatError).toBeNull()
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
})

test("opening a held session again loads it, and it takes prompts once its holder let go", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  agent.heldElsewhere.delete(HELD_SESSION)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "ready")

  expect(agent.methods().slice(agent.methods().indexOf(SESSION_READ) + 1)).toEqual([SESSION_UNFOLLOW, "session/load", "_caudra/queue/list"])
  expect(agent.loads().length).toBe(2)
  expect(heldSession(store).heldBy).toBeNull()
  expect(heldTranscript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
  ])
  expect(store.getState().send(FIRST_PROMPT)).toBe(true)
})

/** A held store whose server answers a take-over of `HELD_SESSION` with
 * `answer`, recording what each asked for. */
function takeOverStart(agent: ScriptedAgent, answer: () => Response) {
  const asked: unknown[] = []
  const fetch = async (path: string | URL | Request, init?: RequestInit) => {
    if (path === takeOverPath(HELD_SESSION)) {
      asked.push([init?.method, JSON.parse(String(init?.body))])
      return answer()
    }
    if (path === sessionPath(HELD_SESSION)) {
      return Response.json({ cwd: LINKED_DIR, remote: false })
    }
    return path === HELD_PATH
      ? Response.json([{ id: HELD_SESSION, pid: HOLDER_PID, takeOver: true }])
      : Response.json({ ticket: "ticket" })
  }
  return { ...heldStart(agent, { fetch: fetch as typeof globalThis.fetch }), asked }
}

test("taking over a held session asks its terminal to let go as asked, then loads it here once", async () => {
  const agent = new ScriptedAgent()
  const { store, asked } = takeOverStart(agent, () => {
    agent.heldElsewhere.delete(HELD_SESSION)
    return Response.json({ writeVersion: WRITE_VERSION })
  })
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  agent.push(holderUpdate(HOLDER_PID, MARK_ID))
  agent.push(followedChunk(STREAMED))
  await until(() => heldTranscript(store).at(-1)?.[1] === STREAMED)
  expect(heldSession(store).heldBy).toEqual({ pid: HOLDER_PID, takeOver: true })

  await store.getState().takeOver(HELD_SESSION, "now")
  await until(() => heldSession(store).readiness === "ready")

  expect(asked).toEqual([["POST", { when: "now" }]])
  expect(agent.loads().length).toBe(2)
  expect(agent.methods().slice(agent.methods().indexOf(SESSION_READ) + 1)).toEqual([SESSION_UNFOLLOW, "session/load", "_caudra/queue/list"])
  expect(heldSession(store).heldBy).toBeNull()
  expect(heldTranscript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
  ])
  expect(store.getState().send(FIRST_PROMPT)).toBe(true)
})

test("taking over a held session the page has no directory for loads it where the server keeps it", async () => {
  const agent = new ScriptedAgent()
  const { store } = takeOverStart(agent, () => {
    agent.heldElsewhere.delete(HELD_SESSION)
    return Response.json({ writeVersion: WRITE_VERSION })
  })
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")
  store.setState({ sessions: { ...store.getState().sessions, [HELD_SESSION]: { ...heldSession(store), cwd: null } } })

  await store.getState().takeOver(HELD_SESSION, "now")
  await until(() => heldSession(store).readiness === "ready")

  expect(agent.loads().at(-1)).toMatchObject({ sessionId: HELD_SESSION, cwd: LINKED_DIR })
})

test("a take-over the terminal refuses leaves the session read-only and says why", async () => {
  const agent = new ScriptedAgent()
  const { store } = takeOverStart(agent, () => new Response(KEPT, { status: GATEWAY_TIMEOUT }))
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  await expect(store.getState().takeOver(HELD_SESSION, "idle")).rejects.toThrow(KEPT)

  expect(agent.loads().length).toBe(1)
  expect(heldSession(store).readiness).toBe("held")
  expect(heldSession(store).heldBy).toEqual({ pid: HOLDER_PID, takeOver: true })
})

/** A chunk of the followed reply, which storage's first copy marks as replacing what streamed. */
function followedChunk(text: string, meta?: unknown): AnyMessage {
  return {
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId: HELD_SESSION,
      update: { sessionUpdate: "agent_message_chunk", messageId: STREAMED_MESSAGE, content: { type: "text", text } },
      ...(meta === undefined ? {} : { _meta: meta }),
    },
  }
}

function notice(method: string, params: Record<string, unknown>): AnyMessage {
  return { jsonrpc: "2.0", method, params: { sessionId: HELD_SESSION, ...params } }
}

function holderUpdate(pid: number | null, markId: string): AnyMessage {
  return notice("session/update", {
    update: { sessionUpdate: "session_info_update" },
    _meta: { caudra: { holder: pid === null ? null : { pid }, markId } },
  })
}

test("a held session follows its holder: a reply shows as it streams, its stored copy once, and a release says so", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  agent.push(turnStarted(HELD_SESSION))
  agent.push(followedChunk(STREAMED.slice(0, 3)))
  agent.push(followedChunk(STREAMED.slice(3)))
  await until(() => heldTranscript(store).length === 3)
  const streaming = heldSession(store)
  agent.push(followedChunk(STORED, { caudra: { retire: [STREAMED_MESSAGE] } }))
  agent.push(notice(TURN_ENDED, { promptId: null, stopReason: "end_turn" }))
  agent.push(holderUpdate(null, `${MARK_ID}-released`))
  await until(() => heldSession(store).released)

  expect(streaming.turn).not.toBeNull()
  expect(streaming.items.at(-1)).toMatchObject({ role: "agent", text: STREAMED })
  expect(heldTranscript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
    ["agent", STORED],
  ])
  expect(heldSession(store)).toMatchObject({ readiness: "held", turn: null })
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
})

test("a server holder update restores a released session without reopening the page", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")
  agent.push(holderUpdate(null, `${MARK_ID}-released`))
  await until(() => heldSession(store).released)
  agent.push(holderUpdate(HOLDER_PID, MARK_ID))
  agent.push(followedChunk(STREAMED))
  await until(() => heldTranscript(store).at(-1)?.[1] === STREAMED)

  expect(heldSession(store)).toMatchObject({ readiness: "held", heldBy: { pid: HOLDER_PID }, released: false })
  expect(agent.loads()).toHaveLength(1)
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
})

test.each([false, true])("ordered capability restores Take over after an unknown holder (buffered: %s)", async (buffered) => {
  const agent = new ScriptedAgent()
  if (buffered) agent.heldReads = []
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => buffered ? agent.heldReads!.length === 1 : heldSession(store).readiness === "held")
  for (const [pid, takeOver] of [[null, false], [HOLDER_PID, true]] as const) {
    agent.push(notice("session/update", {
      update: { sessionUpdate: "session_info_update" },
      _meta: { caudra: { holder: { pid, takeOver }, markId: `${MARK_ID}-${pid}` } },
    }))
  }
  agent.push(followedChunk(STREAMED))
  await until(() => agent.unread() === 0)
  await tick()
  if (buffered) agent.heldReads!.shift()!()
  await until(() => heldTranscript(store).at(-1)?.[1] === STREAMED)

  expect(heldSession(store)).toMatchObject({ heldBy: { pid: HOLDER_PID, takeOver: true }, released: false, readiness: "held" })
  expect(agent.loads()).toHaveLength(1)
})

test("a buffered ownership snapshot beats the stale holder lookup when a read settles", async () => {
  const agent = new ScriptedAgent()
  agent.heldReads = []
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldReads!.length === 1)
  agent.push(holderUpdate(null, MARK_ID))
  await until(() => agent.unread() === 0)
  await tick()
  agent.heldReads.shift()!()
  await until(() => heldSession(store).readiness === "held")

  expect(heldSession(store).released).toBe(true)
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
})

test("a held snapshot without a known pid replaces the stale lookup without releasing the session", async () => {
  const agent = new ScriptedAgent()
  agent.heldReads = []
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldReads!.length === 1)
  agent.push(notice("session/update", {
    update: { sessionUpdate: "session_info_update" },
    _meta: { caudra: { holder: { pid: null }, markId: MARK_ID } },
  }))
  await until(() => agent.unread() === 0)
  await tick()
  agent.heldReads.shift()!()
  await until(() => heldSession(store).readiness === "held")

  expect(heldSession(store)).toMatchObject({ heldBy: { pid: null }, released: false })
})

test("a mark that more than one chunk carries retires what streamed once, so every chunk shows", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")
  const mark = { caudra: { retire: [STREAMED_MESSAGE], markId: MARK_ID } }

  agent.push(followedChunk(STREAMED))
  agent.push(followedChunk(STORED_HEAD, mark))
  agent.push(followedChunk(STORED_TAIL, mark))
  await until(() => heldTranscript(store).at(-1)?.[1].endsWith(STORED_TAIL) === true)

  expect(heldTranscript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
    ["agent", STORED_HEAD + STORED_TAIL],
  ])
})

const FOLLOWED_PROMPT = "rename foo"
const PROMPT_MESSAGE = "prompt-message"

/** A prompt the followed turn answers, whole, retiring any copy of it shown before. */
function followedPrompt(markId: string): AnyMessage {
  return {
    jsonrpc: "2.0",
    method: "session/update",
    params: {
      sessionId: HELD_SESSION,
      update: {
        sessionUpdate: "user_message_chunk",
        messageId: PROMPT_MESSAGE,
        content: { type: "text", text: FOLLOWED_PROMPT },
      },
      _meta: { caudra: { retire: [PROMPT_MESSAGE], markId } },
    },
  }
}

test("a prompt told again, as after the terminal reconnects, shows once where it first showed", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  agent.push(followedPrompt(`${MARK_ID}-first`))
  agent.push(followedChunk(STREAMED))
  agent.push(followedPrompt(`${MARK_ID}-again`))
  agent.push(followedChunk(STORED, { caudra: { retire: [STREAMED_MESSAGE] } }))
  await until(() => heldTranscript(store).at(-1)?.[1] === STORED)

  expect(heldTranscript(store)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
    ["user", FOLLOWED_PROMPT],
    ["agent", STORED],
  ])
})

test("a held session whose storage no longer starts with what it showed shows again from the start", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  agent.push(followedChunk(STORED, { caudra: { reset: true } }))
  await until(() => heldTranscript(store).length === 1)
  expect(heldTranscript(store)).toEqual([["agent", STORED]])
  expect(heldSession(store).readiness).toBe("held")
})

test("a revoke reset and the new holder's update stay ordered through the ACP SDK", async () => {
  const agent = new ScriptedAgent()
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")
  agent.push(followedChunk(STREAMED))
  await until(() => heldTranscript(store).at(-1)?.[1] === STREAMED)

  agent.push(notice("session/update", {
    update: { sessionUpdate: "session_info_update" },
    _meta: { caudra: { reset: true, markId: MARK_ID } },
  }))
  agent.push(followedChunk(STORED))
  await until(() => agent.unread() === 0)
  await tick()

  expect(heldTranscript(store)).toEqual([["agent", STORED]])
})

test("a held session released while its read is still on its way stops being followed", async () => {
  const agent = new ScriptedAgent()
  agent.heldReads = []
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => agent.methods().includes(SESSION_READ))

  await store.getState().release(HELD_SESSION)
  await until(() => agent.methods().includes(SESSION_UNFOLLOW))

  expect(agent.methods().slice(agent.methods().indexOf(SESSION_READ))).toEqual([SESSION_READ, SESSION_UNFOLLOW])
})

test.each([
  ["fails", { code: INTERNAL_ERROR, message: REFUSED }],
  ["is not followed", undefined],
] as const)("a stale read that %s after a newer one began leaves the newer one followed", async (_, error) => {
  const agent = new ScriptedAgent()
  agent.heldReads = []
  agent.readResult = { notFollowed: TOO_MANY_FOLLOWED }
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldReads!.length === 1)
  await store.getState().release(HELD_SESSION)
  agent.readResult = {}
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldReads!.length === 2)
  const [stale, newer] = agent.heldReads!

  stale(error)
  newer()
  await until(() => heldSession(store)?.readiness === "held")
  const unfollows = () => agent.methods().filter((method) => method === SESSION_UNFOLLOW).length
  const before = unfollows()
  await store.getState().release(HELD_SESSION)

  await until(() => unfollows() === before + 1)
})

test("a held session the server cannot follow shows what it stored, saying it does not follow", async () => {
  const agent = new ScriptedAgent()
  agent.readResult = { notFollowed: TOO_MANY_FOLLOWED }
  const { store } = heldStart(agent)
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  expect(heldTranscript(store)).toEqual([["user", SAID], ["agent", REPLIED], "notice"])
  expect(heldSession(store).items.at(-1)).toMatchObject({ text: NOT_FOLLOWED_TEXT })
  expect(agent.methods()).not.toContain(SESSION_UNFOLLOW)
})

test("a link to a held session shows it read-only where the server lists it", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [[{ sessionId: HELD_SESSION, cwd: LINKED_DIR }]]
  const { store } = heldStart(agent, { route: { read: () => HELD_SESSION, write: () => undefined } })

  store.getState().resume()
  await until(() => heldSession(store)?.readiness === "held")

  expect(agent.received.find((request) => request.method === SESSION_READ)!.params).toEqual({
    sessionId: HELD_SESSION,
    cwd: LINKED_DIR,
    follow: true,
  })
  expect(store.getState().activeSessionId).toBe(HELD_SESSION)
  expect(heldSession(store).heldBy).toEqual({ pid: HOLDER_PID, takeOver: true })
})

test.each([
  ["its whole data", NO_DIRECTORY, `${BARE_INVALID}: ${NO_DIRECTORY}`],
  ["the details of its data", { details: NO_DIRECTORY }, `${BARE_INVALID}: ${NO_DIRECTORY}`],
  ["details its message already says", { details: BARE_INVALID }, BARE_INVALID],
  ["no reason", undefined, BARE_INVALID],
])("a load that fails with %s says why once, where it tried", async (_, data, said) => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  agent.failedLoads = { code: INVALID_PARAMS, message: BARE_INVALID, data }

  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).failure !== null)

  expect(heldSession(store)).toMatchObject({ readiness: "failed", failure: openFailure(DIR, said) })
})

/** What the chat pane shows at `selector` for the open session, if anything. */
function paneText(store: AppStore, selector: string): string | null {
  store.getInitialState = store.getState
  const page = document.createElement("div")
  page.innerHTML = renderToStaticMarkup(createElement(StoreContext.Provider, { value: store }, createElement(ChatPane, { intro: null })))
  return page.querySelector(selector)?.textContent ?? null
}

/** What the chat pane's status line says for the open session, if anything. */
function chatStatus(store: AppStore): string | null {
  return paneText(store, CHAT_STATUS)
}

test("a held session's read gets its own tries, however many its load used", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, pendingTimers, fireTimers } = heldStart(agent)
  agent.refusals = TRY_AGAIN_ATTEMPTS - 1
  agent.readRefusals = TRY_AGAIN_ATTEMPTS

  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  for (let waits = 0; waits < WAITS_BOUND && heldSession(store).failure === null; waits++) {
    await until(() => pendingTimers().length > 0 || heldSession(store).failure !== null)
    fireTimers()
  }

  const backOffs = Array.from({ length: TRY_AGAIN_ATTEMPTS - 1 }, (_, index) => TRY_AGAIN_FIRST_MS * 2 ** index)
  expect(retries).toEqual([...backOffs, ...backOffs])
  expect(agent.loads()).toHaveLength(TRY_AGAIN_ATTEMPTS)
  expect(agent.requests(SESSION_READ)).toHaveLength(TRY_AGAIN_ATTEMPTS)
  expect(heldSession(store)).toMatchObject({ readiness: "failed", catchingUp: false, failure: openFailure(DIR, REFUSED) })
})

test("a failed load's reason shows only while its session is open", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  agent.failedLoads = { code: INVALID_PARAMS, message: BARE_INVALID }
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).failure !== null)
  expect(chatStatus(store)).toBe(openFailure(DIR, BARE_INVALID))

  agent.failedLoads = null
  store.getState().open({ id: OTHER_SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[OTHER_SESSION]!.readiness === "ready")

  expect(chatStatus(store)).toBeNull()
  expect(heldSession(store).failure).toBe(openFailure(DIR, BARE_INVALID))
})

test("a session opened again after its load failed stops showing why while it loads", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  agent.failedLoads = { code: INVALID_PARAMS, message: BARE_INVALID }
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).failure !== null)

  agent.failedLoads = null
  agent.heldLoads = []
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldLoads!.length === 1)
  expect(heldSession(store).readiness).toBe("loading")
  expect(chatStatus(store)).toBeNull()
  agent.heldLoads[0]!()
  await until(() => heldSession(store).readiness === "ready")

  expect(heldSession(store).failure).toBeNull()
  expect(chatStatus(store)).toBeNull()
})

test("a load that fails once another session is open leaves the open session's status alone", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().listSessions()
  agent.heldLoads = []
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  store.getState().open({ id: OTHER_SESSION, cwd: DIR, title: null })
  await until(() => agent.heldLoads!.length === 2)
  const [inactive, active] = agent.heldLoads

  active!()
  await until(() => store.getState().sessions[OTHER_SESSION]!.readiness === "ready")
  inactive!({ code: INVALID_PARAMS, message: BARE_INVALID })
  await until(() => heldSession(store).failure !== null)

  expect(store.getState().activeSessionId).toBe(OTHER_SESSION)
  expect(chatStatus(store)).toBeNull()
})

test("the list names a session by its first prompt, keeps its title, and pages where the server says", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [
    [{ sessionId: SESSION, cwd: DIR, title: LISTED_TITLE, _meta: { caudra: { firstPrompt: FIRST_PROMPT } } }],
    [{ sessionId: HELD_SESSION, cwd: DIR }],
  ]
  const { store } = start(agent)

  const first = await store.getState().listSessions()
  const next = await store.getState().listSessions(first.nextCursor!)

  expect(first).toEqual({ sessions: [{ id: SESSION, cwd: DIR, title: LISTED_TITLE, name: FIRST_PROMPT }], nextCursor: "1" })
  expect(next).toEqual({ sessions: [{ id: HELD_SESSION, cwd: DIR, title: null, name: HELD_SESSION }], nextCursor: null })
  expect(agent.requests("session/list")).toEqual([{}, { cursor: "1" }])
})

test("a new session that could not start stops saying why once a session opens", async () => {
  const agent = new ScriptedAgent()
  const { store, retries, fireTimers } = start(agent)
  agent.busyStarts = TRY_AGAIN_ATTEMPTS
  const opening = store.getState().newSession(DIR)
  for (let waits = 1; waits < TRY_AGAIN_ATTEMPTS; waits++) {
    await until(() => retries.length === waits)
    fireTimers()
  }
  await opening
  expect(chatStatus(store)).toBe(BUSY)

  store.getState().open({ id: OTHER_SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[OTHER_SESSION]!.readiness === "ready")

  expect(chatStatus(store)).toBeNull()
})

/** A store whose server answers where session `SESSION` works now only once
 * the test says. */
function placingStart(agent: ScriptedAgent) {
  const asked: string[] = []
  const answers: ((response: Response) => void)[] = []
  const fetch = async (path: string | URL | Request) => {
    asked.push(String(path))
    if (path === sessionPath(SESSION)) {
      return new Promise<Response>((resolve) => answers.push(resolve))
    }
    if (String(path).startsWith(SESSIONS_PREFIX) && path !== HELD_PATH) {
      return new Response(NOT_SAVED, { status: NOT_FOUND })
    }
    return Response.json(path === HELD_PATH ? [] : { ticket: "ticket" })
  }
  const started = start(agent, { fetch: fetch as typeof globalThis.fetch })
  return { ...started, answers, directoryAsks: () => asked.filter((path) => path === sessionPath(SESSION)).length }
}

/** A store showing session `SESSION`, started in `WORKTREE`, which the
 * listing still names, as `placingStart` answers. */
async function closedStart(agent: ScriptedAgent) {
  agent.listed = [[{ sessionId: SESSION, cwd: WORKTREE }]]
  const started = placingStart(agent)
  await started.store.getState().newSession(WORKTREE)
  agent.push({ jsonrpc: "2.0", method: SESSION_CLOSED, params: { sessionId: SESSION, worktree: WORKTREE } })
  await until(() => started.store.getState().sessions[SESSION]!.readiness === "closed")
  return started
}

const closedSession = (store: AppStore) => store.getState().sessions[SESSION]!

test("a session the server closed says why and takes no prompt until reopened", async () => {
  const agent = new ScriptedAgent()
  const { store } = await closedStart(agent)

  expect(closedSession(store)).toMatchObject({ readiness: "closed", closedFor: WORKTREE })
  expect(store.getState().send(FIRST_PROMPT)).toBe(false)
  expect(agent.requests("session/prompt")).toEqual([])
})

test("a session the server closed opens in no terminal until reopened", async () => {
  const agent = new ScriptedAgent()
  const { store } = await closedStart(agent)
  const view = store.getState().view

  const refusal = terminalRefusal(store.getState(), closedSession(store))
  await store.getState().openInTerminal(SESSION)

  expect(refusal).toBe(CLOSED_REFUSAL)
  expect(store.getState().view).toEqual(view)
  expect(store.getState().terminalError).toBeNull()
  expect(agent.requests(SESSION_CLOSE)).toEqual([])
})

test.each([
  ["Reopen", (store: AppStore) => store.getState().reopen()],
  ["the stale listed row", (store: AppStore) => store.getState().open({ id: SESSION, cwd: WORKTREE, title: null })],
])("%s loads a closed session where the server moved it, never where the listing still says", async (_, reopen) => {
  const agent = new ScriptedAgent()
  const { store, answers, directoryAsks } = await closedStart(agent)

  reopen(store)
  reopen(store)
  await until(() => answers.length === 1)
  await tick()
  expect(closedSession(store).readiness).toBe("closed")
  expect(agent.loads()).toEqual([])
  answers[0]!(moved())
  await until(() => closedSession(store).readiness === "ready")

  expect(directoryAsks()).toBe(1)
  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: MOVED_DIR })])
  expect(closedSession(store)).toMatchObject({ cwd: MOVED_DIR, closedFor: null })
  expect(store.getState().send(FIRST_PROMPT)).toBe(true)
})

test("a reconnect while the server is asked where a closed session moved loads it only from there", async () => {
  const agent = new ScriptedAgent()
  const { store, answers, fireTimers } = await closedStart(agent)
  store.getState().reopen()
  await until(() => answers.length === 1)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => store.getState().chatConnection === "open")
  await tick()
  expect(agent.loads()).toEqual([])
  answers[0]!(moved())
  await until(() => closedSession(store).readiness === "ready")

  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: MOVED_DIR })])
})

test("a closed session the server cannot place says why, stays closed, and reopens on asking again", async () => {
  const agent = new ScriptedAgent()
  const { store, answers } = await closedStart(agent)

  store.getState().reopen()
  await until(() => answers.length === 1)
  answers[0]!(new Response(`${NOT_SAVED}\n`, { status: NOT_FOUND }))
  await until(() => closedSession(store).failure !== null)
  expect(closedSession(store)).toMatchObject({ readiness: "closed", failure: NOT_SAVED })
  expect(chatStatus(store)).toBe(NOT_SAVED)
  store.getState().reopen()
  await until(() => answers.length === 2)
  answers[1]!(moved())
  await until(() => closedSession(store).readiness === "ready")

  expect(closedSession(store).failure).toBeNull()
  expect(agent.loads()).toEqual([expect.objectContaining({ cwd: MOVED_DIR })])
})

test("a reconnect that missed the close notice loads its session where the server moved it", async () => {
  const agent = new ScriptedAgent()
  const { store, answers, fireTimers } = placingStart(agent)
  await store.getState().newSession(WORKTREE)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => answers.length === 1)
  await tick()
  expect(agent.loads()).toEqual([])
  answers[0]!(moved())
  await until(() => closedSession(store).readiness === "ready")

  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: MOVED_DIR })])
  expect(closedSession(store).cwd).toBe(MOVED_DIR)
})

test.each([
  ["an updated", MOVED_DIR],
  ["a stale", WORKTREE],
])("a session whose load failed loads again from %s row where the server says it works now", async (_, row) => {
  const agent = new ScriptedAgent()
  const { store, answers } = placingStart(agent)
  await store.getState().listSessions()
  agent.failedLoads = { code: INTERNAL_ERROR, message: NO_DIRECTORY }
  store.getState().open({ id: SESSION, cwd: WORKTREE, title: null })
  await until(() => closedSession(store).failure !== null)
  agent.failedLoads = null

  store.getState().open({ id: SESSION, cwd: row, title: null })
  await until(() => answers.length === 1)
  expect(closedSession(store).cwd).toBe(row)
  answers[0]!(moved())
  await until(() => closedSession(store).readiness === "ready")

  expect(agent.loads()).toEqual([
    expect.objectContaining({ sessionId: SESSION, cwd: WORKTREE }),
    expect.objectContaining({ sessionId: SESSION, cwd: MOVED_DIR }),
  ])
})

test.each([
  ["in a remote workspace", () => Response.json({ cwd: REMOTE_CWD, remote: true })],
  ["the server has not saved", () => new Response(NOT_SAVED, { status: NOT_FOUND })],
])("a reconnect loads a session %s where the page has it", async (_, answer) => {
  const agent = new ScriptedAgent()
  const { store, answers, fireTimers } = placingStart(agent)
  await store.getState().newSession(WORKTREE)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => answers.length === 1)
  answers[0]!(answer())
  await until(() => closedSession(store).readiness !== "loading")

  expect(closedSession(store)).toMatchObject({ readiness: "ready", cwd: WORKTREE, failure: null })
  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: WORKTREE })])
})

test("a reconnect restores every other session while one waits to hear where it moved", async () => {
  const agent = new ScriptedAgent()
  const { store, answers, fireTimers } = placingStart(agent)
  await store.getState().newSession(WORKTREE)
  await store.getState().newSession(DIR)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => answers.length === 1 && store.getState().sessions[SECOND_SESSION]!.readiness === "ready")
  expect(closedSession(store).readiness).toBe("loading")
  answers[0]!(moved())
  await until(() => closedSession(store).readiness === "ready")

  expect(agent.loads()).toEqual([
    expect.objectContaining({ sessionId: SECOND_SESSION, cwd: DIR }),
    expect.objectContaining({ sessionId: SESSION, cwd: MOVED_DIR }),
  ])
})

test("a reconnect asks where only so many sessions work at once", async () => {
  const agent = new ScriptedAgent()
  const answers: ((response: Response) => void)[] = []
  const fetch = async (path: string | URL | Request) => {
    if (String(path).startsWith(SESSIONS_PREFIX) && path !== HELD_PATH) {
      return new Promise<Response>((resolve) => answers.push(resolve))
    }
    return Response.json(path === HELD_PATH ? [] : { ticket: "ticket" })
  }
  const { store, fireTimers } = start(agent, { fetch: fetch as typeof globalThis.fetch })
  for (let opened = 0; opened <= DIRECTORY_ASKS_AT_ONCE; opened++) {
    await store.getState().newSession(DIR)
  }

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => answers.length === DIRECTORY_ASKS_AT_ONCE)
  await tick()
  const atOnce = answers.length
  answers[0]!(new Response(NOT_SAVED, { status: NOT_FOUND }))
  await until(() => answers.length === DIRECTORY_ASKS_AT_ONCE + 1)

  expect(atOnce).toBe(DIRECTORY_ASKS_AT_ONCE)
})

/** A store whose server never answers where the `hanging` sessions work,
 * though an ask the page gives up ends, and says the rest are not saved. */
function hangingStart(agent: ScriptedAgent, hanging: (path: string) => boolean) {
  const asked: string[] = []
  const live = new Map<string, number>()
  let mostAtOnce = 0
  const fetch = async (path: string | URL | Request, init?: RequestInit) => {
    const route = String(path)
    if (!route.startsWith(SESSIONS_PREFIX) || route === HELD_PATH) {
      return Response.json(route === HELD_PATH ? [] : { ticket: "ticket" })
    }
    asked.push(route)
    if (!hanging(route)) {
      return new Response(NOT_SAVED, { status: NOT_FOUND })
    }
    const now = (live.get(route) ?? 0) + 1
    live.set(route, now)
    mostAtOnce = Math.max(mostAtOnce, now)
    return new Promise<Response>((_, reject) => {
      init?.signal?.addEventListener("abort", () => {
        live.set(route, live.get(route)! - 1)
        reject(init.signal!.reason)
      })
    })
  }
  const started = start(agent, { fetch: fetch as typeof globalThis.fetch })
  const waiting = () => [...live.values()].reduce((sum, count) => sum + count, 0)
  return { ...started, asked, waiting, mostAtOnce: () => mostAtOnce }
}

test("reconnects while one session's ask hangs restore the others at once, asking for it once at a time", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers, mostAtOnce } = hangingStart(agent, (path) => path === sessionPath(SESSION))
  await store.getState().newSession(WORKTREE)
  await store.getState().newSession(DIR)
  const second = () => store.getState().sessions[SECOND_SESSION]!.readiness

  for (let dropped = 0; dropped <= DIRECTORY_ASKS_AT_ONCE; dropped++) {
    agent.dropLatest()
    await until(() => store.getState().chatConnection === "reconnecting")
    fireTimers()
    await until(() => store.getState().chatConnection === "open" && second() === "ready")
  }

  expect(closedSession(store).readiness).toBe("loading")
  expect(mostAtOnce()).toBe(1)
})

test("a dropped socket gives up its asks, and those still waiting their turn are never sent", async () => {
  const agent = new ScriptedAgent()
  const { store, asked, waiting, fireTimers } = hangingStart(agent, () => true)
  for (let opened = 0; opened <= DIRECTORY_ASKS_AT_ONCE; opened++) {
    await store.getState().newSession(DIR)
  }
  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => asked.length === DIRECTORY_ASKS_AT_ONCE)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  await tick()

  expect(waiting()).toBe(0)
  expect(asked.length).toBe(DIRECTORY_ASKS_AT_ONCE)
})

test("Reopen loads a closed session in a remote workspace where the page has it", async () => {
  const agent = new ScriptedAgent()
  const { store, answers } = await closedStart(agent)

  store.getState().reopen()
  await until(() => answers.length === 1)
  answers[0]!(Response.json({ cwd: REMOTE_CWD, remote: true }))
  await until(() => closedSession(store).readiness === "ready")

  expect(agent.loads()).toEqual([expect.objectContaining({ sessionId: SESSION, cwd: WORKTREE })])
  expect(closedSession(store).cwd).toBe(WORKTREE)
})

/** A server that signed this browser out: every request gets 401. */
function signedOutServer(): typeof globalThis.fetch {
  const fetch = async (_path: string | URL | Request) => new Response(null, { status: UNAUTHORIZED })
  return fetch as typeof globalThis.fetch
}

test("a chat ticket refused with 401 shows the sign-in, not an error", async () => {
  const { store } = start(new ScriptedAgent(), { fetch: signedOutServer() })

  await store.getState().newSession(DIR)
  await until(() => store.getState().connection === "signed-out")

  expect(store.getState().chatError).toBeNull()
})

test("a session list refused with 401 shows the sign-in, not an error", async () => {
  const { store } = start(new ScriptedAgent(), { fetch: signedOutServer() })

  await store.getState().refreshSessions()
  await until(() => store.getState().connection === "signed-out")

  expect(store.getState().listError).toBeNull()
})

test("signing out clears what failed while signed in", async () => {
  let status = 200
  const fetch = (async (path: string | URL | Request) =>
    path === INFO_PATH
      ? Response.json({ version: "0", pid: 1, started_at: "", ephemeral: false }, { status })
      : Response.json({ ticket: "ticket" })) as typeof globalThis.fetch
  const { store } = start(new ScriptedAgent(), { fetch })
  await store.getState().refresh()
  store.setState({ chatError: BUSY, listError: BUSY, devicesError: BUSY })

  status = UNAUTHORIZED
  await store.getState().refresh()

  expect(store.getState()).toMatchObject({ connection: "signed-out", chatError: null, listError: null, devicesError: null })
})

/** A page talking to the server's own agent and to `linked`, on `LINKED`. */
function startLinked(own: ScriptedAgent, linked: ScriptedAgent) {
  const nodes: NodeId[] = []
  const started = start(own, {
    fetch: (async (path: string | URL | Request) =>
      String(path).startsWith(projectsPath(LINKED)) ? Response.json([]) : Response.json({ ticket: "ticket" })) as typeof globalThis.fetch,
    openSocket: async (_, node) => {
      nodes.push(node)
      return node === LINKED ? linked.socket() : own.socket()
    },
  })
  started.store.setState({ nodeListing: { kind: "listed", nodes: [LINKED_NODE] } })
  return { ...started, nodes }
}

async function openLinked(store: AppStore) {
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: LINKED })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
}

test.each([false, true])("a linked owner overrides a self listing, including an in-flight held refusal (%s)", async (late) => {
  const own = new ScriptedAgent()
  own.heldLoads = []
  const linked = new ScriptedAgent()
  const { store, nodes } = startLinked(own, linked)
  const statuses = { [SESSION]: {
    session: SESSION, node: LINKED, state: "idle" as const, subagents: [], more: 0, holder: "terminal" as const,
    held_by: { node: LINKED, instance: INSTANCE, kind: "tui" as const, pid: HOLDER_PID },
  } }
  if (!late) store.setState({ statuses })
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: SELF_NODE, instance: SECOND_INSTANCE })
  if (late) {
    await until(() => own.heldLoads!.length === 1)
    store.setState({ statuses })
    own.heldLoads[0]!({ code: SESSION_IN_USE, message: IN_USE })
  }
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")

  expect(store.getState().sessions[SESSION]).toMatchObject({ node: LINKED, instance: INSTANCE, heldBy: null })
  expect(nodes).toEqual(late ? [SELF_NODE, LINKED] : [LINKED])
  expect(own.requests(SESSION_READ)).toEqual([])
  expect(linked.loads()).toHaveLength(1)
  expect(store.getState().send(FIRST_PROMPT)).toBe(true)
  await until(() => linked.requests("session/prompt").length === 1)
  expect(own.requests("session/prompt")).toEqual([])
})

test("an owner's held refusal never falls back to read-only storage", async () => {
  const linked = new ScriptedAgent()
  linked.heldElsewhere.add(SESSION)
  const { store } = startLinked(new ScriptedAgent(), linked)
  store.setState({ statuses: { [SESSION]: {
    session: SESSION, node: LINKED, state: "idle", subagents: [], more: 0, holder: "terminal",
    held_by: { node: LINKED, instance: INSTANCE, kind: "tui", pid: HOLDER_PID },
  } } })
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: SELF_NODE })
  await until(() => store.getState().sessions[SESSION]?.readiness === "failed")
  expect(linked.requests(SESSION_READ)).toEqual([])
  expect(store.getState().sessions[SESSION]?.failure).toContain(IN_USE)
})

test("a session on a linked node loads over that node's socket, and its asks answer there", async () => {
  const own = new ScriptedAgent()
  const linked = new ScriptedAgent()
  const { store, nodes } = startLinked(own, linked)

  await openLinked(store)
  linked.push(permission(SESSION))
  await until(() => store.getState().sessions[SESSION]!.asks.length === 1)
  const [ask] = store.getState().sessions[SESSION]!.asks
  store.getState().answer(ask!.requestId, ALLOWED)

  expect(nodes).toEqual([LINKED])
  expect(linked.loads().map((params) => params.sessionId)).toEqual([SESSION])
  expect(own.methods()).toEqual([])
  expect(ask!.requestId).toBe(`${LINKED_KEY}:${ASKED}`)
  expect(await answered(linked)).toEqual([{ jsonrpc: "2.0", id: ASKED, result: ALLOWED }])
  expect(store.getState().chatConnection).toBe("idle")
  expect(store.getState().nodeChats[LINKED_KEY]?.connection).toBe("open")
})

test("a linked node's lost link reconnects with backoff", async () => {
  const own = new ScriptedAgent()
  const linked = new ScriptedAgent()
  const { store, retries, fireTimers, nodes } = startLinked(own, linked)
  await openLinked(store)

  linked.dropLatest(LINK_LOST_CLOSE)
  await until(() => retries.length === 1)
  expect(store.getState().nodeChats[LINKED_KEY]).toMatchObject({ connection: "reconnecting", ended: null })
  fireTimers()
  await until(() => linked.loads().length === 2)

  expect(retries).toEqual([RETRY_FIRST_MS])
  expect(nodes).toEqual([LINKED, LINKED])
  expect(store.getState().nodeChats[LINKED_KEY]?.connection).toBe("open")
})

test.each([
  [LINK_REFUSED_CLOSE, "refused" as const],
  [LINK_VERSION_CLOSE, "version" as const],
])("a linked node's socket closed with %d says why and stops until the session is opened again", async (code, end) => {
  const own = new ScriptedAgent()
  const linked = new ScriptedAgent()
  const { store, retries, nodes } = startLinked(own, linked)
  await openLinked(store)

  linked.dropLatest(code)
  await until(() => store.getState().nodeChats[LINKED_KEY]?.ended === end)

  expect(retries).toEqual([])
  expect(store.getState().nodeChats[LINKED_KEY]?.connection).toBe("idle")
  expect(linkEndedText(store.getState(), LINKED, INSTANCE)).toBe(LINK_END_TEXT[end])
  expect(linkEndedText(store.getState(), SELF_NODE)).toBeNull()

  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: LINKED })
  await until(() => linked.loads().length === 2)
  expect(nodes).toEqual([LINKED, LINKED])
  expect(store.getState().nodeChats[LINKED_KEY]).toMatchObject({ connection: "open", ended: null })
})

test("two TUI instances keep separate sockets, questions, and reconnect loads", async () => {
  const own = new ScriptedAgent()
  const first = new ScriptedAgent()
  const second = new ScriptedAgent()
  const opened: (string | undefined)[] = []
  const { store, fireTimers, retries } = start(own, {
    openSocket: async (_, node, instance) => {
      expect(node).toBe(LINKED)
      opened.push(instance)
      return (instance === INSTANCE ? first : second).socket()
    },
    fetch: async (path) => String(path).includes("projects") ? Response.json([]) : Response.json({ ticket: "ticket", cwd: DIR }),
  })
  store.setState({
    nodeListing: { kind: "listed", nodes: [{ ...LINKED_NODE, instances: [
      { ...LINKED_NODE.instances[0]!, process_kind: "tui" },
      { ...LINKED_NODE.instances[0]!, process_kind: "tui", instance: SECOND_INSTANCE, pid: 2 },
    ] }] },
    statuses: Object.fromEntries([[SESSION, INSTANCE], [SECOND_SESSION, SECOND_INSTANCE]].map(([session, instance]) => [session!, {
      session: session!, node: LINKED, state: "idle", subagents: [], more: 0, holder: "terminal",
      held_by: { node: LINKED, instance: instance!, kind: "tui", pid: 1 },
    }])),
  })
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: LINKED })
  store.getState().open({ id: SECOND_SESSION, cwd: DIR, title: null, node: LINKED })
  await until(() => [SESSION, SECOND_SESSION].every((id) => store.getState().sessions[id]?.readiness === "ready"))
  first.push(permission(SESSION))
  second.push(permission(SECOND_SESSION))
  await until(() => [SESSION, SECOND_SESSION].every((id) => store.getState().sessions[id]!.asks.length === 1))
  const firstAsk = store.getState().sessions[SESSION]!.asks[0]!
  const secondAsk = store.getState().sessions[SECOND_SESSION]!.asks[0]!
  expect(firstAsk.requestId).not.toBe(secondAsk.requestId)
  store.getState().answer(firstAsk.requestId, ALLOWED)
  expect(await answered(first)).toHaveLength(1)
  expect(second.answers).toEqual([])
  first.dropLatest(LINK_LOST_CLOSE)
  await until(() => retries.length === 1)
  expect(store.getState().nodeChats[instanceKey(LINKED, SECOND_INSTANCE)]?.connection).toBe("open")
  fireTimers()
  await until(() => first.loads().length === 2)
  expect(opened).toEqual([INSTANCE, SECOND_INSTANCE, INSTANCE])
  expect(first.loads().map(({ sessionId }) => sessionId)).toEqual([SESSION, SESSION])
  expect(second.loads().map(({ sessionId }) => sessionId)).toEqual([SECOND_SESSION])
  expect(store.getState().sessions[SECOND_SESSION]!.asks).toHaveLength(1)
})

test("a selected host's refusal does not open another instance", async () => {
  const first = new ScriptedAgent()
  first.failedLoads = { code: -32004, message: REFUSED }
  const { store, nodes } = startLinked(new ScriptedAgent(), first)
  store.setState({ nodeListing: { kind: "listed", nodes: [{ ...LINKED_NODE, instances: [
    LINKED_NODE.instances[0]!, { ...LINKED_NODE.instances[0]!, instance: SECOND_INSTANCE },
  ] }] } })
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: LINKED, instance: INSTANCE })
  await until(() => store.getState().sessions[SESSION]?.readiness === "failed")
  expect(nodes).toEqual([LINKED])
  expect(first.loads()).toHaveLength(1)
  expect(store.getState().sessions[SESSION]?.failure).toContain(REFUSED)
})

test("a refused new session explains each candidate without opening a socket", async () => {
  const { store, nodes } = startLinked(new ScriptedAgent(), new ScriptedAgent())
  const first = LINKED_NODE.instances[0]!
  store.setState({ nodeListing: { kind: "listed", nodes: [{ ...LINKED_NODE, instances: [
    { ...first, policy: { ...first.policy, allow_new_sessions: false } },
    { ...first, instance: SECOND_INSTANCE, process_kind: "tui", pid: 2, policy: { ...first.policy, allow_new_sessions: false } },
  ] }] } })
  await store.getState().newSession(DIR, undefined, LINKED)
  expect(nodes).toEqual([])
  expect(store.getState().chatError).toBe(`Headless node (PID 1): ${NEW_SESSIONS_OFF}; TUI (PID 2): ${NEW_SESSIONS_OFF}`)
})

test("the first status snapshot routes a restored tab to its owner before nodes are listed", async () => {
  const linked = new ScriptedAgent()
  const opened: (string | undefined)[] = []
  const status = { session: SESSION, node: LINKED, state: "idle", subagents: [], more: 0, holder: "terminal", held_by: { node: LINKED, instance: INSTANCE, kind: "tui", pid: 1 } }
  const { store } = start(new ScriptedAgent(), {
    openSocket: async (_, node, instance) => {
      expect(node).toBe(LINKED)
      opened.push(instance)
      return linked.socket()
    },
    fetch: async (path) => String(path) === STATUS_PATH
      ? new Response(`event: ${SNAPSHOT_EVENT}\ndata: ${JSON.stringify([status])}\n\n`)
      : Response.json({ ticket: "ticket", cwd: DIR }),
  })
  store.setState({
    sessions: { [SESSION]: emptySession(SESSION, DIR) }, activeSessionId: SESSION,
    refreshNodes: async () => undefined,
    refreshProjectsFor: async () => undefined,
  })
  store.getState().followStatus()
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  expect(opened).toEqual([INSTANCE])
  expect(store.getState().sessions[SESSION]).toMatchObject({ node: LINKED, instance: INSTANCE })
})
