import type { AvailableCommand, ContentBlock } from "@agentclientprotocol/sdk"

import type { QueuedDelivery } from "@/acp/controls"
import type { ProjectQuestion } from "@/acp/project-question"
import type { StartMode } from "@/acp/wire"
import type { ChatPlacement } from "@/center/model"
import type { Failure } from "@/chat/machine/messages"
import type { OutboxEntry } from "@/chat/outbox"
import type { AskDraft } from "@/chat/question"
import type { SideView } from "@/chat/side-view"
import type { Ask, ChatEvent, ChatSession } from "@/chat/types"
import type { Draft } from "@/composer/draft"
import type { ModelCatalog } from "@/composer/catalog"
import type { LinkEnd } from "@/lib/link-end"
import type { NodeId } from "@/lib/node"
import type { SocketTarget } from "@/nodes/routing"
import type { TranscriptSaved } from "@/orchestration/model"
import type { HeldBy, SessionStatus } from "@/events/stream"
import type { SpaceId } from "@/spaces/api"
import type { SessionControls } from "@/store/controls"
import type { NodeListing } from "@/store/nodes"
import type { Connection } from "@/store/shell"

export const RETRY_FIRST_MS = 500
export const RETRY_MAX_MS = 8000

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

export const NO_NODE_CHAT: NodeChat = { connection: "idle", ended: null, features: [], models: null }

/** What the page shows of the chat, which the store publishes. */
export interface ChatView {
  sessions: Record<string, ChatSession>
  activeSessionId: string | null
  chatError: string | null
  /** The chat socket to the server's own node. */
  chatConnection: ChatConnection
  /** The chat sockets to linked nodes, by target key. */
  nodeChats: Record<string, NodeChat>
  orchestrationRevision: Record<string, number>
  taskTranscriptSaves: Record<string, Record<string, TranscriptSaved>>
  /** What each session shows beside or over its own conversation, by session id. */
  sideViews: Record<string, SideView>
  /** The prompts each session's server refused until the person says how they run in Plan, oldest first. */
  planChoices: Record<string, HeldPrompt[]>
  /** What the person holds on each session's open asks, by `askDraftKey`. */
  askDrafts: Record<string, Record<string, AskDraft>>
  /** Prompts kept until their server takes them, oldest first. */
  outbox: readonly OutboxEntry[]
  /** The new sessions the page is asking for, by request, oldest first. */
  starts: Record<string, Start>
}

/** A prompt as this page sent it, which a Plan choice sends again. */
export interface HeldPrompt {
  content: ContentBlock[]
  steer: boolean
  delivery?: QueuedDelivery
  /** The composer's draft it came from, which a refusal puts back. */
  draft: Draft
}

/** A prompt sent to a session that may refuse it for a Plan choice, until it
 * is answered or its echo shows the server took it. */
export interface Outgoing {
  sessionId: string
  messageId: string
  prompt: HeldPrompt
  /** It went out again with a Plan choice, after its draft left the composer. */
  chosen?: true
}

/** What the rest of the page holds that the chat reads but never changes. */
export interface World {
  connection: Connection
  nodeListing: NodeListing | null
  statuses: Record<string, SessionStatus>
  /** Whether `statuses` is what the server tells now, not what it last told
   * before the stream dropped. */
  statusLive: boolean
  /** The server's own node id, which the processes of its machine link as;
   * null while the server has no link key. */
  hubNode: string | null
  sessionControls: Record<string, SessionControls>
  commands: Record<string, AvailableCommand[]>
  serverFeatures: string[]
  /** The sessions whose chats the page shows. */
  shown: readonly string[]
}

/** Events in reverse order of arrival, so holding one more copies nothing. */
export type EventList = { sessionId: string; event: ChatEvent; next: EventList } | null

/** Which process holds a session, and under which of its tenures. */
export type Holding = Pick<HeldBy, "instance" | "tenure">

/** One of the page's chat sockets. */
export interface LinkModel {
  target: SocketTarget
  /** The channel opening or open, or null while there is none. */
  channel: number | null
  open: boolean
  /** A channel opening over a better route, which takes over from the open
   * one once it opened, or null while none does. */
  superseding: number | null
  retryMs: number
  /** A reconnect waits for its timer. */
  retrying: boolean
  /** The process and its tenure the status named holding the link's
   * session as its reconnect began to wait: a new holder or tenure meanwhile
   * is connected to at once. */
  heldBy: Holding | null
  /** The node turned its link off while the hub listed `listing`: the page
   * connects again once the hub lists anew, not on a timer. */
  off: { listing: NodeListing | null } | null
}

/** A request that needs a socket open while it runs. */
export interface Lease {
  key: string
  target: SocketTarget
  ready: boolean
}

/** A new session the page is asking a node to start. */
export interface Start {
  key: string
  target: SocketTarget
  node: NodeId
  cwd: string
  model?: string
  mode?: StartMode
  space?: SpaceId
  /** Where its chat shows once it starts. */
  placement: ChatPlacement
  attempt: number
  /** The channel it was sent on, while it waits for the answer. */
  sentOn: number | null
  waiting: boolean
  /** What the server asked about its folder. The start waits until the person answers. */
  question?: ProjectQuestion
}

export type Stage = "locating" | "asking" | "queued" | "loading" | "backoff" | "holder"

/** One load of a session. A later load of the same session supersedes it,
 * and from then on it changes nothing. */
export interface Restoration {
  id: number
  sessionId: string
  key: string
  channel: number
  /** The reconnect it belongs to, whose replays run one at a time. */
  batch: number | null
  refresh: boolean
  recoverHost: boolean
  stage: Stage
  /** The session's cwd and title as the load started. */
  cwd: string | null
  title: string | null
  /** Where the load placed the session, once it did. */
  placed: string | null
  pages: number
  attempt: number
  /** The refusal a holder lookup answers, while one runs. */
  refusal: Failure | null
}

/** What arrives for a session while its load is answered. */
export interface Held {
  restoration: number
  events: EventList
  count: number
}

export interface PendingAsk {
  sessionId: string
  ask: Ask
  /** Its socket handed over to another, which takes no answer to it. It
   * shows until the next load of its session shows what is still open. */
  handedOver?: true
}

export interface ChatModel extends ChatView {
  links: Record<string, LinkModel>
  leases: Record<string, Lease>
  restorations: Record<number, Restoration>
  /** Each session's latest restoration and the channel it ran on. */
  latest: Record<string, { id: number; channel: number; inUse?: true }>
  /** Each reconnect's replays waiting their turn, the first running. */
  batches: Record<number, number[]>
  held: Record<string, Held>
  queued: EventList
  /** Each question waiting on the person, by its scoped request id. */
  pendingAsks: Record<string, PendingAsk>
  /** The questions each session settled in its turn. */
  settledAsks: Record<string, Record<string, true>>
  /** Sessions whose load closed the socket as too big to send. */
  tooBig: Record<string, true>
  reopening: Record<string, true>
  /** The message ids of prompts this page sent. */
  sent: Record<string, true>
  /** Prompts sent to sessions that may refuse them for a Plan choice, by prompt id. */
  outgoing: Record<string, Outgoing>
  /** The owner's ids of the native questions this page answered. */
  answeredHere: Record<string, true>
  directoryAsks: { running: number; waiting: number[] }
  /** The sessions the page showed last, latest first, whose linked sockets
   * stay open so showing one again needs no new load. */
  warm: readonly string[]
  nextChannel: number
  nextId: number
}

export function initialView(): ChatView {
  return {
    sessions: {},
    activeSessionId: null,
    chatError: null,
    chatConnection: "idle",
    nodeChats: {},
    orchestrationRevision: {},
    taskTranscriptSaves: {},
    sideViews: {},
    planChoices: {},
    askDrafts: {},
    outbox: [],
    starts: {},
  }
}

export function initialModel(view: ChatView = initialView()): ChatModel {
  return {
    ...view,
    links: {},
    leases: {},
    restorations: {},
    latest: {},
    batches: {},
    held: {},
    queued: null,
    pendingAsks: {},
    settledAsks: {},
    tooBig: {},
    reopening: {},
    sent: {},
    outgoing: {},
    answeredHere: {},
    directoryAsks: { running: 0, waiting: [] },
    warm: [],
    nextChannel: 0,
    nextId: 0,
  }
}

/** The view fields of `state`, read one by one so it costs no iteration. */
export function viewOf(state: ChatView): ChatView {
  return {
    sessions: state.sessions,
    activeSessionId: state.activeSessionId,
    chatError: state.chatError,
    chatConnection: state.chatConnection,
    nodeChats: state.nodeChats,
    orchestrationRevision: state.orchestrationRevision,
    taskTranscriptSaves: state.taskTranscriptSaves,
    sideViews: state.sideViews,
    planChoices: state.planChoices,
    askDrafts: state.askDrafts,
    outbox: state.outbox,
    starts: state.starts,
  }
}

/** The view fields `next` changed from `previous`, or null for none. */
export function changedView(previous: ChatView, next: ChatView): Partial<ChatView> | null {
  let changed: Partial<ChatView> | null = null
  const note = <K extends keyof ChatView>(field: K) => {
    if (previous[field] !== next[field]) (changed ??= {})[field] = next[field]
  }
  note("sessions")
  note("activeSessionId")
  note("chatError")
  note("chatConnection")
  note("nodeChats")
  note("orchestrationRevision")
  note("taskTranscriptSaves")
  note("sideViews")
  note("planChoices")
  note("askDrafts")
  note("outbox")
  note("starts")
  return changed
}

export function initialWorld(): World {
  return { connection: "connecting", nodeListing: null, statuses: {}, statusLive: false, hubNode: null, sessionControls: {}, commands: {}, serverFeatures: [], shown: [] }
}
