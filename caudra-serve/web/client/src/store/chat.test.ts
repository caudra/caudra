import { expect, test } from "bun:test"
import { PROTOCOL_VERSION, type AnyMessage, type SessionConfigOption } from "@agentclientprotocol/sdk"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"

import { TEST_PAGE } from "@/test/page"
import { TOO_BIG_CLOSE, type AcpSocket } from "@/acp/socket"
import { INTERRUPTION_ENDED, MODE_PLAN, SESSION_CLOSE, SESSION_CLOSED, SESSION_DEFAULTS, SESSION_DELETE, SESSION_DELIVERY, SESSION_HOST_ENDED, SESSION_UNSHOWN, STEER_DELIVERY } from "@/acp/wire"
import { activeTab, chatTab, tabId } from "@/center/model"
import {
  CLOSED_REFUSAL,
  createAppStore,
  INFO_PATH,
  openChildOf,
  UNAUTHORIZED,
  EPHEMERAL_REFUSAL,
  RECONNECTING_REFUSAL,
  RETRY_FIRST_MS,
  terminalRefusal,
  terminalTab,
  type AppStore,
  type StoreDeps,
  type TokenStorage,
} from "@/store"
import { LINK_LOST_CLOSE, LINK_REFUSED_CLOSE } from "@/lib/link-end"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { sessionOn, targetKey, type SocketTarget } from "@/nodes/routing"
import { heldPath, sessionPath, takeOverPath, type ListedSession } from "@/sessions/api"
import { startSession } from "@/sessions/start"
import type { SpaceId } from "@/spaces/api"
import { terminalsPath } from "@/terminal/api"
import { CLOSE_UNANSWERED, NOT_CONNECTED, openFailure, SESSION_IN_USE, TOO_BIG_TO_SHOW } from "@/store/chat"
import { BEFORE_PROMPT_WAIT_MS } from "@/store/chat-runtime"
import { SAVES_TOO_SLOW, SEND_GATE_WAIT_MS } from "@/store/send-gate"
import { notSentText } from "@/chat/machine/prompts"
import { outboxText, type OutboxEntry } from "@/chat/outbox"
import type { OwnerQueue } from "@/acp/controls"
import { itemsOf } from "@/chat/reducer"
import type { ChatTarget } from "@/chat/reveal"
import type { SideView } from "@/chat/side-view"
import { NoticeRow } from "#web/chat/timeline-row"
import { STOP_FAILED_KIND } from "@/acp/controls"
import { MESSAGE_ID } from "@/test/ids"
import { CLIENT, RELEASE } from "@/test/spaces"

const HELD_PATH = heldPath()
const TERMINALS_PATH = terminalsPath()
const LINKED = testNodeId("linked")
const INSTANCE = "i-linked"
const SECOND_INSTANCE = "i-second"

const SESSION = "s1"
const SECOND_SESSION = "s2"
const BUSY = "busy starting other sessions"
const DIR = "/proj"
const LINKED_NODE: LinkedNode = {
  id: LINKED, label: "Linked machine", kind: "remote", online: true,
  instances: [{ instance: INSTANCE, process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: "ask", services: [], roots: [DIR] } }],
  sessions: { total: 1, offline: 0 }, scopes: [], created_at: null, last_seen: null, revoked_at: null,
}
const LINKED_DIR = "/somewhere-a-link-chose"
const FIRST_PROMPT = "first"
const STEER_PROMPT = "steer"
const QUEUED_PROMPT = "queued"
const SHEET = "/proj/budget.xlsx"
const UNSAVED = "budget.xlsx changed on disk since it was opened"
const SAID = "earlier prompt"
const REPLIED = "earlier reply"
const LISTED_TITLE = "Explain the build"
const HELD_EVENTS = 50_000
const LARGE_REPLAY_TIMEOUT_MS = 15_000
/** What each load replays: one prompt and its reply. */
const REPLAYED_EVENTS = 2
/** How many array iterator steps one held event may cost the store at most:
 * a few, where copying the batch held so far for each event costs thousands. */
const STEPS_PER_HELD_EVENT = 16
const SETTLE_TIMEOUT_MS = 2000
const ASKED = "ask-1"
const WITHDRAWN = "ask-2"
const ALLOW = { optionId: "allow", name: "Allow", kind: "allow_once" as const }
const ALLOWED = { outcome: { outcome: "selected" as const, optionId: ALLOW.optionId } }
const CANCELLED = { outcome: { outcome: "cancelled" as const } }
const CAUTION = "Decision engine caution: May delete files (91%)."
/** JSON-RPC's notice that the agent withdrew a request it made. */
const CANCEL_REQUEST = "$/cancel_request"
const HELD_SESSION = "s7"
const HOLDER_PID = 4242
const IN_USE = "session is in use by another process"
const INVALID_PARAMS = -32602
const BARE_INVALID = "Invalid params"
const NO_DIRECTORY = "No such file or directory (os error 2)"
const OTHER_SESSION = "s8"
const KEPT_MESSAGE = "m-kept"
const REVEALED_CHILD = "tsk_revealed"
const INTERRUPTED = { main: true, tasks: ["task-1", "task-2"], resumed: true }
const WORKTREE = "/work/app.worktrees/login"
const NOT_SAVED = "there is no saved session s1"
const NOT_FOUND = 404
const WRITE_VERSION = 3
const KEPT = "The terminal holding this session (pid 4242) did not let go of it within 10 s, so it keeps it."
const GATEWAY_TIMEOUT = 504
const OPENED_TERMINAL = 7
const CHOSEN_MODEL = "local/qwen"
const SET_OPTION = "session/set_config_option"
/** The codes a socket closes with when the page closes it, and when it
 * drops with no close frame. */
const NORMAL_CLOSE = 1000
const DROPPED_CLOSE = 1006
const DELIVERY_BARRIER = "Delivery notice handled"
const DELIVERY_NOTICES = [
  ["retrying", "Background results could not be saved; retrying. Automatic continuation resumes when a save succeeds."],
  ["recovered", "Saving background results recovered; automatic continuation resumes."],
  [STOP_FAILED_KIND, "Could not stop the running task"],
] as const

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

function permission(sessionId: string, id: string = ASKED): AnyMessage {
  return {
    jsonrpc: "2.0",
    id,
    method: "session/request_permission",
    params: { sessionId, toolCall: { toolCallId: "edit", title: "Edit the build" }, options: [ALLOW] },
  }
}

/** An agent that opens sessions, never ends a turn, and records what it got.
 * A load replays each session's transcript, one prompt and its reply; the
 * session list serves `listed` a page at a time. */
class ScriptedAgent {
  received: Request[] = []
  configOptions: SessionConfigOption[] = []
  /** What the page answered the agent's own requests. */
  answers: AnyMessage[] = []
  listed: Listed[][] = [[]]
  /** Answers to loads held back until released, when set: each answers
   * its load, or refuses it with `error`. */
  heldLoads: ((error?: RefusedWith) => void)[] | null = null
  /** Answers to session closes held back until released, when set. */
  heldCloses: ((error?: RefusedWith) => void)[] | null = null
  /** The `_meta` a load answers with. */
  loadedMeta: unknown = undefined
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
        if (request.method === "session/load" && this.failedLoads !== null) {
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: this.failedLoads } as AnyMessage)
          return
        }
        if (request.method === "session/load" && this.heldElsewhere.has(request.params.sessionId as string)) {
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: SESSION_IN_USE, message: IN_USE } })
          return
        }
        if (request.method === "session/load") {
          const sessionId = request.params.sessionId as string
          controller.enqueue(chunk(sessionId, "user_message_chunk", SAID))
          controller.enqueue(chunk(sessionId, "agent_message_chunk", REPLIED))
        }
        const result = this.answer(request)
        if ("id" in message && result !== undefined) {
          const reply = (error?: RefusedWith) =>
            controller.enqueue((error ? { jsonrpc: "2.0", id: message.id, error } : { jsonrpc: "2.0", id: message.id, result }) as AnyMessage)
          if (request.method === "session/load" && this.heldLoads !== null) {
            this.heldLoads.push(reply)
          } else if ((request.method === SESSION_CLOSE || request.method === SESSION_DELETE) && this.heldCloses !== null) {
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
        return { sessionId: `s${++this.opened}`, configOptions: this.configOptions }
      case SESSION_DEFAULTS:
        return { mode: params.cwd === DIR ? MODE_PLAN : "review" }
      case "session/load":
        return { configOptions: this.configOptions, _meta: this.loadedMeta }
      case SESSION_CLOSE:
      case SESSION_DELETE:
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
    page: TEST_PAGE,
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

/** One macrotask, after every message already on its way has arrived. */
const tick = () => new Promise((resolve) => setTimeout(resolve, 0))

async function running(store: AppStore, agent: ScriptedAgent) {
  await store.getState().newSession(DIR)
  void store.getState().send(SESSION, FIRST_PROMPT)
  await until(() => agent.methods().includes("session/prompt") && store.getState().sessions[SESSION]?.turn !== null)
}

const transcript = (store: AppStore, sessionId: string = SESSION) =>
  itemsOf(store.getState().sessions[sessionId]!).map((item) => (item.type === "message" ? [item.role, item.text] : item.type))

const heldSession = (store: AppStore) => store.getState().sessions[HELD_SESSION]!

const noticesOf = (store: AppStore) => itemsOf(store.getState().sessions[SESSION]!).flatMap((item) => (item.type === "notice" ? [item.text] : []))

/** The text of each prompt the agent got, in the order it got them. */
const promptedTexts = (agent: ScriptedAgent) => agent.requests("session/prompt").map((params) => (params.prompt as { text: string }[])[0]!.text)

/** Registers a save of `SESSION` that fails as `UNSAVED`. */
const failingSave = (store: AppStore) => store.getState().flushBeforeSend(SESSION, SHEET, () => Promise.reject(new Error(UNSAVED)))

/** Every answer the page gave the agent's own requests, once `count` came
 * and the page had the chance to send more. */
async function answered(agent: ScriptedAgent, count = 1) {
  await until(() => agent.answers.length >= count)
  await tick()
  return agent.answers
}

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

/** A server that starts each terminal it is asked for, says `holder` is held
 * by another process, and says whether the chat had closed `holder` by the
 * time a terminal started. */
function terminalServer(agent: ScriptedAgent, holder: string) {
  const started: { body: unknown; closedFirst: boolean }[] = []
  const fetch = (async (path: string, init?: RequestInit) => {
    if (path === HELD_PATH) {
      return Response.json([{ id: holder, pid: HOLDER_PID }])
    }
    if (path === TERMINALS_PATH && init?.method === "POST") {
      const body = JSON.parse(String(init.body)) as { cwd: string }
      started.push({ body, closedFirst: agent.requests(SESSION_CLOSE).some((params) => params.sessionId === holder) })
      return Response.json({ id: OPENED_TERMINAL, cwd: body.cwd, command: null, exited: false }, { status: 201 })
    }
    return Response.json({ ticket: "ticket" })
  }) as typeof globalThis.fetch
  return { fetch, started }
}

test("new sessions open on the server's defaults or the chosen model and mode, and prompts and steers carry their ids", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().newSession(DIR)
  await store.getState().newSession(DIR, CHOSEN_MODEL)
  await store.getState().newSession(DIR, CHOSEN_MODEL, SELF_NODE, "tab", MODE_PLAN)

  void store.getState().send(SECOND_SESSION, FIRST_PROMPT)
  await until(() => agent.requests("session/prompt").length === 1 && store.getState().sessions[SECOND_SESSION]?.turn !== null)
  void store.getState().send(SECOND_SESSION, STEER_PROMPT)
  await until(() => agent.requests("session/prompt").length === 2)

  expect(agent.requests("session/new")).toEqual([
    { cwd: DIR, mcpServers: [] },
    { cwd: DIR, mcpServers: [], _meta: { caudra: { model: CHOSEN_MODEL } } },
    { cwd: DIR, mcpServers: [], _meta: { caudra: { model: CHOSEN_MODEL, mode: MODE_PLAN } } },
  ])
  const [first, steer] = agent.requests("session/prompt")
  const messageId = expect.stringMatching(MESSAGE_ID)
  expect(first!.sessionId).toBe(SECOND_SESSION)
  expect(first!._meta).toEqual({ promptId: expect.any(String), caudra: { messageId } })
  expect(steer!._meta).toEqual({ promptId: expect.any(String), caudra: { delivery: STEER_DELIVERY, messageId } })
})

test("a new session asks for the space it is given, else for the picked one, and leaves it to the server where that is null", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  store.setState({ space: RELEASE, projectTree: [] })
  for (const space of [CLIENT, undefined, null]) await store.getState().newSession(DIR, undefined, SELF_NODE, "tab", undefined, space)

  const asked = (space: SpaceId) => ({ cwd: DIR, mcpServers: [], _meta: { caudra: { space } } })
  expect(agent.requests("session/new")).toEqual([asked(CLIENT), asked(RELEASE), { cwd: DIR, mcpServers: [] }])
})

test.each([SELF_NODE, LINKED])("the first prompt on %s waits for the session socket to confirm effort, not the next render", async node => {
  const agent = new ScriptedAgent()
  const own = new ScriptedAgent()
  const options = (currentValue: string): SessionConfigOption[] => [
    { type: "select", id: "model", name: "Model", currentValue: CHOSEN_MODEL, options: [{ name: "Qwen", value: CHOSEN_MODEL }] },
    { type: "select", id: "effort", name: "Effort", currentValue, options: ["low", "high"].map(value => ({ value, name: value })) },
  ]
  agent.configOptions = options("low")
  const { store } = start(agent, {
    openSocket: async (_, target) => (target.node === node ? agent : own).socket(),
    schedule: () => undefined,
  })
  store.setState({
    connection: "online", nodeListing: { kind: "listed", nodes: [LINKED_NODE] },
    followEvents: () => {}, refreshLooked: async () => {}, markLooked: () => {}, refreshProjectsFor: async () => {},
  })
  const started = startSession(store, { node, cwd: DIR }, { model: CHOSEN_MODEL, effort: "high", text: FIRST_PROMPT })
  await until(() => agent.methods().includes(SET_OPTION))
  expect(agent.requests(SET_OPTION)).toEqual([{ sessionId: SESSION, configId: "effort", value: "high" }])
  expect(promptedTexts(agent)).toEqual([])
  const { id } = agent.received.find(request => request.method === SET_OPTION)!
  agent.push({ jsonrpc: "2.0", id, result: { configOptions: options("high") } })
  expect(await started).toBe(SESSION)
  await until(() => promptedTexts(agent).length > 0)
  expect(promptedTexts(agent)).toEqual([FIRST_PROMPT])
})

test("the session defaults are what the server answers for the directory, and null where it answers nothing it knows", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)

  expect(await store.getState().sessionDefaults(DIR)).toEqual({ mode: MODE_PLAN })
  expect(await store.getState().sessionDefaults(`${DIR}/other`)).toBeNull()
  expect(agent.requests(SESSION_DEFAULTS)).toEqual([{ cwd: DIR }, { cwd: `${DIR}/other` }])
})

test("overlapping new sessions each resolve to the session they started, not the one shown last", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)

  const started = await Promise.all([store.getState().newSession(DIR), store.getState().newSession(DIR, CHOSEN_MODEL)])

  expect(started).toEqual([SESSION, SECOND_SESSION])
  expect(store.getState().activeSessionId).toBe(SECOND_SESSION)
})

test.each(DELIVERY_NOTICES)("a %s delivery notification renders once as a chat notice", async (kind, message) => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().newSession(DIR)
  const progressed = new Promise<void>((resolve) => {
    const unsubscribe = store.subscribe((state) => {
      if (!itemsOf(state.sessions[SESSION]!).some((item) => item.type === "message" && item.text === DELIVERY_BARRIER)) return
      unsubscribe()
      resolve()
    })
  })
  agent.push({ jsonrpc: "2.0", method: SESSION_DELIVERY, params: { sessionId: SESSION, kind, message } })
  agent.push(chunk(SESSION, "agent_message_chunk", DELIVERY_BARRIER))
  await progressed
  const notices = itemsOf(store.getState().sessions[SESSION]!).filter((item) => item.type === "notice")
  expect(notices).toHaveLength(1)
  expect(notices[0]!.text).toBe(message)
  expect(notices[0]!.ended).toBe(kind === STOP_FAILED_KIND ? "error" : undefined)
  expect(renderToStaticMarkup(createElement(NoticeRow, { item: notices[0]! }))).toContain(message)
})

test("a permission asked again with a change shows the change, the answer goes to each time it was asked, and one the agent withdraws leaves", async () => {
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

  agent.push(permission(SESSION, WITHDRAWN))
  await until(() => asks().length === 1)
  agent.push({ jsonrpc: "2.0", method: CANCEL_REQUEST, params: { requestId: WITHDRAWN } })
  await until(() => asks().length === 0)

  expect(await answered(agent, 3)).toEqual([allowed, allowed, { jsonrpc: "2.0", id: WITHDRAWN, result: CANCELLED }])
})

test("a dropped socket backs off, reconnects, and loads a session the server has not saved where the page has it", async () => {
  const agent = new ScriptedAgent()
  const fetch = (async (path: string | URL | Request) =>
    path === sessionPath(SESSION) ? new Response(NOT_SAVED, { status: NOT_FOUND }) : Response.json({ ticket: "ticket" })) as typeof globalThis.fetch
  const { store, retries, fireTimers } = start(agent, { fetch })
  await store.getState().newSession(WORKTREE)

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  fireTimers()
  await until(() => agent.loads().length === 1 && store.getState().sessions[SESSION]!.readiness === "ready")

  expect(retries).toEqual([RETRY_FIRST_MS])
  expect(store.getState().chatConnection).toBe("open")
  expect(agent.methods()).toEqual(["initialize", "session/new", "initialize", "session/load"])
  expect(agent.loads()).toEqual([{ sessionId: SESSION, cwd: WORKTREE, mcpServers: [], _meta: { caudra: { transcript: { tail: true } } } }])
  expect(store.getState().sessions[SESSION]).toMatchObject({ readiness: "ready", cwd: WORKTREE, failure: null })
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
    await until(() => transcript(store).length === 2 && itemsOf(store.getState().sessions[SESSION]!)[1]!.type === "message")
    await tick()
  })

  expect(steps).toBeLessThan(HELD_EVENTS * STEPS_PER_HELD_EVENT)
}, LARGE_REPLAY_TIMEOUT_MS)

test("open in terminal runs Caudra on a session only once the chat let go of it", async () => {
  const agent = new ScriptedAgent()
  agent.heldCloses = []
  const server = terminalServer(agent, SESSION)
  const { store, fireTimers } = start(agent, { fetch: server.fetch })
  await store.getState().newSession(DIR)

  const dropped = store.getState().openInTerminal(SESSION)
  await until(() => agent.heldCloses!.length === 1)
  agent.dropLatest()
  await dropped
  expect(server.started).toEqual([])
  expect(store.getState().terminalError).toBe(CLOSE_UNANSWERED)
  expect(store.getState().sessions[SESSION]).toBeDefined()

  fireTimers()
  await until(() => store.getState().chatConnection === "open" && store.getState().sessions[SESSION]?.readiness === "ready")
  const opening = store.getState().openInTerminal(SESSION)
  await until(() => agent.heldCloses!.length === 2)
  const startedBeforeTheClose = [...server.started]
  agent.heldCloses.pop()!()
  await opening

  expect(startedBeforeTheClose).toEqual([])
  expect(server.started).toEqual([{ body: { cwd: DIR, resume: SESSION }, closedFirst: true }])
  expect(agent.requests(SESSION_CLOSE)).toEqual([{ sessionId: SESSION }, { sessionId: SESSION }])
  expect(store.getState().sessions[SESSION]).toBeUndefined()
  expect(store.getState().activeSessionId).toBeNull()
  expect(activeTab(store.getState().center)).toBe(tabId(terminalTab(OPENED_TERMINAL, SELF_NODE)))
})

test("a session opens in no terminal while it runs a turn, the server keeps sessions only while it runs, another process holds it, the chat reconnects, or the server closed it", async () => {
  const agent = new ScriptedAgent()
  agent.heldElsewhere.add(HELD_SESSION)
  const server = terminalServer(agent, HELD_SESSION)
  const { store, fireTimers } = start(agent, { fetch: server.fetch })
  const opensNoTerminal = async (sessionId: string, refusal?: string) => {
    const layout = store.getState().center
    const why = terminalRefusal(store.getState(), store.getState().sessions[sessionId]!)
    if (refusal === undefined) expect(why).not.toBeNull()
    else expect(why).toBe(refusal)
    await store.getState().openInTerminal(sessionId)
    expect(store.getState().center).toBe(layout)
    expect(store.getState().terminalError).toBeNull()
  }
  await running(store, agent)
  await opensNoTerminal(SESSION)

  store.setState({ info: { version: "0", pid: HOLDER_PID, started_at: "", ephemeral: true } })
  await opensNoTerminal(SESSION, EPHEMERAL_REFUSAL)
  store.setState({ info: null })

  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")
  await opensNoTerminal(HELD_SESSION)
  expect(heldSession(store).readiness).toBe("held")

  agent.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  await opensNoTerminal(SESSION, RECONNECTING_REFUSAL)
  await expect(store.getState().release(SESSION)).rejects.toThrow(NOT_CONNECTED)
  expect(store.getState().sessions[SESSION]?.readiness).toBe("ready")

  fireTimers()
  await until(() => store.getState().chatConnection === "open" && store.getState().sessions[SESSION]?.readiness === "ready")
  agent.push({ jsonrpc: "2.0", method: SESSION_CLOSED, params: { sessionId: SESSION, worktree: WORKTREE } })
  await until(() => store.getState().sessions[SESSION]!.readiness === "closed")
  await opensNoTerminal(SESSION, CLOSED_REFUSAL)

  expect(server.started).toEqual([])
  expect(agent.requests(SESSION_CLOSE)).toEqual([])
})

test("an interruption end that names no session ends no notice", async () => {
  const agent = new ScriptedAgent()
  agent.loadedMeta = { caudra: { interrupted: INTERRUPTED, interruptionOpen: true } }
  const { store } = start(agent)
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")

  agent.push({ jsonrpc: "2.0", method: INTERRUPTION_ENDED, params: { sessionId: 7 } })
  agent.push({ jsonrpc: "2.0", method: SESSION_UNSHOWN, params: { sessionId: SESSION } })
  await until(() => itemsOf(store.getState().sessions[SESSION]!).some((item) => item.type === "notice"))

  expect(store.getState().sessions[SESSION]!.interrupted).toEqual(INTERRUPTED)
})

test("revealing in a session's chat opens it over any child it showed and holds the target until the chat took it", async () => {
  const { store } = start(new ScriptedAgent())
  const listed = { id: SESSION, cwd: DIR, title: null }
  store.getState().open(listed)
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  store.getState().openChild(SESSION, "tsk_child")

  store.getState().revealInChat(listed, { kind: "shell", shell: null })

  expect(store.getState().activeSessionId).toBe(SESSION)
  expect(store.getState().sideViews).toEqual({})
  expect(store.getState().chatReveal).toEqual({ [SESSION]: { reopen: { kind: "shell", shell: null } } })

  store.getState().revealedInChat(SESSION)

  expect(store.getState().chatReveal).toEqual({})
  expect(store.getState().sideViews).toEqual({})
})

test("a shell's view takes the place of a child's, reads no conversation, and closes as a child's does", async () => {
  const { store } = start(new ScriptedAgent())
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  store.getState().openChild(SESSION, "tsk_child")

  store.getState().openShell(SESSION, { callId: "call", lane: REVEALED_CHILD, taskId: "shell-1" })

  expect(store.getState().sideViews).toEqual({ [SESSION]: { kind: "shell", callId: "call", lane: REVEALED_CHILD, taskId: "shell-1" } })
  expect(openChildOf(store.getState(), SESSION)).toBeNull()
  expect(store.getState().sessions[SESSION]!.childConversations[REVEALED_CHILD]).toBeUndefined()
  store.getState().openChild(SESSION, null)
  expect(store.getState().sideViews).toEqual({})
})

test.each([
  ["a subagent", { kind: "subagent", id: REVEALED_CHILD }],
  ["a shell a subagent runs", { kind: "shell", shell: { call_id: "call", subagent: REVEALED_CHILD } }],
] satisfies [string, ChatTarget][])("revealing %s opens its conversation once the chat scrolled to it", async (_name, target) => {
  const { store } = start(new ScriptedAgent())
  const listed = { id: SESSION, cwd: DIR, title: null }
  store.getState().open(listed)
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")

  store.getState().revealInChat(listed, target)
  expect(store.getState().sideViews).toEqual({})
  store.getState().revealedInChat(SESSION)

  expect(store.getState().sideViews).toEqual({ [SESSION]: { kind: "child", key: REVEALED_CHILD } })
})

test.each([
  ["beside the conversation keeps the view open", true, { [SESSION]: { kind: "shell", callId: "call", lane: null } }],
  ["over the conversation closes the view first", false, {}],
] satisfies [string, boolean, Record<string, SideView>][])("showing a call of the session's own conversation %s", async (_name, beside, sideViews) => {
  const { store } = start(new ScriptedAgent())
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  store.getState().openShell(SESSION, { callId: "call", lane: null })
  const site = { lane: null, keys: ["tool:call"], expand: true }

  store.getState().showCallInChat(SESSION, site, beside)

  expect(store.getState().sideViews).toEqual(sideViews)
  expect(store.getState().chatReveal).toEqual({ [SESSION]: site })
})

test("showing a call of a child's conversation opens it in the view, and opening another view forgets the call", async () => {
  const { store } = start(new ScriptedAgent())
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  store.getState().openShell(SESSION, { callId: "call", lane: REVEALED_CHILD })
  const site = { lane: REVEALED_CHILD, keys: ["tool:call"], expand: true }

  store.getState().showCallInChat(SESSION, site, false)

  expect(store.getState().sideViews).toEqual({ [SESSION]: { kind: "child", key: REVEALED_CHILD } })
  expect(store.getState().chatReveal).toEqual({ [SESSION]: site })
  store.getState().openChild(SESSION, null)
  expect(store.getState().chatReveal).toEqual({})
})

test("showing a call of the child the view already shows keeps the call, as a sheet that opened the child first needs", async () => {
  const { store } = start(new ScriptedAgent())
  store.getState().open({ id: SESSION, cwd: DIR, title: null })
  await until(() => store.getState().sessions[SESSION]?.readiness === "ready")
  store.getState().openChild(SESSION, REVEALED_CHILD)
  const opened: (string | null)[] = []
  const { openChild } = store.getState()
  store.setState({ openChild: (sessionId, subagentId, run) => { opened.push(subagentId); openChild(sessionId, subagentId, run) } })
  const site = { lane: REVEALED_CHILD, keys: ["tool:call"], expand: true }

  store.getState().showCallInChat(SESSION, site, false)

  expect(opened).toEqual([])
  expect(store.getState().chatReveal).toEqual({ [SESSION]: site })
})

/** A store whose server says another process, `HOLDER_PID`, holds
 * `HELD_SESSION` and answers a take-over of it with `answer`, recording what
 * each asked for. */
function takeOverStart(agent: ScriptedAgent, answer: () => Response) {
  agent.heldElsewhere.add(HELD_SESSION)
  const asked: unknown[] = []
  const fetch = async (path: string | URL | Request, init?: RequestInit) => {
    if (path === takeOverPath(HELD_SESSION)) {
      asked.push([init?.method, JSON.parse(String(init?.body))])
      return answer()
    }
    if (path === sessionPath(HELD_SESSION)) {
      return Response.json({ cwd: LINKED_DIR })
    }
    return path === HELD_PATH
      ? Response.json([{ id: HELD_SESSION, pid: HOLDER_PID, takeOver: true }])
      : Response.json({ ticket: "ticket" })
  }
  return { ...start(agent, { fetch: fetch as typeof globalThis.fetch }), asked }
}

test("taking over a held session asks its terminal to let go as asked, keeps the held notice while it refuses, then loads it here once where the server keeps it", async () => {
  const agent = new ScriptedAgent()
  let kept = true
  const { store, asked } = takeOverStart(agent, () => {
    if (kept) return new Response(KEPT, { status: GATEWAY_TIMEOUT })
    agent.heldElsewhere.delete(HELD_SESSION)
    return Response.json({ writeVersion: WRITE_VERSION })
  })
  store.getState().open({ id: HELD_SESSION, cwd: DIR, title: null })
  await until(() => heldSession(store).readiness === "held")

  await expect(store.getState().takeOver(HELD_SESSION, "idle")).rejects.toThrow(KEPT)
  expect(agent.loads().length).toBe(1)
  expect(heldSession(store).readiness).toBe("held")
  expect(heldSession(store).blockedBy).toEqual({ pid: HOLDER_PID, kind: "tui", takeOver: true, listed: false })

  kept = false
  store.setState({ sessions: { ...store.getState().sessions, [HELD_SESSION]: { ...heldSession(store), cwd: null } } })
  await store.getState().takeOver(HELD_SESSION, "now")
  await until(() => heldSession(store).readiness === "ready")

  expect(asked).toEqual([
    ["POST", { when: "idle" }],
    ["POST", { when: "now" }],
  ])
  expect(agent.methods()).toEqual(["initialize", "session/load", "session/load"])
  expect(agent.loads().at(-1)).toMatchObject({ sessionId: HELD_SESSION, cwd: LINKED_DIR })
  expect(heldSession(store).blockedBy).toBeNull()
  expect(transcript(store, HELD_SESSION)).toEqual([
    ["user", SAID],
    ["agent", REPLIED],
  ])
  expect(store.getState().send(HELD_SESSION, FIRST_PROMPT)).toBe(true)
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

test("the list names a session by its first prompt, keeps its title, and pages where the server says", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [
    [{ sessionId: SESSION, cwd: DIR, title: LISTED_TITLE, _meta: { caudra: { firstPrompt: FIRST_PROMPT } } }],
    [{ sessionId: HELD_SESSION, cwd: DIR }],
  ]
  const { store } = start(agent)

  const first = await store.getState().listSessions()
  const next = await store.getState().listSessions(first.nextCursor!)

  expect(first).toEqual({ sessions: [{ id: SESSION, cwd: DIR, title: LISTED_TITLE, name: FIRST_PROMPT, firstPrompt: FIRST_PROMPT, lastPrompt: null }], nextCursor: "1" })
  expect(next).toEqual({ sessions: [{ id: HELD_SESSION, cwd: DIR, title: null, name: HELD_SESSION, firstPrompt: null, lastPrompt: null }], nextCursor: null })
  expect(agent.requests("session/list")).toEqual([{}, { cursor: "1" }])
})

test("listing the same sessions again keeps the list and its rows, and a new row keeps the others", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [[{ sessionId: SESSION, cwd: DIR }]]
  const fetch = (async (path: string) => (path === HELD_PATH ? Response.json([]) : Response.json({ ticket: "ticket" }))) as typeof globalThis.fetch
  const { store } = start(agent, { fetch })
  await store.getState().refreshSessions()
  const first = store.getState().listed
  const known = store.getState().known

  await store.getState().refreshSessions()
  expect(first).toHaveLength(1)
  expect(store.getState().listed).toBe(first)
  expect(store.getState().known).toBe(known)

  agent.listed = [[{ sessionId: HELD_SESSION, cwd: DIR }, { sessionId: SESSION, cwd: DIR }]]
  await store.getState().refreshSessions()
  expect(store.getState().listed![1]).toBe(first![0])
})

test("a linked node's list comes through its socket and places each session there", async () => {
  const own = new ScriptedAgent()
  const linked = new ScriptedAgent()
  linked.listed = [[{ sessionId: SESSION, cwd: DIR }]]
  const { store } = start(own, {
    openSocket: async (_, { node }) => (node === LINKED ? linked : own).socket(),
  })
  store.setState({ nodeListing: { kind: "listed", nodes: [LINKED_NODE] } })

  const page = await store.getState().listSessions(undefined, undefined, { node: LINKED })

  expect(page.sessions).toEqual([{ id: SESSION, cwd: DIR, title: null, name: SESSION, firstPrompt: null, lastPrompt: null, node: LINKED }])
  expect(own.requests("session/list")).toEqual([])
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

test("an older address without a node resumes on the saved tab's machine", () => {
  const { store } = start(new ScriptedAgent(), { route: { read: () => SESSION, write: () => undefined } })
  store.setState({ nodeListing: { kind: "listed", nodes: [] } })
  store.getState().placeChat(chatTab(SESSION, LINKED), "retarget")
  store.getState().resume()
  expect(store.getState().sessions[SESSION]?.node).toBe(LINKED)
})

test.each([LINK_REFUSED_CLOSE, LINK_LOST_CLOSE])("a linked socket that closes during initialize keeps close code %d", async (code) => {
  const agent = new ScriptedAgent()
  const { store, retries } = start(agent, {
    fetch: async () => Response.json({ ticket: "ticket", at: 1 }),
    openSocket: async () => {
      const socket = agent.socket()
      socket.stream.writable = new WritableStream({ write: () => agent.dropLatest(code) })
      return socket
    },
  })
  store.setState({ nodeListing: { kind: "listed", nodes: [LINKED_NODE] } })
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: LINKED })
  const chat = () => store.getState().nodeChats[targetKey(sessionOn(LINKED, SESSION))]
  await until(() => chat()?.connection === "idle" || chat()?.connection === "reconnecting")
  expect(chat()).toMatchObject(code === LINK_REFUSED_CLOSE ? { connection: "idle", ended: "refused" } : { connection: "reconnecting", ended: null })
  expect(retries).toHaveLength(code === LINK_REFUSED_CLOSE ? 0 : 1)
  expect(agent.loads()).toEqual([])
})

test("two sessions on one node keep separate sockets, questions, and reconnect loads", async () => {
  const own = new ScriptedAgent()
  const first = new ScriptedAgent()
  const second = new ScriptedAgent()
  const opened: SocketTarget[] = []
  const { store, fireTimers, retries } = start(own, {
    openSocket: async (_, target) => {
      opened.push(target)
      return (target.session === SESSION ? first : second).socket()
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
      held_by: { node: LINKED, instance: instance!, kind: "tui", pid: 1, tenure: 1 },
    }])),
  })
  store.getState().open({ id: SESSION, cwd: DIR, title: null, node: LINKED })
  store.getState().open({ id: SECOND_SESSION, cwd: DIR, title: null, node: LINKED }, { split: "right", beside: "main" })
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
  expect(store.getState().nodeChats[targetKey(sessionOn(LINKED, SECOND_SESSION))]?.connection).toBe("open")
  fireTimers()
  await until(() => first.loads().length === 2)
  expect(opened).toEqual([SESSION, SECOND_SESSION, SESSION].map((session) => sessionOn(LINKED, session)))
  expect(first.loads().map(({ sessionId }) => sessionId)).toEqual([SESSION, SESSION])
  expect(second.loads().map(({ sessionId }) => sessionId)).toEqual([SECOND_SESSION])
  expect(store.getState().sessions[SECOND_SESSION]!.asks).toHaveLength(1)
})

test("a linked chat takes a prompt while the server's own chat still reconnects", async () => {
  const own = new ScriptedAgent()
  const linked = new ScriptedAgent()
  const { store } = start(own, { openSocket: async (_, { node }) => (node === LINKED ? linked : own).socket() })
  await store.getState().newSession(DIR)
  store.setState({ nodeListing: { kind: "listed", nodes: [LINKED_NODE] } })
  store.getState().open({ id: SECOND_SESSION, cwd: DIR, title: null, node: LINKED })
  await until(() => store.getState().sessions[SECOND_SESSION]?.readiness === "ready")
  own.dropLatest()
  await until(() => store.getState().chatConnection === "reconnecting")
  expect(store.getState().submitDraft(SECOND_SESSION, { text: FIRST_PROMPT, attachments: [] }, "queue")).toBe(true)
  await until(() => promptedTexts(linked).length === 1)
  expect(promptedTexts(linked)).toEqual([FIRST_PROMPT])
  expect(promptedTexts(own)).toEqual([])
})

test.each([true, false])("a host ending during deletion reloads the chat only on failure (deleted: %s)", async (deleted) => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().newSession(DIR)
  agent.heldCloses = []
  const removing = store.getState().deleteSession({ id: SESSION, cwd: DIR, title: null, name: SESSION })
  await until(() => agent.heldCloses!.length === 1)
  agent.push({ jsonrpc: "2.0", method: SESSION_HOST_ENDED, params: { sessionId: SESSION } })
  agent.heldCloses[0]!(deleted ? undefined : { code: SESSION_IN_USE, message: IN_USE })
  if (deleted) {
    await removing
    expect(store.getState().sessions[SESSION]).toBeUndefined()
    expect(agent.loads()).toEqual([])
  } else {
    await expect(removing).rejects.toThrow(IN_USE)
    await until(() => agent.loads().length === 1)
    expect(agent.loads()[0]?.sessionId).toBe(SESSION)
  }
})

test("deleting a session asks on its own channel, loads first only one the server runs that the page has not opened, and closes its chat", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().newSession(DIR)
  store.setState({
    statuses: Object.fromEntries([OTHER_SESSION, HELD_SESSION].map((session, index) => [session, {
      session, node: SELF_NODE, state: "idle", subagents: [], more: 0, holder: index === 0 ? "server" : null,
    }])),
  })

  for (const id of [SESSION, OTHER_SESSION, HELD_SESSION]) await store.getState().deleteSession({ id, cwd: DIR, title: null, name: id } as ListedSession)

  expect(agent.requests(SESSION_DELETE)).toEqual([{ sessionId: SESSION }, { sessionId: OTHER_SESSION }, { sessionId: HELD_SESSION }])
  expect(agent.loads().map(({ sessionId }) => sessionId)).toEqual([OTHER_SESSION])
  expect(agent.methods().filter((method) => method === "session/load" || method === SESSION_DELETE)).toEqual([SESSION_DELETE, "session/load", SESSION_DELETE, SESSION_DELETE])
  expect(store.getState().sessions[SESSION]).toBeUndefined()
})

/** A server whose info answers it is online, and every other request with a chat ticket. */
const onlineServer = (async (path: string | URL | Request) =>
  path === INFO_PATH ? Response.json({ version: "0", pid: 1, started_at: "", ephemeral: false }) : Response.json({ ticket: "ticket" })) as typeof globalThis.fetch

function ownerQueue(revision: number, summaries: string[]): OwnerQueue {
  return {
    revision,
    delivery: "separate",
    items: summaries.map((summary, id) => ({ id, messageId: null, lane: "queue", controller: null, summary, editing: false })),
  }
}

test("a prompt kept from before a restart goes out once the server answers, its session loading in the background", async () => {
  const agent = new ScriptedAgent()
  const kept: OutboxEntry = {
    sessionId: SESSION,
    promptId: "p1",
    messageId: KEPT_MESSAGE,
    text: FIRST_PROMPT,
    content: [{ type: "text", text: FIRST_PROMPT }],
    draft: { text: FIRST_PROMPT, attachments: [] },
    createdAt: 1,
    sentOn: null,
    cwd: DIR,
  }
  const shown: string[] = []
  const { store } = start(agent, {
    fetch: onlineServer,
    outbox: { read: () => outboxText([kept]), write: () => undefined },
    route: { read: () => null, write: (sessionId) => void shown.push(sessionId) },
  })

  await store.getState().refresh()
  await until(() => agent.requests("session/prompt").length === 1)

  expect(agent.loads()).toMatchObject([{ sessionId: SESSION, cwd: DIR }])
  expect(agent.requests("session/prompt")[0]!._meta).toMatchObject({ caudra: { messageId: KEPT_MESSAGE } })
  expect(shown).toEqual([])
  expect(store.getState().activeSessionId).toBeNull()
})

test("a held prompt waiting on the owner's queue goes once the queue empties, with nothing more on the chat", async () => {
  const agent = new ScriptedAgent()
  const { store, fireTimers } = await reloaded(agent)
  store.getState().receiveOwnerQueue(SESSION, ownerQueue(1, [SAID]))
  expect(store.getState().send(SESSION, FIRST_PROMPT)).toBe(true)
  fireTimers()
  await until(() => store.getState().chatConnection === "open" && store.getState().sessions[SESSION]?.readiness === "ready")
  await tick()
  expect(agent.requests("session/prompt")).toEqual([])

  store.getState().receiveOwnerQueue(SESSION, ownerQueue(2, []))

  await until(() => agent.requests("session/prompt").length === 1)
})

test("a prompt held while the chat reconnects runs beforePrompt as it goes out, before the server gets it", async () => {
  const agent = new ScriptedAgent()
  const followed: { sessionId: string; prompted: boolean }[] = []
  const { store, fireTimers } = await reloaded(agent, {
    beforePrompt: async (sessionId) => void followed.push({ sessionId, prompted: agent.methods().includes("session/prompt") }),
  })
  expect(store.getState().send(SESSION, FIRST_PROMPT)).toBe(true)
  expect(followed).toEqual([])

  fireTimers()
  await until(() => agent.requests("session/prompt").length === 1)

  expect(followed).toEqual([{ sessionId: SESSION, prompted: false }])
})

test("a prompt goes out after BEFORE_PROMPT_WAIT_MS however long beforePrompt takes", async () => {
  const agent = new ScriptedAgent()
  const { store, pendingTimers, fireTimers } = start(agent, { beforePrompt: () => new Promise(() => undefined) })
  await store.getState().newSession(DIR)

  expect(store.getState().send(SESSION, FIRST_PROMPT)).toBe(true)
  await until(() => pendingTimers().includes(BEFORE_PROMPT_WAIT_MS))
  await tick()
  expect(agent.requests("session/prompt")).toEqual([])

  fireTimers()
  await until(() => agent.requests("session/prompt").length === 1)
})

test("prompts wait for their session's saves, then go out in the order they were sent", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await store.getState().newSession(DIR)
  let saved!: () => void
  const saving = new Promise<void>((resolve) => (saved = resolve))
  store.getState().flushBeforeSend(SESSION, SHEET, () => saving)

  expect(store.getState().send(SESSION, FIRST_PROMPT)).toBe(true)
  expect(store.getState().send(SESSION, STEER_PROMPT)).toBe(true)
  await tick()
  expect(agent.requests("session/prompt")).toEqual([])
  saved()

  await until(() => agent.requests("session/prompt").length === 2)
  expect(promptedTexts(agent)).toEqual([FIRST_PROMPT, STEER_PROMPT])
})

test("a prompt to a session whose saves were all forgotten goes out without a deadline", async () => {
  const agent = new ScriptedAgent()
  const { store, pendingTimers } = start(agent)
  await store.getState().newSession(DIR)
  store.getState().flushBeforeSend(SESSION, SHEET, () => new Promise(() => undefined))()

  expect(store.getState().send(SESSION, FIRST_PROMPT)).toBe(true)
  await until(() => agent.requests("session/prompt").length === 1)
  expect(pendingTimers()).not.toContain(SEND_GATE_WAIT_MS)
})

test.each<[string, (agent: ScriptedAgent) => Promise<{ store: AppStore; text: string }>]>([
  [
    "a prompt",
    async (agent) => {
      const { store } = start(agent)
      await store.getState().newSession(DIR)
      failingSave(store)
      store.getState().send(SESSION, FIRST_PROMPT)
      return { store, text: FIRST_PROMPT }
    },
  ],
  [
    "a queued prompt",
    async (agent) => {
      const { store } = start(agent)
      await running(store, agent)
      failingSave(store)
      store.getState().queuePrompt(SESSION, [{ type: "text", text: QUEUED_PROMPT }])
      return { store, text: QUEUED_PROMPT }
    },
  ],
  [
    "a steer",
    async (agent) => {
      const { store } = start(agent)
      await running(store, agent)
      failingSave(store)
      store.getState().send(SESSION, STEER_PROMPT)
      return { store, text: STEER_PROMPT }
    },
  ],
  [
    "a prompt held while the chat reconnects",
    async (agent) => {
      const { store, fireTimers } = await reloaded(agent)
      store.getState().send(SESSION, FIRST_PROMPT)
      failingSave(store)
      fireTimers()
      return { store, text: FIRST_PROMPT }
    },
  ],
])("%s whose session's save fails never reaches the server, goes back to the composer, and says why", async (_, sends) => {
  const agent = new ScriptedAgent()
  const { store, text } = await sends(agent)

  await until(() => noticesOf(store).includes(notSentText(UNSAVED)))
  await tick()

  expect(promptedTexts(agent)).not.toContain(text)
  expect(store.getState().drafts[SESSION]?.text).toBe(text)
  expect(store.getState().outbox.map((entry) => entry.text)).not.toContain(text)
})

test("a prompt whose saves outlast SEND_GATE_WAIT_MS never reaches the server, and says the saves were too slow", async () => {
  const agent = new ScriptedAgent()
  const { store, pendingTimers, fireTimers } = start(agent)
  await store.getState().newSession(DIR)
  store.getState().flushBeforeSend(SESSION, SHEET, () => new Promise(() => undefined))

  expect(store.getState().send(SESSION, FIRST_PROMPT)).toBe(true)
  await until(() => pendingTimers().includes(SEND_GATE_WAIT_MS))
  fireTimers()

  await until(() => noticesOf(store).includes(notSentText(SAVES_TOO_SLOW)))
  expect(agent.requests("session/prompt")).toEqual([])
  expect(store.getState().drafts[SESSION]?.text).toBe(FIRST_PROMPT)
})
