import { RequestError, type ContentBlock, type SessionInfo } from "@agentclientprotocol/sdk"
import type { StateCreator } from "zustand/vanilla"

import { connectAcp, type AcpChannel, type AcpEvents, type AskAnswer } from "@/acp/connection"
import { interrupted, interruptionOpen, omittedCount } from "@/acp/meta"
import { TOO_BIG_CLOSE, type OpenSocket } from "@/acp/socket"
import { TICKET_PATH } from "@/acp/wire"
import { messageId, RETRY_FEATURE, NEWER_SERVER, type QueueChange } from "@/acp/composer"
import { answeredText, CANCEL_FEATURE, controllerOf, QUEUE_LANES_FEATURE, questionReply, type QueuedDelivery } from "@/acp/controls"
import { draftFromBlocks } from "@/composer/draft"
import { rewoundSession } from "@/composer/rewind"
import { emptySession, reduce, UNSHOWN_TEXT } from "@/chat/reducer"
import type { Ask, ChatEvent, ChatSession, Holder, RequestId, TakeOverWhen } from "@/chat/types"
import type { ModelCatalog } from "@/composer/catalog"
import { LINK_END_TEXT, linkEnd, type LinkEnd } from "@/lib/link-end"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { instanceKey, selectTarget, sessionTarget, type InstanceTarget } from "@/nodes/routing"
import { listedSession, sessionsApi, type ListedSession, type SessionPage, type SessionsApi } from "@/sessions/api"
import type { RenameParams } from "@/sessions/rename"
import { STRUCTURED_OUTPUT_PAGE_BYTES, type OutputPage } from "@/acp/structured"
import { GUIDE_FEATURE, LIST_FEATURE, TRANSCRIPT_FEATURE, type TranscriptSaved } from "@/orchestration/model"
import type { AppState } from "@/store"
import { Refused } from "@/lib/api"
import { DEVICE_TOKEN, SignedOut, UNAUTHORIZED, type Fetch, type TokenStorage } from "@/store/shell"

export const RETRY_FIRST_MS = 500
export const RETRY_MAX_MS = 8000
const NO_TICKET = "The Caudra server gave no chat ticket"
export const NOT_CONNECTED = "The chat is not connected, so it cannot let go of the session"
export const NOT_OPEN = "The chat is not connected to this session"
export const CLOSE_UNANSWERED = "The chat lost the server before it let go of the session"
export const TOO_BIG_TO_SHOW =
  "The server had more of this session to send at once than the browser takes, so it stopped loading. Open it again to try once more."
/** How many pages of the server's session list a reload looks through for
 * the session its address names. */
const MAX_LIST_PAGES = 50
/** How many sessions a reconnect asks the server where they work at once,
 * leaving the browser room for the page's other requests. */
export const DIRECTORY_ASKS_AT_ONCE = 4
const NOT_FOUND = 404
/** The server's answer to a request it cannot take yet, which changed
 * nothing: it still sends this connection the replay of an earlier load, or
 * it is busy starting other sessions. */
export const TRY_AGAIN = -32003
/** How long a refused request first waits before it is sent again, doubling
 * each time, and how many times it is sent in all. */
export const TRY_AGAIN_FIRST_MS = 250
export const TRY_AGAIN_ATTEMPTS = 6
/** The server's answer to a load of a session another process holds open. */
export const SESSION_IN_USE = -32001

export type ChatConnection = "idle" | "connecting" | "open" | "reconnecting"

/** The chat socket to a linked node, as the page last saw it. */
export interface NodeChat {
  connection: ChatConnection
  /** The server ended the node's link for good, so the page does not
   * connect again on its own until a session of the node is opened. */
  ended: LinkEnd | null
  features: string[]
  models: ModelCatalog | null
}

const NO_NODE_CHAT: NodeChat = { connection: "idle", ended: null, features: [], models: null }

/** The node a shown session is on, the server's own for one not shown. */
export function sessionNode(state: Pick<ChatState, "sessions">, sessionId: string | null): NodeId {
  return nodeOf(sessionId === null ? null : state.sessions[sessionId])
}

/** The chat socket to `node`: the server's own, or a linked node's. */
export function chatConnectionOf(state: Pick<ChatState, "chatConnection" | "nodeChats">, node: NodeId, instance?: string): ChatConnection {
  return node === SELF_NODE ? state.chatConnection : (state.nodeChats[instanceKey(node, instance)] ?? NO_NODE_CHAT).connection
}

/** Whether the chat socket of the node that holds `sessionId` is open. */
export function chatOpenFor(state: Pick<ChatState, "chatConnection" | "nodeChats" | "sessions">, sessionId: string): boolean {
  const { node, instance } = sessionTarget(state, sessionId)
  return chatConnectionOf(state, node, instance) === "open"
}

/** What the node's ACP host says it supports. */
export function featuresOf(state: Pick<AppState, "serverFeatures" | "nodeChats">, node: NodeId, instance?: string): string[] {
  return node === SELF_NODE ? state.serverFeatures : (state.nodeChats[instanceKey(node, instance)] ?? NO_NODE_CHAT).features
}

/** What `sessionId` supports: the controls its last load listed, or what
 * the ACP host of its owning instance supports when the host lists none per session. */
export function sessionFeatures(
  state: Pick<AppState, "serverFeatures" | "nodeChats" | "sessions" | "sessionControls">,
  sessionId: string | null
): string[] {
  const own = sessionId === null ? null : (state.sessionControls[sessionId]?.features ?? null)
  if (own) return own
  const { node, instance } = sessionTarget(state, sessionId)
  return featuresOf(state, node, instance)
}

/** The models the node offers, once it told. */
export function modelsOf(state: Pick<AppState, "modelCatalog" | "nodeChats">, node: NodeId, instance?: string): ModelCatalog | null {
  return node === SELF_NODE ? state.modelCatalog : (state.nodeChats[instanceKey(node, instance)] ?? NO_NODE_CHAT).models
}

/** Why the node's link ended for good, in words, or null while it may come back. */
export function linkEndedText(state: Pick<ChatState, "nodeChats">, node: NodeId, instance?: string): string | null {
  const ended = node === SELF_NODE ? null : (state.nodeChats[instanceKey(node, instance)]?.ended ?? null)
  return ended === null ? null : LINK_END_TEXT[ended]
}

/** Which session is open, kept across reloads and shared with other tabs. */
export interface SessionRoute {
  read: () => string | null
  write: (sessionId: string) => void
}

export interface ChatDeps {
  fetch: Fetch
  storage: TokenStorage
  openSocket: OpenSocket
  route: SessionRoute
  /** Runs `flush` once before the next paint, so a burst of frames costs one render. */
  schedule: (flush: () => void) => void
  newPromptId: () => string
  /** Runs `run` after `ms`, unless the cancel it returns runs first. */
  setTimeout: (run: () => void, ms: number) => () => void
  /** Hears how many events a load of the session holds, as each arrives. */
  held?: (sessionId: string, count: number) => void
}

export interface ChatState {
  listTasks: AcpChannel["listTasks"]
  guideTask: AcpChannel["guideTask"]
  taskTranscript: AcpChannel["taskTranscript"]
  btwAsk: AcpChannel["btwAsk"]
  btwCancel: AcpChannel["btwCancel"]
  sessionChanges: AcpChannel["sessionChanges"]
  changeDiff: AcpChannel["changeDiff"]
  mcpResources: AcpChannel["mcpResources"]
  mcpRead: AcpChannel["mcpRead"]
  orchestrationRevision: Record<string, number>
  taskTranscriptSaves: Record<string, Record<string, TranscriptSaved>>
  queuePrompt: (sessionId: string, content: ContentBlock[], delivery?: QueuedDelivery) => boolean
  refreshQueue: (sessionId: string) => Promise<void>
  changeServerQueue: (sessionId: string, change: QueueChange) => Promise<void>
  favoriteModel: (modelId: string, favorite: boolean, node?: NodeId, instance?: string) => Promise<void>
  rewindPrompt: (sessionId: string, messageId: string) => Promise<void>
  retryPrompt: (sessionId: string) => Promise<void>
  /** Forks `id`, before `messageId` if given, and opens the child, which
   * loads before it takes prompts. The draft the owner handed it goes in its
   * composer, and its warning shows there. */
  forkSession: (id: string, messageId?: string) => Promise<void>
  renameOpenSession: (params: RenameParams) => Promise<{ title: string }>
  canRenameSession: () => boolean
  outputPage: (sessionId: string, toolCallId: string, handle: string, offset: number) => Promise<OutputPage>
  stopChild: (sessionId: string, id: string, kind: "subagent" | "task") => Promise<void>
  /** The channel to `sessionId` while it takes prompts, for a request about it. */
  readyChannel: (sessionId: string) => AcpChannel
  /** The chat socket to the server's own node. */
  chatConnection: ChatConnection
  /** The chat sockets to linked nodes the page opened sessions on. */
  nodeChats: Record<string, NodeChat>
  sessions: Record<string, ChatSession>
  activeSessionId: string | null
  chatError: string | null
  /** Opens a fresh session in `cwd` on `node`, the server's own unless
   * given, on `model` when given, and shows it. */
  newSession: (cwd: string, model?: string, node?: NodeId, instance?: string) => Promise<void>
  /** Prompts the open session, or steers its running turn. False when the
   * session takes no prompt yet, so the text is not sent. */
  send: (text: string) => boolean
  sendContent: (sessionId: string, text: string, content: ContentBlock[]) => boolean
  /** Lists the models of `node`, the server's own unless given, which a
   * linked node's channel opens to list. */
  refreshModels: (node?: NodeId, instance?: string) => Promise<void>
  /** Stops the open session's run: the run the page last saw, where the
   * session fences a cancel, which says so in the chat when that run ended. */
  stop: () => void
  setOption: (configId: string, value: string) => Promise<void>
  answer: (requestId: RequestId, answer: AskAnswer) => void
  /** Reopens the session the route names, once the server is reachable. */
  resume: () => void
  /** Opens the shown session the server closed for a worktree removal
   * again, where the server has it working now. */
  reopen: () => void
  /** Opens the shown session in `cwd`, when the server does not list it. */
  openIn: (cwd: string) => void
  /** Shows a session the server lists, loading it unless it shows already;
   * one that failed or was held elsewhere is loaded again. */
  open: (session: Pick<ListedSession, "id" | "title"> & { cwd: string | null } & Partial<InstanceTarget>) => void
  /** Connects again to a linked node whose link ended for good. */
  reconnectNode: (node: NodeId, instance?: string) => void
  /** Closes a session the page shows and stops showing it, so another
   * program may open it. */
  release: (sessionId: string) => Promise<void>
  /** Asks the terminal holding a session it is not serving here to let
   * go of it as `when` says, then loads it here. Throws what the server
   * said when the terminal keeps it. */
  takeOver: (sessionId: string, when: TakeOverWhen) => Promise<void>
  /** A page of the server's sessions, newest first: the newest page, or the
   * one `cursor` starts. */
  listSessions: (cursor?: string, archived?: boolean) => Promise<SessionPage>
}

/** A load's failure, naming where the session runs. */
export function openFailure(cwd: string, error: string): string {
  return `Could not open the session in ${cwd}: ${error}`
}

function refusedForNow(error: unknown): boolean {
  return error instanceof RequestError && error.code === TRY_AGAIN
}

function heldElsewhere(error: unknown): boolean {
  return error instanceof RequestError && error.code === SESSION_IN_USE
}

function tryAgainDelay(attempt: number): number {
  return TRY_AGAIN_FIRST_MS * 2 ** (attempt - 1)
}

/** The reason a server error carries beside its bare JSON-RPC message, as
 * Caudra puts it: the whole `data`, or its `details`. */
function reason(data: unknown): string | null {
  if (typeof data === "string") {
    return data
  }
  const details = typeof data === "object" && data !== null ? (data as { details?: unknown }).details : undefined
  return typeof details === "string" ? details : null
}

function message(error: unknown): string {
  if (!(error instanceof Error)) {
    return String(error)
  }
  const why = error instanceof RequestError ? reason(error.data) : null
  return why === null || why === error.message ? error.message : `${error.message}: ${why}`
}

/** `request`, failing with the server's reason in the error's message. */
export async function explained<T>(request: Promise<T>): Promise<T> {
  try {
    return await request
  } catch (error) {
    throw new Error(message(error))
  }
}

function transcriptSave(event: ChatEvent): TranscriptSaved | null {
  if (event.type !== "structured") return null
  const saved = event.notification.event
  return "type" in saved && saved.type === "task_transcript_saved" ? saved : null
}

/** Whether an event can change what the Tasks panel lists or shows. */
function changesTasks(event: ChatEvent): boolean {
  switch (event.type) {
    case "subagent":
    case "background-task":
    case "turn-ended":
      return true
    case "structured":
      return "type" in event.notification.event && event.notification.event.type === "task_guidance_queued"
    case "update":
      return event.update.sessionUpdate === "tool_call_update" && ["completed", "failed"].includes(event.update.status ?? "")
    default:
      return false
  }
}

export function cancelAnswer(ask: Ask): AskAnswer {
  return ask.kind === "permission"
    ? { outcome: { outcome: "cancelled" } }
    : ask.kind === "question"
      ? questionReply(null)
      : { action: "cancel" }
}

/** The page's chat socket to one node, and what rides on it. */
interface Link {
  channel: AcpChannel | null
  connecting: Promise<AcpChannel> | null
  retryMs: number
  /** The count the open channel opened as, so a restoration names its
   * channel without keeping a dropped one alive. */
  number: number
  /** The open channel's asks of where sessions work, which it gives up as
   * it drops, before the next channel asks again. */
  asks: Set<AbortController>
  api: SessionsApi
}

/** Runs what it is given once what it was given before has ended. */
type InTurn = (run: () => Promise<void>) => Promise<void>

function serial(): InTurn {
  let last = Promise.resolve()
  return (run) => {
    const turn = last.then(run)
    last = turn.catch(() => undefined)
    return turn
  }
}

/** Runs at most `limit` of the calls it is given at once, the rest in turn
 * as each ends. */
function bounded(limit: number) {
  let running = 0
  const waiting: (() => void)[] = []
  return async <T>(call: () => Promise<T>): Promise<T> => {
    if (running < limit) {
      running++
    } else {
      await new Promise<void>((resolve) => waiting.push(resolve))
    }
    try {
      return await call()
    } finally {
      const next = waiting.shift()
      if (next === undefined) {
        running--
      } else {
        next()
      }
    }
  }
}

export function createChatSlice(deps: ChatDeps): StateCreator<AppState, [], [], ChatState> {
  return (set, get) => {
    const links = new Map<string, Link>()
    const channelLinks = new WeakMap<AcpChannel, Link>()
    let queued: [string, ChatEvent][] = []
    /** Each question waiting on the person, by the session it was asked in.
     * One asked again under its id settles what was asked before with it. */
    const pending = new Map<RequestId, { sessionId: string; ask: Ask; settle: (answer: AskAnswer) => void }>()
    /** The questions each session settled in its turn. One asked again after
     * it was settled, as a change to it that crossed the answer, is
     * answered as cancelled unseen, which the agent drops as late. A session
     * released forgets them: an answer that crossed its release reached
     * nobody, so the session opened again is asked again. */
    const settledAsks = new Map<string, Set<RequestId>>()
    /** What arrives for each session a load is fetching, held until the
     * load succeeds so the view keeps what it shows meanwhile. */
    const loading = new Map<string, ChatEvent[]>()
    /** Each session's latest restoration, and the channel it runs on. One
     * that a later one replaced drops what it learns. */
    const restorations = new Map<string, { channel: number }>()
    /** Counts the channels opened to every node. */
    let channelNumber = 0
    /** Sessions whose load the server closed the socket on as too big to
     * send, which no reconnect loads again until the user opens them. */
    const tooBig = new Set<string>()
    /** The closed sessions the page is asking the server where they moved. */
    const reopening = new Set<string>()
    const asking = bounded(DIRECTORY_ASKS_AT_ONCE)
    /** The message ids of prompts this page sent, which carry no other
     * controller's label. */
    const sent = new Set<string>()
    /** The owner's ids of the native questions this page answered, whose
     * resolution tells it nothing new. */
    const answeredHere = new Set<string>()

    function link(target: InstanceTarget): Link {
      const key = instanceKey(target.node, target.instance)
      let found = links.get(key)
      if (found === undefined) {
        found = {
          channel: null,
          connecting: null,
          retryMs: RETRY_FIRST_MS,
          number: 0,
          asks: new Set(),
          api: sessionsApi(deps.fetch, deps.storage, target.node, target.instance),
        }
        links.set(key, found)
      }
      return found
    }

    function linkOf(sessionId: string): Link {
      return link(sessionTarget(get(), sessionId))
    }

    function channelOf(sessionId: string): AcpChannel | null {
      return linkOf(sessionId).channel
    }

    /** Whether `through` is still the open channel to its node. */
    function live(through: AcpChannel | null): boolean {
      return through !== null && channelLinks.get(through)?.channel === through
    }

    function changeNodeChat(target: InstanceTarget, change: Partial<NodeChat>) {
      const nodeChats = get().nodeChats
      const key = instanceKey(target.node, target.instance)
      set({ nodeChats: { ...nodeChats, [key]: { ...(nodeChats[key] ?? NO_NODE_CHAT), ...change } } })
    }

    function setConnection(target: InstanceTarget, connection: ChatConnection) {
      if (target.node === SELF_NODE) set({ chatConnection: connection })
      else changeNodeChat(target, { connection })
    }

    function setModels(target: InstanceTarget, models: ModelCatalog) {
      if (target.node === SELF_NODE) set({ modelCatalog: models })
      else changeNodeChat(target, { models })
    }

    function endedFor(target: InstanceTarget): boolean {
      return target.node !== SELF_NODE && (get().nodeChats[instanceKey(target.node, target.instance)]?.ended ?? null) !== null
    }

    function flush() {
      const batch = queued
      if (batch.length === 0) {
        return
      }
      queued = []
      const grouped = new Map<string, ChatEvent[]>()
      for (const [sessionId, event] of batch) {
        const events = grouped.get(sessionId)
        if (events === undefined) {
          grouped.set(sessionId, [event])
        } else {
          events.push(event)
        }
      }
      const sessions = { ...get().sessions }
      const orchestrationRevision = { ...get().orchestrationRevision }
      const taskTranscriptSaves = { ...get().taskTranscriptSaves }
      for (const [sessionId, events] of grouped) {
        const session = sessions[sessionId]
        if (session) {
          sessions[sessionId] = reduce(session, events)
          for (const event of events) {
            const saved = transcriptSave(event)
            if (!saved) continue
            const previous = taskTranscriptSaves[sessionId]?.[saved.taskId]
            if (previous?.invocationId === saved.invocationId) {
              if (previous.messages >= saved.messages) continue
            } else {
              orchestrationRevision[sessionId] = (orchestrationRevision[sessionId] ?? 0) + 1
            }
            taskTranscriptSaves[sessionId] = { ...taskTranscriptSaves[sessionId], [saved.taskId]: saved }
          }
          if (events.some(changesTasks)) {
            orchestrationRevision[sessionId] = (orchestrationRevision[sessionId] ?? 0) + 1
          }
        }
      }
      set({ sessions, orchestrationRevision, taskTranscriptSaves })
    }

    function enqueue(sessionId: string, event: ChatEvent) {
      if (event.type === "turn-ended") {
        settledAsks.delete(sessionId)
      }
      if (queued.length === 0) {
        deps.schedule(flush)
      }
      queued.push([sessionId, event])
    }

    function deliverSession(sessionId: string, event: ChatEvent) {
      const held = loading.get(sessionId)
      if (held === undefined) {
        enqueue(sessionId, event)
      } else {
        const count = held.push(event)
        deps.held?.(sessionId, count)
      }
    }

    function settle(requestId: RequestId, answer: AskAnswer | null) {
      const open = pending.get(requestId)
      if (open === undefined) {
        return
      }
      pending.delete(requestId)
      settledAsks.set(open.sessionId, (settledAsks.get(open.sessionId) ?? new Set()).add(requestId))
      if (answer !== null && open.ask.kind === "question") answeredHere.add(open.ask.nativeId)
      open.settle(answer ?? cancelAnswer(open.ask))
      for (const sessionId of Object.keys(get().sessions)) {
        deliverSession(sessionId, { type: "ask-settled", requestId })
      }
    }

    /** What a channel to `node` hears. A linked node's questions take ids of
     * their own, so two nodes asking under the same id answer apart. */
    function eventsFor(target: InstanceTarget): AcpEvents {
      const { node, instance } = target
      const deliver = (sessionId: string, event: ChatEvent) => {
        const session = get().sessions[sessionId]
        if (!session || (session.node === node && session.instance === instance)) deliverSession(sessionId, event)
      }
      const scoped = (requestId: RequestId): RequestId =>
        node === SELF_NODE ? requestId : `${instanceKey(node, instance)}:${String(requestId)}`
      return {
        queueChanged: (sessionId, items) => get().receiveQueue(sessionId, items),
        features: (features) => (node === SELF_NODE ? set({ serverFeatures: features }) : changeNodeChat(target, { features })),
        rewound: (sessionId, messageId) => {
          flush()
          const session = get().sessions[sessionId]
          if (!session) return
          const next = rewoundSession(session, messageId)
          const own = link(target)
          if (next) patch(sessionId, next)
          else if (own.channel) void load(own.channel, own.number, sessionId, false)
        },
        sessionRenamed: ({ sessionId, title }) => get().sessionRenamed(sessionId, title),
        structured: (notification) => deliver(notification.sessionId, { type: "structured", notification }),
        backgroundTask: (report) => deliver(report.sessionId, { type: "background-task", report }),
        btwStarted: (started) => get().receiveBtw(started.sessionId, { type: "started", started }),
        btwUpdate: (update) => get().receiveBtw(update.sessionId, { type: "update", update }),
        btwEnded: (ended) => get().receiveBtw(ended.sessionId, { type: "ended", ended }),
        models: (models) => setModels(target, models),
        update: ({ sessionId, update, _meta }) => {
          if (update.sessionUpdate === "available_commands_update") {
            set({ commands: { ...get().commands, [sessionId]: update.availableCommands } })
          }
          const controller = controllerOf(_meta)
          if (update.sessionUpdate === "user_message_chunk" && update.messageId && controller && !sent.has(update.messageId)) {
            get().attribute(sessionId, update.messageId, controller.label)
          }
          deliver(sessionId, { type: "update", update })
        },
        ask: (sessionId, asked, signal) =>
          new Promise((resolve) => {
            const ask = { ...asked, requestId: scoped(asked.requestId) }
            if (settledAsks.get(sessionId)?.has(ask.requestId)) {
              resolve(cancelAnswer(ask))
              return
            }
            const earlier = pending.get(ask.requestId)
            const answered =
              earlier === undefined
                ? resolve
                : (answer: AskAnswer) => {
                    earlier.settle(answer)
                    resolve(answer)
                  }
            pending.set(ask.requestId, { sessionId, ask, settle: answered })
            signal.addEventListener("abort", () => settle(ask.requestId, null))
            deliver(sessionId, { type: "ask", ask })
          }),
        turnStarted: ({ sessionId, promptId }) =>
          deliver(sessionId, { type: "turn-started", promptId }),
        turnEnded: ({ sessionId, promptId, stopReason, error }) => {
          deliver(sessionId, { type: "turn-ended", promptId, stopReason, error })
          get().patchControls(sessionId, ({ runtime }) => ({ runId: null, runtime: { ...runtime, retry: null } }))
        },
        resolved: (requestId) => settle(scoped(requestId), null),
        refused: ({ sessionId, requestId, message }) => {
          const id = scoped(requestId)
          settledAsks.get(sessionId)?.delete(id)
          deliver(sessionId, { type: "ask-refused", requestId: id, message })
        },
        subagent: (report) => deliver(report.sessionId, { type: "subagent", report }),
        sessionClosed: ({ sessionId, worktree }) => deliver(sessionId, { type: "closed", worktree }),
        unshown: (sessionId) => deliver(sessionId, { type: "notice", text: UNSHOWN_TEXT }),
        interruptionEnded: (sessionId) => deliver(sessionId, { type: "interruption-ended" }),
        runSeen: (sessionId, runId) => {
          if (get().sessionControls[sessionId]?.runId !== runId) get().patchControls(sessionId, { runId })
        },
        runtime: (sessionId, event) => get().receiveRuntime(sessionId, event),
        ownerQueue: (sessionId, queue) => get().receiveOwnerQueue(sessionId, queue),
        questionResolved: ({ sessionId, requestId, status, by }) => {
          if (!answeredHere.delete(requestId)) deliver(sessionId, { type: "notice", text: answeredText(status === "closed" ? null : by, "question") })
        },
        permissionResolved: ({ sessionId, by }) =>
          deliver(sessionId, { type: "notice", text: answeredText(by, "permission") }),
        boundary: ({ sessionId, runId }) => {
          get().patchControls(sessionId, { runId: runId ?? null })
          const own = link(target)
          if (own.channel && get().sessions[sessionId]) void load(own.channel, own.number, sessionId, false)
        },
      }
    }

    async function ticket(): Promise<string> {
      const token = deps.storage.getItem(DEVICE_TOKEN)
      const response = await deps.fetch(TICKET_PATH, {
        method: "POST",
        headers: token ? { Authorization: `Bearer ${token}` } : {},
      })
      if (response.status === UNAUTHORIZED) {
        throw new SignedOut()
      }
      if (!response.ok) {
        throw new Error(`${NO_TICKET}: ${response.status}`)
      }
      return ((await response.json()) as { ticket: string }).ticket
    }

    /** A dropped socket costs the page its live view of the node's
     * sessions, not the sessions, which run on there. The next socket loads
     * each of them again, but for those it was loading when it closed as too
     * big to send. A linked node's link that ended for good connects again
     * only once a session of the node is opened. */
    function closed(target: InstanceTarget, lost: AcpChannel, code: number) {
      const own = link(target)
      if (own.channel !== lost) {
        return
      }
      own.channel = null
      const onNode = (sessionId: string) => linkOf(sessionId) === own
      for (const ask of own.asks) {
        ask.abort()
      }
      own.asks.clear()
      if (code === TOO_BIG_CLOSE) {
        for (const sessionId of [...loading.keys()].filter(onNode)) {
          tooBig.add(sessionId)
          patch(sessionId, { readiness: "failed", failure: TOO_BIG_TO_SHOW, catchingUp: false })
        }
      }
      for (const [requestId, open] of [...pending]) {
        if (onNode(open.sessionId)) settle(requestId, null)
      }
      for (const sessionId of [...settledAsks.keys()].filter(onNode)) {
        settledAsks.delete(sessionId)
      }
      const end = linkEnd(code)
      if (target.node !== SELF_NODE && end !== null) {
        changeNodeChat(target, { connection: "idle", ended: end })
        return
      }
      setConnection(target, "reconnecting")
      retry(target)
    }

    /** Backs off while the server is away, and waits out a signed-out page. */
    /** What a chat failure shows: none once the browser is signed out, which
     * the shell then finds, so the page shows only the sign-in. */
    function shown(error: unknown): string | null {
      if (error instanceof SignedOut) {
        void get().refresh()
        return null
      }
      return message(error)
    }

    function retry(target: InstanceTarget) {
      const own = link(target)
      const delay = own.retryMs
      own.retryMs = Math.min(own.retryMs * 2, RETRY_MAX_MS)
      deps.setTimeout(() => {
        if (get().connection === "signed-out") {
          retry(target)
        } else if (!endedFor(target)) {
          void connect(target).catch(() => undefined)
        }
      }, delay)
    }

    /** Opens a channel to `node`. It is done once the channel is up, so a
     * channel that drops while its sessions still load leaves the next
     * connect to open one afresh. */
    async function open(target: InstanceTarget): Promise<AcpChannel> {
      const { node, instance } = target
      const own = link(target)
      const opened = connectAcp(await deps.openSocket(await ticket(), node, instance), eventsFor(target))
      await opened.initialize()
      channelLinks.set(opened, own)
      own.channel = opened
      own.number = ++channelNumber
      own.retryMs = RETRY_FIRST_MS
      const sessions = Object.fromEntries(
        Object.entries(get().sessions).map(([id, session]) => [
          id,
          linkOf(id) !== own || session.readiness === "closed" || tooBig.has(id)
            ? session
            : { ...session, readiness: "loading" as const },
        ])
      )
      if (node === SELF_NODE) {
        set({ chatConnection: "open", chatError: null, sessions })
      } else {
        set({ sessions })
        changeNodeChat(target, { connection: "open", ended: null })
      }
      void opened.closed.then((code) => closed(target, opened, code))
      void loadAll(opened, own.number, target)
      return opened
    }

    /** Loads every session of `node` that `through`, channel `number`, has
     * not restored yet: one the user opened meanwhile already has its turn
     * and questions, which the server does not send a connection twice. One
     * the server closed stays closed until the user opens it again. Each
     * asks where it works at once, so one a removal is still moving holds up
     * no other, then loads once the one before it has. */
    async function loadAll(through: AcpChannel, number: number, target: InstanceTarget) {
      const inTurn = serial()
      const restoring = Object.entries(get().sessions).filter(
        ([sessionId, session]) =>
          linkOf(sessionId) === link(target) &&
          session.readiness !== "closed" &&
          !tooBig.has(sessionId) &&
          restorations.get(sessionId)?.channel !== number
      )
      await Promise.all(restoring.map(([sessionId]) => load(through, number, sessionId, true, inTurn)))
    }

    /** Where the server says `sessionId` works now, when that may differ
     * from where the page has it: `null` for a session in a remote
     * workspace, which no removal moves, and for one the server has not
     * saved, which only the host knows of. The ask is sent only while the
     * load is `current`, and `null` answers one that no longer is. */
    async function movedTo(own: Link, sessionId: string, current: () => boolean): Promise<string | null> {
      const ask = new AbortController()
      own.asks.add(ask)
      try {
        const directory = await asking(async () => (current() ? await own.api.directory(sessionId, ask.signal) : null))
        return directory === null || directory.remote ? null : directory.cwd
      } catch (error) {
        if (error instanceof Refused && error.status === NOT_FOUND) {
          return null
        }
        throw error
      } finally {
        own.asks.delete(ask)
      }
    }

    /** The open channel to `node`, opened first when there is none. A
     * linked node's failure shows on its node, never as the chat's error. */
    function connect(target: InstanceTarget): Promise<AcpChannel> {
      const own = link(target)
      if (own.channel !== null) {
        return Promise.resolve(own.channel)
      }
      if (chatConnectionOf(get(), target.node, target.instance) === "idle") {
        setConnection(target, "connecting")
      }
      own.connecting ??= open(target)
        .catch((error: unknown) => {
          const failure = shown(error)
          if (target.node === SELF_NODE) set({ chatConnection: "reconnecting", chatError: failure })
          else changeNodeChat(target, { connection: "reconnecting" })
          retry(target)
          throw error
        })
        .finally(() => {
          own.connecting = null
        })
      return own.connecting
    }

    /** Closes the session `through`, done only once the server said so. */
    async function closeOn(through: AcpChannel | null, sessionId: string) {
      if (through === null) {
        throw new Error(NOT_CONNECTED)
      }
      const lost = through.closed.then(() => {
        throw new Error(CLOSE_UNANSWERED)
      })
      await Promise.race([through.closeSession(sessionId), lost])
    }

    function patch(sessionId: string, change: Partial<ChatSession>) {
      const session = get().sessions[sessionId]
      if (session) {
        set({ sessions: { ...get().sessions, [sessionId]: { ...session, ...change } } })
      }
    }

    /** The server's own entry for a session: where it runs and its name. */
    async function locate(through: AcpChannel, sessionId: string): Promise<SessionInfo | null> {
      let cursor: string | undefined
      for (let page = 0; page < MAX_LIST_PAGES; page++) {
        const listed = await through.listSessions(cursor)
        const found = listed.sessions.find((info) => info.sessionId === sessionId)
        if (found) {
          return found
        }
        if (!listed.nextCursor) {
          return null
        }
        cursor = listed.nextCursor
      }
      return null
    }

    /** Loads a session, then says how it settles. */
    function loaded(through: AcpChannel, sessionId: string, cwd: string) {
      return async (): Promise<ChatEvent[]> => {
        const loaded = await through.loadSession(sessionId, cwd)
        get().receiveSessionMeta(sessionId, loaded._meta)
        void get().refreshQueue(sessionId)
        return [
          { type: "config", configOptions: loaded.configOptions ?? [], omitted: omittedCount(loaded._meta) },
          { type: "interruption", told: interrupted(loaded._meta), open: interruptionOpen(loaded._meta) },
          { type: "ready" },
        ]
      }
    }

    /** The process the server says holds `sessionId`, or one it cannot name. */
    async function holderOf(sessionId: string): Promise<Holder> {
      const held = await linkOf(sessionId).api.held().catch(() => [])
      const holder = held.find((session) => session.id === sessionId)
      const status = get().statuses[sessionId]
      return {
        pid: holder?.pid ?? null,
        kind: status?.held_by?.kind ?? (holder?.takeOver || status?.holder === "terminal" ? "tui" : "process"),
        takeOver: holder?.takeOver ?? false,
      }
    }

    /** Replays a session once, and says whether what it replayed shows. It
     * shows only once the server answers `request` and while the restoration
     * is `current`, in place of what the session showed and at once, then
     * settles as `request` says, so no later restoration starts before the
     * session takes prompts; otherwise the view stays as it was, but for the
     * questions that came meanwhile. */
    async function replay(sessionId: string, request: () => Promise<ChatEvent[]>, current: () => boolean) {
      const held: ChatEvent[] = []
      loading.set(sessionId, held)
      let shown = false
      try {
        const settled = await request()
        if (current()) {
          const fallback = settled.filter((event) => event.type === "interruption")
          const after = settled.filter((event) => event.type !== "interruption")
          for (const event of [{ type: "reset" } as const, ...fallback, ...held, ...after]) {
            enqueue(sessionId, event)
          }
          flush()
          shown = true
        }
        return shown
      } finally {
        if (loading.get(sessionId) === held) {
          loading.delete(sessionId)
        }
        if (!shown) {
          for (const event of held) {
            if (event.type === "ask" || event.type === "ask-settled") {
              deliverSession(sessionId, event)
            }
          }
        }
      }
    }

    /** Waits `ms`, or less when `through` closes first. A promise cannot drop
     * a listener, so each wait leaves one on `through.closed`: at most
     * `TRY_AGAIN_ATTEMPTS` for each request. */
    function backOff(through: AcpChannel, ms: number): Promise<void> {
      return new Promise((resolve) => {
        const cancel = deps.setTimeout(resolve, ms)
        void through.closed.then(() => {
          cancel()
          resolve()
        })
      })
    }

    /** Fetches a session again rather than replaying what the page missed:
     * the load replays the transcript, then the running turn. A load the
     * server cannot take yet waits and tries again, unless the channel drops
     * meanwhile and the next one loads it, up to `TRY_AGAIN_ATTEMPTS` times. A
     * failure stays with its session, so it shows only while that session
     * is open, and the next load clears it. A session the address named
     * loads where the server says it runs, under the name the server lists:
     * loading a session the server still holds open replays no name. Each
     * load replaces the session's earlier restoration, which then changes
     * nothing more, and the session takes prompts only once a load shows.
     * `through` is the open channel, and `number` the count it opened as.
     * `ask` says the page's cwd may predate a removal that moved the
     * session, so the load asks the server where it works now, and keeps
     * the page's own unless the server names one. `inTurn` runs the replay
     * once the loads before it have run theirs. */
    async function load(
      through: AcpChannel,
      number: number,
      sessionId: string,
      ask: boolean,
      inTurn: InTurn = (run) => run()
    ) {
      const session = get().sessions[sessionId]
      if (session === undefined) {
        return
      }
      const restoration = { channel: number }
      restorations.set(sessionId, restoration)
      const own = linkOf(sessionId)
      const latest = () => restorations.get(sessionId) === restoration
      const current = () => latest() && own.channel === through && linkOf(sessionId) === own
      patch(sessionId, { readiness: "loading", failure: null, blockedBy: null })
      let cwd: string | null = null
      try {
        const listed = session.cwd === null ? await locate(through, sessionId) : null
        const asked = ask && session.cwd !== null ? await movedTo(own, sessionId, current) : null
        if (!current()) {
          return
        }
        cwd = asked ?? session.cwd ?? listed?.cwd ?? null
        if (cwd === null) {
          patch(sessionId, { missing: true, readiness: "failed" })
          return
        }
        const placed = cwd
        patch(sessionId, { cwd: placed, missing: false, title: listed?.title ?? session.title })
        void get().refreshProjectsFor(placed, session.node)
        await inTurn(() => replayed(through, sessionId, placed, current, latest))
      } catch (error) {
        if (!latest()) {
          return
        }
        patch(sessionId, { catchingUp: false })
        if (own.channel === through) {
          const failure = cwd === null ? message(error) : openFailure(cwd, message(error))
          patch(sessionId, { readiness: "failed", failure })
        }
      }
    }

    /** Replays a session from `cwd`, waiting and trying again as `load`
     * says. */
    async function replayed(
      through: AcpChannel,
      sessionId: string,
      cwd: string,
      current: () => boolean,
      latest: () => boolean
    ) {
      if (!current()) {
        return
      }
      const request = loaded(through, sessionId, cwd)
      for (let attempt = 1; ; attempt++) {
        try {
          if (await replay(sessionId, request, current)) {
            patch(sessionId, { catchingUp: false })
          }
          return
        } catch (error) {
          if (heldElsewhere(error)) {
            if (!current()) return
            const blockedBy = get().statuses[sessionId]?.held_by ? null : await holderOf(sessionId)
            if (!current()) return
            const owner = get().statuses[sessionId]?.held_by
            if (owner) {
              const session = get().sessions[sessionId]
              if (session?.node === SELF_NODE) {
                get().open({ id: sessionId, cwd, title: session.title, node: owner.node, instance: owner.instance })
                return
              }
              throw error
            }
            patch(sessionId, { readiness: "held", blockedBy, interrupted: null, catchingUp: false })
            return
          }
          if (!refusedForNow(error) || attempt >= TRY_AGAIN_ATTEMPTS) {
            throw error
          }
        }
        if (!current()) {
          return
        }
        patch(sessionId, { catchingUp: true })
        await backOff(through, tryAgainDelay(attempt))
        if (!current()) {
          if (latest()) {
            patch(sessionId, { catchingUp: false })
          }
          return
        }
      }
    }

    /** Opens a session in `cwd` on `node`, again after a wait while it
     * cannot start one yet, on the next channel when this one drops
     * meanwhile. */
    async function started(cwd: string, model: string | undefined, target: InstanceTarget) {
      for (let attempt = 1; ; attempt++) {
        const through = await connect(target)
        try {
          return await through.newSession(cwd, model)
        } catch (error) {
          if (!refusedForNow(error) || attempt >= TRY_AGAIN_ATTEMPTS) {
            throw error
          }
        }
        await backOff(through, tryAgainDelay(attempt))
      }
    }

    async function prompt(through: AcpChannel, session: ChatSession, text: string, content: ContentBlock[]) {
      const steer = session.turn !== null
      const promptId = deps.newPromptId()
      const id = messageId()
      sent.add(id)
      enqueue(session.id, { type: "prompt-sent", promptId, messageId: id, text, steer, content })
      flush()
      try {
        const answered = await through.prompt(session.id, promptId, content, steer, id)
        if (!steer) {
          enqueue(session.id, { type: "turn-ended", promptId, stopReason: answered.stopReason, error: null })
        }
      } catch (error) {
        if (live(through)) {
          enqueue(session.id, { type: "turn-ended", promptId, stopReason: null, error: message(error) })
        }
      }
    }

    /** Loads a session the server closed for a worktree removal from where
     * the server says it works now, which it answers once the removal has
     * moved it, never from a listing that may predate the move. The session
     * stays closed meanwhile, so no reconnect loads it from where it was;
     * one the server cannot place says why and stays closed. One in a remote
     * workspace, which no removal moves, keeps where the page has it. */
    async function reopenSession(sessionId: string) {
      if (reopening.has(sessionId)) {
        return
      }
      reopening.add(sessionId)
      const target = sessionTarget(get(), sessionId)
      const own = link(target)
      let moved: string | null
      try {
        const directory = await own.api.directory(sessionId)
        moved = directory.remote ? null : directory.cwd
      } catch (error) {
        patch(sessionId, { failure: message(error) })
        return
      } finally {
        reopening.delete(sessionId)
      }
      const session = get().sessions[sessionId]
      if (session?.readiness !== "closed") {
        return
      }
      patch(sessionId, { cwd: moved ?? session.cwd, missing: false, readiness: "loading" })
      void get().refreshSessions()
      void get().refreshProjects()
      restore(target, sessionId)
    }

    /** Loads a session on its node's open channel, or opens one, which
     * loads it. */
    function restore(target: InstanceTarget, sessionId: string, ask = false) {
      const own = link(target)
      if (own.channel === null) {
        void connect(target).catch(() => undefined)
      } else {
        void load(own.channel, own.number, sessionId, ask)
      }
    }

    function active(): ChatSession | null {
      const { activeSessionId, sessions } = get()
      return activeSessionId === null ? null : (sessions[activeSessionId] ?? null)
    }

    /** The channel to `sessionId` while it takes prompts, for a request about it. */
    function opened(sessionId: string): AcpChannel {
      const through = channelOf(sessionId)
      if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_OPEN)
      return through
    }

    /** The open session and the channel to it, while it takes prompts. */
    function ready(): [ChatSession, AcpChannel] | null {
      const session = active()
      const through = session === null ? null : channelOf(session.id)
      return session?.readiness === "ready" && through !== null ? [session, through] : null
    }

    function supports(sessionId: string, feature: string): boolean {
      return sessionFeatures(get(), sessionId).includes(feature)
    }

    return {
      queuePrompt: (sessionId, content, delivery = "queue") => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") return false
        const id = messageId()
        sent.add(id)
        void through.prompt(sessionId, id, content, false, id, delivery).catch((error) => {
          if (live(through)) set({ chatError: shown(error) })
        })
        return true
      },
      refreshQueue: async (sessionId) => {
        const through = channelOf(sessionId)
        const previous = get().queuedPrompts[sessionId]
        if (!through) return
        try {
          if (supports(sessionId, QUEUE_LANES_FEATURE)) {
            const queue = await through.ownerQueue(sessionId)
            if (live(through)) get().receiveOwnerQueue(sessionId, queue)
            return
          }
          const items = await through.listQueue(sessionId)
          if (live(through) && get().queuedPrompts[sessionId] === previous) get().receiveQueue(sessionId, items)
        } catch (error) {
          if (live(through)) set({ chatError: shown(error) })
        }
      },
      changeServerQueue: async (sessionId, change) => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        await through.changeQueue(sessionId, change)
      },
      favoriteModel: async (modelId, favorite, node = SELF_NODE, instance) => {
        const target = selectTarget(get(), node, { instance })
        const through = link(target).channel
        if (!through) throw new Error(NOT_CONNECTED)
        const modelCatalog = await through.favoriteModel(modelId, favorite)
        if (modelCatalog && live(through)) setModels(target, modelCatalog)
      },
      rewindPrompt: async (sessionId, messageId) => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        const content = await through.rewind(sessionId, messageId)
        get().setDraft(sessionId, draftFromBlocks(content))
      },
      retryPrompt: async (sessionId) => {
        if (!supports(sessionId, RETRY_FEATURE)) throw new Error(NEWER_SERVER)
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        await through.retry(sessionId)
      },
      canRenameSession: () => link(sessionTarget(get(), get().activeSessionId)).channel?.supportsSessionRename() ?? false,
      renameOpenSession: async (params) => (await connect(sessionTarget(get(), params.sessionId))).renameSession(params),
      forkSession: async (id, messageId) => {
        const target = sessionTarget(get(), id)
        const through = await connect(target)
        const cwd = get().sessions[id]?.cwd ?? (await link(target).api.directory(id)).cwd
        const forked = await through.forkSession({ sessionId: id, cwd, mcpServers: [], ...(messageId ? { messageId } : {}) })
        get().receiveFork(forked.sessionId, forked._meta)
        get().open({ id: forked.sessionId, cwd, title: get().sessions[id]?.title ?? null, ...target })
        void get().refreshSessions()
      },
      outputPage: async (sessionId, toolCallId, handle, offset) => {
        const through = channelOf(sessionId)
        if (!through) throw new Error(NOT_CONNECTED)
        return through.outputPage(sessionId, toolCallId, handle, offset, STRUCTURED_OUTPUT_PAGE_BYTES)
      },
      stopChild: async (sessionId, id, kind) => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        await explained(through.stopChild(sessionId, id, kind))
      },
      listTasks: async (sessionId) => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        if (!supports(sessionId, LIST_FEATURE)) throw new Error(NEWER_SERVER)
        return explained(through.listTasks(sessionId))
      },
      guideTask: async (sessionId, taskId, text, interrupt) => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        if (!supports(sessionId, GUIDE_FEATURE)) throw new Error(NEWER_SERVER)
        return explained(through.guideTask(sessionId, taskId, text, interrupt))
      },
      taskTranscript: async (sessionId, taskId, cursor) => {
        const through = channelOf(sessionId)
        if (!through || get().sessions[sessionId]?.readiness !== "ready") throw new Error(NOT_CONNECTED)
        if (!supports(sessionId, TRANSCRIPT_FEATURE)) throw new Error(NEWER_SERVER)
        return explained(through.taskTranscript(sessionId, taskId, cursor))
      },
      readyChannel: opened,
      btwAsk: async (sessionId, question, newThread, taskId) => explained(opened(sessionId).btwAsk(sessionId, question, newThread, taskId)),
      btwCancel: async (sessionId, runId) => explained(opened(sessionId).btwCancel(sessionId, runId)),
      sessionChanges: async (sessionId, request) => explained(opened(sessionId).sessionChanges(sessionId, request)),
      changeDiff: async (sessionId, messageId, path) => explained(opened(sessionId).changeDiff(sessionId, messageId, path)),
      mcpResources: async (sessionId) => explained(opened(sessionId).mcpResources(sessionId)),
      mcpRead: async (sessionId, server, uri) => explained(opened(sessionId).mcpRead(sessionId, server, uri)),
      orchestrationRevision: {},
      taskTranscriptSaves: {},
      chatConnection: "idle",
      nodeChats: {},
      sessions: {},
      activeSessionId: null,
      chatError: null,
      newSession: async (cwd, model, node = SELF_NODE, instance) => {
        try {
          const target = selectTarget(get(), node, { instance, cwd, newSession: true })
          const opened = await started(cwd, model, target)
          get().receiveSessionMeta(opened.sessionId, opened._meta)
          const session = {
            ...emptySession(opened.sessionId, cwd, node),
            instance: target.instance,
            configOptions: opened.configOptions ?? [],
            configOmitted: omittedCount(opened._meta),
            readiness: "ready" as const,
          }
          set({
            sessions: { ...get().sessions, [session.id]: session },
            activeSessionId: session.id,
            chatError: null,
          })
          deps.route.write(session.id)
          void get().refreshProjectsFor(cwd, node)
        } catch (error) {
          set({ chatError: shown(error) })
        }
      },
      send: (text) => {
        const open = ready()
        if (open === null) {
          return false
        }
        void prompt(open[1], open[0], text, [{ type: "text", text }])
        return true
      },
      sendContent: (sessionId, text, content) => {
        const session = get().sessions[sessionId]
        const through = channelOf(sessionId)
        if (session?.readiness !== "ready" || through === null || !chatOpenFor(get(), sessionId)) return false
        void prompt(through, session, text, content)
        return true
      },
      refreshModels: async (node = SELF_NODE, instance) => {
        try {
          const target = selectTarget(get(), node, { instance })
          const through = node === SELF_NODE ? link(target).channel : await connect(target)
          if (!through) return
          const models = await through.listModels()
          if (models && live(through)) setModels(target, models)
        } catch (error) {
          set({ chatError: shown(error) })
        }
      },
      stop: () => {
        const open = ready()
        if (open === null) return
        const [{ id }, through] = open
        if (!supports(id, CANCEL_FEATURE)) {
          void through.cancel(id)
          return
        }
        get().cancelRun(id).then(
          (text) => {
            if (text !== null) deliverSession(id, { type: "notice", text })
          },
          (error) => {
            if (live(through)) set({ chatError: shown(error) })
          }
        )
      },
      setOption: async (configId, value) => {
        const open = ready()
        if (open === null) {
          return
        }
        const [session, through] = open
        try {
          const updated = await through.setConfigOption(session.id, configId, value)
          const omitted = omittedCount(updated._meta)
          enqueue(session.id, { type: "config", configOptions: updated.configOptions, omitted })
        } catch (error) {
          set({ chatError: shown(error) })
        }
      },
      answer: (requestId, answer) => settle(requestId, answer),
      resume: () => {
        const sessionId = deps.route.read()
        if (sessionId === null || get().sessions[sessionId]) {
          set({ activeSessionId: sessionId })
          return
        }
        get().open({ id: sessionId, cwd: null, title: null, node: nodeOf(get().statuses[sessionId]) })
      },
      reopen: () => {
        const session = active()
        if (session?.readiness === "closed") {
          void reopenSession(session.id)
        }
      },
      openIn: (cwd) => {
        const session = active()
        if (session === null || session.cwd !== null) {
          return
        }
        patch(session.id, { cwd, missing: false })
        restore(sessionTarget(get(), session.id), session.id)
      },
      open: (listed) => {
        const shown = get().sessions[listed.id]
        const owner = get().statuses[listed.id]?.held_by
        const node = owner?.node ?? listed.node ?? shown?.node ?? SELF_NODE
        set({ activeSessionId: listed.id, chatError: null })
        deps.route.write(listed.id)
        let target: InstanceTarget
        try {
          target = selectTarget(get(), node, {
            instance: owner?.instance ?? listed.instance ?? shown?.instance,
            cwd: listed.cwd ?? undefined,
            savedSession: true,
          })
        } catch (error) {
          const session = shown ?? emptySession(listed.id, listed.cwd, node)
          set({ sessions: { ...get().sessions, [listed.id]: { ...session, readiness: "failed", failure: message(error) } } })
          return
        }
        const sameHost = shown?.node === target.node && shown.instance === target.instance
        if (sameHost && (shown.readiness === "loading" || shown.readiness === "ready")) {
          get().reconnectNode(node, target.instance)
          return
        }
        if (endedFor(target)) changeNodeChat(target, { ended: null })
        if (sameHost && shown.readiness === "closed") {
          void reopenSession(listed.id)
          return
        }
        tooBig.delete(listed.id)
        const session = shown ?? { ...emptySession(listed.id, listed.cwd, node), title: listed.title }
        set({ sessions: { ...get().sessions, [listed.id]: { ...session, ...target, cwd: listed.cwd, missing: false } } })
        restore(target, listed.id, shown !== undefined)
      },
      reconnectNode: (node, instance) => {
        const target = { node, instance }
        if (!endedFor(target)) return
        changeNodeChat(target, { ended: null })
        void connect(target).catch(() => undefined)
      },
      release: async (sessionId) => {
        const session = get().sessions[sessionId]
        if (session === undefined) {
          return
        }
        const through = channelOf(sessionId)
        if (session.readiness === "ready") {
          await closeOn(through, sessionId)
        }
        restorations.delete(sessionId)
        tooBig.delete(sessionId)
        settledAsks.delete(sessionId)
        const { activeSessionId } = get()
        set({
          sessions: Object.fromEntries(Object.entries(get().sessions).filter(([id]) => id !== sessionId)),
          activeSessionId: activeSessionId === sessionId ? null : activeSessionId,
        })
      },
      takeOver: async (sessionId, when) => {
        const { api } = linkOf(sessionId)
        await api.takeOver(sessionId, when)
        const session = get().sessions[sessionId]
        if (session === undefined) {
          return
        }
        const cwd = session.cwd ?? (await api.directory(sessionId)).cwd
        get().open({ id: sessionId, cwd, title: session.title, node: session.node, instance: session.instance })
      },
      listSessions: async (cursor, archived) => {
        const through = await connect({ node: SELF_NODE })
        if (archived && !through.supportsSessionArrangement()) throw new Error("Select a project to view archived sessions on this server")
        const listed = await through.listSessions(cursor, undefined, archived)
        return { sessions: listed.sessions.map(listedSession), nextCursor: listed.nextCursor ?? null }
      },
    }
  }
}
