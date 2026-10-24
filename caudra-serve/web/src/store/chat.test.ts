import { expect, test } from "bun:test"
import { PROTOCOL_VERSION, type AnyMessage } from "@agentclientprotocol/sdk"

import type { AcpSocket } from "@/acp/socket"
import { STEER_DELIVERY, TURN_STARTED } from "@/acp/wire"
import { locationRoute } from "@/lib/session-route"
import { createAppStore, RETRY_FIRST_MS, type AppStore, type StoreDeps, type TokenStorage } from "@/store"
import { TRY_AGAIN_ATTEMPTS, TRY_AGAIN_FIRST_MS, TRY_AGAIN } from "@/store/chat"

const SESSION = "s1"
const REFUSED = "still sending an earlier replay"
const BUSY = "busy starting other sessions"
const DIR = "/proj"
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
/** JSON-RPC's code for a request the agent failed to answer. */
const INTERNAL_ERROR = -32603

type Request = { id: number; method: string; params: Record<string, unknown> }
type Listed = { sessionId: string; cwd: string; title?: string }
type RefusedWith = { code: number; message: string }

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
  /** How many new sessions to come the agent refuses as busy starting others. */
  busyStarts = 0
  /** Answers to loads held back until released, when set: each answers
   * its load, or refuses it with `error`. */
  heldLoads: ((error?: RefusedWith) => void)[] | null = null
  /** Answers to session list pages held back until released, when set. */
  heldLists: (() => void)[] | null = null
  /** The pickers a load answers with. */
  loadedOptions: unknown[] = []
  private opened = 0
  private controllers: ReadableStreamDefaultController<AnyMessage>[] = []
  private closers: (() => void)[] = []

  socket(): AcpSocket {
    let controller!: ReadableStreamDefaultController<AnyMessage>
    let close!: () => void
    const closed = new Promise<void>((resolve) => (close = resolve))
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
        if (request.method === "session/new" && this.busyStarts > 0) {
          this.busyStarts--
          controller.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: TRY_AGAIN, message: BUSY } })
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
          } else if (request.method === "session/list" && this.heldLists !== null) {
            this.heldLists.push(reply)
          } else {
            reply()
          }
        }
      },
    })
    this.controllers.push(controller)
    this.closers.push(close)
    return { stream: { readable, writable }, closed, close }
  }

  private answer({ method, params }: Request): unknown {
    switch (method) {
      case "initialize":
        return { protocolVersion: PROTOCOL_VERSION, agentCapabilities: {} }
      case "session/new":
        return { sessionId: `s${++this.opened}` }
      case "session/load":
        return { configOptions: this.loadedOptions }
      case "session/list": {
        const page = Number(params.cursor ?? 0)
        const nextCursor = page + 1 < this.listed.length ? String(page + 1) : null
        return { sessions: this.listed[page], nextCursor }
      }
      default:
        return undefined
    }
  }

  dropLatest() {
    this.closers.at(-1)!()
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
    return this.received.filter((request) => request.method === "session/load").map((request) => request.params)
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

test("a prompt sent while a turn runs steers it", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent)
  await running(store, agent)

  void store.getState().send(STEER_PROMPT)
  await until(() => agent.methods().filter((method) => method === "session/prompt").length === 2)

  const [first, steer] = agent.received.filter((request) => request.method === "session/prompt")
  expect(first!.params._meta).toEqual({ promptId: expect.any(String) })
  expect(steer!.params._meta).toEqual({ promptId: expect.any(String), caudra: { delivery: STEER_DELIVERY } })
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
  expect(agent.methods()).toEqual(["initialize", "session/new", "initialize", "session/load"])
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
  await until(() => store.getState().chatError !== null)

  expect(agent.loads().length).toBe(1 + TRY_AGAIN_ATTEMPTS)
  expect(store.getState().chatError).toBe(REFUSED)
  expect(store.getState().sessions[SESSION]).toMatchObject({ catchingUp: false, readiness: "failed" })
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
})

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

/** The page's answers to `ASKED`, once there is one. */
async function answered(agent: ScriptedAgent) {
  await until(() => agent.answers.length > 0)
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

/** The page's address bar at `path`. */
function addressBar(path: string) {
  const url = new URL(path, "http://127.0.0.1")
  return { location: url, history: { replaceState: () => undefined } }
}

test("a session the address names loads where the server lists it, never where the link says", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [[{ sessionId: "other", cwd: "/other" }], [{ sessionId: SESSION, cwd: DIR }]]
  const { store } = start(agent, { route: locationRoute(addressBar(`/sessions/${SESSION}?cwd=${LINKED_DIR}`)) })

  store.getState().resume()
  await until(() => agent.loads().length === 1)

  expect(agent.loads()[0]).toMatchObject({ sessionId: SESSION, cwd: DIR })
  expect(JSON.stringify(agent.received)).not.toContain(LINKED_DIR)
  expect(store.getState().sessions[SESSION]).toMatchObject({ cwd: DIR, missing: false })
})

test("a session the address names shows the title the server lists for it", async () => {
  const agent = new ScriptedAgent()
  agent.listed = [[{ sessionId: SESSION, cwd: DIR, title: LISTED_TITLE }]]
  const { store } = start(agent, { route: locationRoute(addressBar(`/sessions/${SESSION}`)) })

  store.getState().resume()
  await until(() => store.getState().sessions[SESSION]?.items.length === 2)

  expect(store.getState().sessions[SESSION]!.title).toBe(LISTED_TITLE)
})

test("a session the server does not list waits for the user to pick its directory", async () => {
  const agent = new ScriptedAgent()
  const { store } = start(agent, { route: locationRoute(addressBar(`/sessions/${SESSION}?cwd=${LINKED_DIR}`)) })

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
  const { store, fireTimers } = start(agent, { route: locationRoute(addressBar(`/sessions/${SESSION}`)) })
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
