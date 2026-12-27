import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { z } from "zod"
import { createStore } from "zustand/vanilla"

import type { ServerAddress } from "@/acp/socket"
import { structuredEventNotificationSchema } from "@/acp/structured"
import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import { eventsOf } from "@/chat/prefill"
import { emptySession, reduce } from "@/chat/reducer"
import { lastTurn } from "@/chat/turns"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import type { SpaceId } from "@/spaces/api"
import { SignedOut, type Fetch, type TokenStorage } from "@/store/shell"
import { openSocket, type Socket } from "@/transport/socket"

/** The version that answers in text and tool names, which every node with incognito speaks. */
const TEXT_ONLY = 1
/** The version that answers in a chat's steps and hands back its turns whole. */
const STEPS = 2
const PROTOCOL = "caudra.incognito"
/** Asks for every version, which older clients would refuse to see in the capability. */
const LIST_VERSIONS = "?versions"
const MAX_BYTES = 1024 * 1024
const MAX_QUESTION_BYTES = 64 * 1024
const MAX_EXCHANGES = 128
const INTERRUPTED = "Disconnected. The question was not resent."
const FAILED = "Could not start this incognito turn. Check the connection and try again."
const INVALID = "The machine sent an invalid response."
const TOO_LARGE = "This chat reached its limit. Shorten the question or start a new incognito chat."
const encoder = new TextEncoder()
const capability = z.object({ version: z.number(), versions: z.array(z.number()).optional(), yolo: z.boolean().optional() })
const permission = z.object({ type: z.literal("permission"), id: z.string(), tool: z.string(), detail: z.string() })
const SESSION_UPDATES = ["agent_message_chunk", "agent_thought_chunk", "tool_call", "tool_call_update"] as const
const UPDATES = new Set(["permission", "settled", "text", "tool", "session", "event", "usage", "done", "error"])
/** Steps a newer node may tell that this page does not know, which it skips rather than failing the turn. */
const STEPS_SKIPPED = new Set(["session", "event"])
const update = z.discriminatedUnion("type", [
  permission,
  z.object({ type: z.literal("settled"), id: z.string() }),
  z.object({ type: z.literal("text"), text: z.string() }),
  z.object({ type: z.literal("tool"), name: z.string() }),
  z.object({
    type: z.literal("session"),
    update: z.looseObject({ sessionUpdate: z.enum(SESSION_UPDATES) }).transform((update) => update as SessionUpdate)
  }),
  z.object({ type: z.literal("event"), notification: structuredEventNotificationSchema }),
  z.object({ type: z.literal("usage"), input: z.number(), output: z.number(), cost: z.number().nullable() }),
  z.object({ type: z.literal("done"), answer: z.string(), items: z.array(z.unknown()).optional() }),
  z.object({ type: z.literal("error"), message: z.string() }),
])

export type OpenIncognitoSocket = (ticket: string, node: NodeId) => Socket

interface Dependencies {
  fetch: Fetch
  storage: TokenStorage
  server: ServerAddress
  openIncognitoSocket?: OpenIncognitoSocket
  signedOut?: () => void
}

interface Target {
  node: NodeId
  cwd: string
  model?: string
  /** The effort to answer at, as the model's effort option names it, else the one a new session opens on. */
  effort?: string
  /** The space to work in, which the folder decides where this is left out. */
  space?: SpaceId
}

interface Exchange {
  question: string
  answer: string
}

/** What the next turn sends back of the earlier ones: the node's own record of them, or, for a
 * node that answers in text alone, each question with its answer. */
type Memory = { version: typeof STEPS; chat: string; items: unknown[] } | { version: typeof TEXT_ONLY; exchanges: Exchange[] }

export interface PrivateChat extends Target {
  id: string
  draft: string
  running: boolean
  permissions: z.infer<typeof permission>[]
  /** The chat as a session's transcript shows it. */
  session: ChatSession
  memory: Memory
  /** Whether the node lets this chat run every call without asking. */
  offersYolo: boolean
  yolo: boolean
  error?: string
}

export type PrivateChats = Record<string, PrivateChat>
export type Incognito = ReturnType<typeof createIncognito>

interface Run {
  abort: AbortController
  promptId: string
  question: string
  /** Whether the turn runs every call without asking, as last told or about to be told. */
  yolo: boolean
  /** Whether the node has the question, and so hears a change of `yolo` as a steer. */
  told: boolean
  socket?: Socket
  release?: () => void
}

const yoloOf = (chat: PrivateChat) => chat.yolo && chat.offersYolo

const path = (node: NodeId) => `${nodePrefix(node)}/incognito`

export function openPrivateSocket(server: ServerAddress, ticket: string, node: NodeId): Socket {
  const scheme = server.protocol === "https:" ? "wss:" : "ws:"
  return openSocket(`${scheme}//${server.host}${path(node)}/connect`, [PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
}

function skipped(frame: unknown): boolean {
  const type = typeof frame === "object" && frame !== null && "type" in frame ? frame.type : undefined
  return typeof type === "string" && (!UPDATES.has(type) || STEPS_SKIPPED.has(type))
}

function memoryFor(version: number | undefined): Memory {
  return version === STEPS ? { version, chat: randomId(), items: [] } : { version: TEXT_ONLY, exchanges: [] }
}

function answered(session: ChatSession): boolean {
  return (lastTurn(session.turns)?.items ?? []).some((key) => {
    const item = session.entities[key]
    return item?.type === "message" && item.role === "agent" && item.text !== ""
  })
}

export function createIncognito(deps: Dependencies) {
  const state = createStore<PrivateChats>(() => ({}))
  const runs = new Map<string, Run>()
  const versions = new Map<NodeId, number>()
  const yolos = new Map<NodeId, boolean>()
  const request = signedIn(deps.fetch, deps.storage)
  const connect = deps.openIncognitoSocket ?? ((ticket, node) => openPrivateSocket(deps.server, ticket, node))

  function patch(id: string, change: Partial<PrivateChat>) {
    const chat = state.getState()[id]
    if (chat) state.setState({ [id]: { ...chat, ...change } })
  }

  function told(id: string, events: ChatEvent[], extra?: Partial<PrivateChat>) {
    const chat = state.getState()[id]
    if (chat) patch(id, { ...extra, session: reduce(chat.session, events, Date.now()) })
  }

  /** Tells the running turn of a change to YOLO once the node has its question. */
  function steer(id: string, run: Run) {
    const chat = state.getState()[id]
    if (!chat || !run.told || !run.socket || runs.get(id) !== run || yoloOf(chat) === run.yolo) return
    run.yolo = yoloOf(chat)
    try { run.socket.send(JSON.stringify({ type: "yolo", on: run.yolo })) } catch { finish(id, { error: INTERRUPTED }) }
  }

  function release(id: string) {
    const run = runs.get(id)
    if (!run) return
    runs.delete(id)
    run.abort.abort()
    run.release?.()
    run.socket?.close()
  }

  /** Ends the running turn: answered with `answer`, stopped, or failed with `error`. */
  function finish(id: string, end: { answer?: string; items?: unknown[]; stopped?: boolean; error?: string }) {
    const run = runs.get(id)
    const chat = state.getState()[id]
    release(id)
    if (!run || !chat) return
    const events: ChatEvent[] = []
    if (end.answer && !answered(chat.session)) events.push({ type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: end.answer } } })
    events.push({ type: "turn-ended", promptId: run.promptId, stopReason: end.stopped ? "cancelled" : end.error === undefined ? "end_turn" : null, error: end.error ?? null })
    let memory = chat.memory
    if (end.answer !== undefined) {
      memory = memory.version === STEPS
        ? { ...memory, items: end.items ?? memory.items }
        : { ...memory, exchanges: [...memory.exchanges, { question: run.question, answer: end.answer }] }
    }
    told(id, events, { running: false, permissions: [], memory })
  }

  function receive(id: string, event: z.infer<typeof update>) {
    const chat = state.getState()[id]
    switch (event.type) {
      case "text": return told(id, [{ type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: event.text } } }])
      case "tool": return told(id, [{ type: "update", update: { sessionUpdate: "tool_call", toolCallId: randomId(), title: event.name, status: "completed" } }])
      case "session": return told(id, [{ type: "update", update: event.update }])
      case "event": return told(id, eventsOf(event.notification, Date.now(), true))
      case "permission": return patch(id, { permissions: [...chat.permissions.filter(p => p.id !== event.id), event] })
      case "settled": return patch(id, { permissions: chat.permissions.filter(p => p.id !== event.id) })
      case "usage": return
      case "done": return finish(id, { answer: event.answer, items: event.items })
      case "error": return finish(id, { error: event.message || FAILED })
    }
  }

  async function startTurn(id: string, node: NodeId, body: string, run: Run) {
    const active = () => runs.get(id) === run
    try {
      const response = await request(`${path(node)}/ticket`, { method: "POST", signal: run.abort.signal })
      const { ticket } = z.object({ ticket: z.string().min(1) }).parse(await response.json())
      if (!active()) return
      const socket = run.socket = connect(ticket, node)
      const closed = () => { if (active()) finish(id, { error: INTERRUPTED }) }
      const opened = () => {
        socket.removeEventListener("open", opened)
        if (!active()) return
        try { socket.send(body) } catch { return closed() }
        run.told = true
        steer(id, run)
      }
      const message = ({ data }: { data: unknown }) => {
        if (!active()) return
        try {
          if (typeof data !== "string") throw new Error(INVALID)
          const frame: unknown = JSON.parse(data)
          const parsed = update.safeParse(frame)
          if (parsed.success) receive(id, parsed.data)
          else if (!skipped(frame)) throw new Error(INVALID)
        } catch {
          finish(id, { error: INVALID })
        }
      }
      run.release = () => {
        socket.removeEventListener("open", opened)
        socket.removeEventListener("message", message)
        socket.removeEventListener("error", closed)
        socket.removeEventListener("close", closed)
      }
      socket.addEventListener("open", opened)
      socket.addEventListener("message", message)
      socket.addEventListener("error", closed)
      socket.addEventListener("close", closed)
    } catch (error) {
      if (!active()) return
      finish(id, { error: FAILED })
      if (error instanceof SignedOut) deps.signedOut?.()
    }
  }

  function send(id: string) {
    const chat = state.getState()[id]
    if (!chat || chat.running || !chat.draft.trim()) return
    const question = chat.draft.trim()
    const { memory } = chat
    const yolo = yoloOf(chat)
    const earlier = memory.version === STEPS
      ? { items: memory.items, chat: memory.chat, effort: chat.effort, ...(yolo ? { yolo } : {}) }
      : { history: memory.exchanges }
    const body = JSON.stringify({ version: memory.version, cwd: chat.cwd, space: chat.space, model: chat.model, question, ...earlier })
    if ((memory.version === TEXT_ONLY && memory.exchanges.length > MAX_EXCHANGES) || encoder.encode(question).length > MAX_QUESTION_BYTES || encoder.encode(body).length > MAX_BYTES) {
      patch(id, { error: TOO_LARGE })
      return
    }
    const promptId = randomId()
    const run: Run = { abort: new AbortController(), promptId, question, yolo, told: false }
    runs.set(id, run)
    told(id, [{ type: "prompt-sent", promptId, text: question }, { type: "turn-started", promptId }], { draft: "", error: undefined, running: true })
    void startTurn(id, chat.node, body, run)
  }

  return {
    getState: state.getState,
    getInitialState: state.getInitialState,
    subscribe: state.subscribe,
    /** Whether `node` runs incognito chats, which also learns how it answers them. */
    async available(node: NodeId) {
      try {
        const response = await request(`${path(node)}${LIST_VERSIONS}`)
        const { version, versions: spoken = [version], yolo } = capability.parse(await response.json())
        const best = spoken.includes(STEPS) ? STEPS : spoken.includes(TEXT_ONLY) ? TEXT_ONLY : null
        if (best === null) return false
        versions.set(node, best)
        if (best === STEPS && yolo !== undefined) yolos.set(node, yolo)
        else yolos.delete(node)
        return true
      } catch (error) {
        if (error instanceof SignedOut) deps.signedOut?.()
        return false
      }
    },
    /** Whether `node`, once found available, takes a chat's effort and YOLO: the nodes whose capability says whether they offer YOLO. */
    takesOptions: (node: NodeId) => yolos.has(node),
    start({ text = "", sends = true, ...target }: Target & { text?: string; sends?: boolean }) {
      const id = randomId()
      const session = reduce(emptySession(id, target.cwd, target.node), [{ type: "ready" }])
      const memory = memoryFor(versions.get(target.node))
      const effort = yolos.has(target.node) ? target.effort : undefined
      state.setState({ [id]: { ...target, effort, id, draft: text, running: false, permissions: [], session, memory, offersYolo: yolos.get(target.node) ?? false, yolo: false } })
      if (sends) send(id)
      return id
    },
    draft: (id: string, draft: string) => patch(id, { draft, error: undefined }),
    /** Answers the next turn at `effort`, or at the level a new session opens on. */
    effort: (id: string, effort: string | undefined) => patch(id, { effort }),
    /** Runs every call without asking from now on, a running turn's included, or asks again. */
    yolo(id: string, on: boolean) {
      const chat = state.getState()[id]
      if (!chat?.offersYolo || chat.yolo === on) return
      patch(id, { yolo: on })
      const run = runs.get(id)
      if (run) steer(id, run)
    },
    send,
    decide(id: string, permissionId: string, allow: boolean) {
      const socket = runs.get(id)?.socket
      const permissions = state.getState()[id]?.permissions
      if (!socket || !permissions?.some(p => p.id === permissionId)) return
      try {
        socket.send(JSON.stringify({ type: "permission", id: permissionId, allow }))
        patch(id, { permissions: permissions.filter(p => p.id !== permissionId) })
      } catch { finish(id, { error: INTERRUPTED }) }
    },
    stop(id: string) {
      if (runs.has(id)) finish(id, { stopped: true })
    },
    close(id: string) {
      release(id)
      const remaining = { ...state.getState() }
      delete remaining[id]
      state.setState(remaining, true)
    },
    interruptAll() {
      for (const id of runs.keys()) finish(id, { error: INTERRUPTED })
    },
    discardAll() {
      for (const id of runs.keys()) release(id)
      state.setState({}, true)
    },
  }
}
