import { z } from "zod"
import { createStore } from "zustand/vanilla"

import type { ServerAddress } from "@/acp/socket"
import { TICKET_PROTOCOL_PREFIX } from "@/acp/wire"
import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { SignedOut, type Fetch, type TokenStorage } from "@/store/shell"
import { openSocket, type Socket } from "@/transport/socket"

const VERSION = 1
const PROTOCOL = "caudra.incognito"
const MAX_BYTES = 1024 * 1024
const MAX_QUESTION_BYTES = 64 * 1024
const MAX_EXCHANGES = 128
const INTERRUPTED = "Disconnected. The question was not resent."
const STOPPED = "Stopped"
const FAILED = "Could not start this incognito turn. Check the connection and try again."
const INVALID = "The machine sent an invalid response."
const TOO_LARGE = "This chat reached its limit. Shorten the question or start a new incognito chat."
const encoder = new TextEncoder()
const permission = z.object({ type: z.literal("permission"), id: z.string(), tool: z.string(), detail: z.string() })
const update = z.discriminatedUnion("type", [
  permission,
  z.object({ type: z.literal("text"), text: z.string() }),
  z.object({ type: z.literal("tool"), name: z.string() }),
  z.object({ type: z.literal("usage"), input: z.number(), output: z.number(), cost: z.number().nullable() }),
  z.object({ type: z.literal("done"), answer: z.string() }),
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
}

export interface PrivateTurn {
  question: string
  answer: string
  tools: string[]
  error?: string
}

export interface PrivateChat extends Target {
  id: string
  draft: string
  running: boolean
  permissions: z.infer<typeof permission>[]
  turns: PrivateTurn[]
  error?: string
}

export type PrivateChats = Record<string, PrivateChat>
export type Incognito = ReturnType<typeof createIncognito>

interface Run {
  abort: AbortController
  socket?: Socket
  release?: () => void
}

const path = (node: NodeId) => `${nodePrefix(node)}/incognito`

export function openPrivateSocket(server: ServerAddress, ticket: string, node: NodeId): Socket {
  const scheme = server.protocol === "https:" ? "wss:" : "ws:"
  return openSocket(`${scheme}//${server.host}${path(node)}/connect`, [PROTOCOL, TICKET_PROTOCOL_PREFIX + ticket])
}

export function createIncognito(deps: Dependencies) {
  const state = createStore<PrivateChats>(() => ({}))
  const runs = new Map<string, Run>()
  const request = signedIn(deps.fetch, deps.storage)
  const connect = deps.openIncognitoSocket ?? ((ticket, node) => openPrivateSocket(deps.server, ticket, node))

  function patch(id: string, change: Partial<PrivateChat>) {
    const chat = state.getState()[id]
    if (chat) state.setState({ [id]: { ...chat, ...change } })
  }

  function last(id: string, change: Partial<PrivateTurn>, extra?: Partial<PrivateChat>) {
    const turns = state.getState()[id].turns.slice()
    turns[turns.length - 1] = { ...turns[turns.length - 1], ...change }
    patch(id, { ...extra, turns })
  }

  function release(id: string) {
    const run = runs.get(id)
    if (!run) return
    runs.delete(id)
    run.abort.abort()
    run.release?.()
    run.socket?.close()
  }

  function finish(id: string, change: Partial<PrivateTurn>) {
    release(id)
    last(id, change, { running: false, permissions: [] })
  }

  function receive(id: string, event: z.infer<typeof update>) {
    const chat = state.getState()[id]
    const turn = chat.turns[chat.turns.length - 1]
    switch (event.type) {
      case "text": return last(id, { answer: turn.answer + event.text })
      case "tool": return last(id, { tools: [...turn.tools, event.name] })
      case "permission": return patch(id, { permissions: [...chat.permissions.filter(p => p.id !== event.id), event] })
      case "usage": return
      case "done": return finish(id, { answer: event.answer })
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
        try { socket.send(body) } catch { closed() }
      }
      const message = ({ data }: { data: unknown }) => {
        if (!active()) return
        try {
          if (typeof data !== "string") throw new Error(INVALID)
          receive(id, update.parse(JSON.parse(data)))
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
    const history = chat.turns.filter(t => t.error === undefined).map(({ question, answer }) => ({ question, answer }))
    const body = JSON.stringify({ version: VERSION, cwd: chat.cwd, model: chat.model, question, history })
    if (history.length > MAX_EXCHANGES || encoder.encode(question).length > MAX_QUESTION_BYTES || encoder.encode(body).length > MAX_BYTES) {
      patch(id, { error: TOO_LARGE })
      return
    }
    const run = { abort: new AbortController() }
    runs.set(id, run)
    patch(id, { draft: "", error: undefined, running: true, turns: [...chat.turns, { question, answer: "", tools: [] }] })
    void startTurn(id, chat.node, body, run)
  }

  return {
    getState: state.getState,
    getInitialState: state.getInitialState,
    subscribe: state.subscribe,
    async available(node: NodeId) {
      try {
        const response = await request(path(node))
        return (await response.json()).version === VERSION
      } catch (error) {
        if (error instanceof SignedOut) deps.signedOut?.()
        return false
      }
    },
    start({ text = "", sends = true, ...target }: Target & { text?: string; sends?: boolean }) {
      const id = randomId()
      state.setState({ [id]: { ...target, id, draft: text, running: false, turns: [], permissions: [] } })
      if (sends) send(id)
      return id
    },
    draft: (id: string, draft: string) => patch(id, { draft, error: undefined }),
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
      if (runs.has(id)) finish(id, { error: STOPPED })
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
