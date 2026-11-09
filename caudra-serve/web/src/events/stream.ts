import { z } from "zod"

import { nodeIdSchema, type NodeId } from "@/lib/node"
import { instanceSchema } from "@/nodes/api"
import { DEVICE_TOKEN, type Fetch, type TokenStorage } from "@/store/shell"

export const EVENTS_PATH = "/api/events"
export const SNAPSHOT_EVENT = "snapshot"
export const STATUS_EVENT = "status"
/** A node linked, dropped its link, was revoked, or told its policy. */
export const NODE_EVENT = "node"
/** Every node that changed since the server started, once as a stream opens. */
export const NODES_EVENT = "nodes"
/** The last event of a stream the server ended at its age, to be opened
 * again at once. */
export const RENEW_EVENT = "renew"
const EVENT_FIELD = "event:"
const DATA_FIELD = "data:"
const EVENT_END = /\r?\n\r?\n/

export type BlockKind = "permission" | "question" | "auth"
/** What a session does, as the terminal around a TUI is told: `done` and
 * `error` are outcomes nobody looked at yet. */
export type PaneState = "idle" | "working" | "done" | "error" | { blocked: BlockKind | null }
export type Holder = "server" | "terminal"

export interface Subagent {
  id: string
  name: string
  started_at_ms: number
}

export type ProcessKind = "tui" | "headless" | "server"

/** The process of a linked node that holds a session. */
export interface HeldBy {
  node: NodeId
  instance: string
  kind: ProcessKind
  pid: number
}

/** One session as the server tells it. `holder` is null once the session
 * is open nowhere; `state` is null where its holder does not say. */
export interface SessionStatus {
  session: string
  /** The node that holds the session, the server's own when absent. */
  node?: NodeId
  state: PaneState | null
  subagents: Subagent[]
  /** The subagents still running that are not listed. */
  more: number
  holder: Holder | null
  /** The server closed the session, which has not stopped yet. */
  stopping?: boolean
  held_by?: HeldBy
  /** The link of the process that holds it ended; it may still run there. */
  offline?: boolean
  /** The server's own store saved the session, so its lists hold it. A
   * session is told open before its holder first saves it. Never set for a
   * remote node's session, which its node saves in its own store. */
  saved?: boolean
}

const nodePresenceSchema = z.object({
  node: nodeIdSchema,
  online: z.boolean(),
  revoked: z.boolean(),
  instances: z.array(instanceSchema),
})
/** Whether a node is linked, whether it was revoked, and each instance's policy. */
export type NodePresence = z.infer<typeof nodePresenceSchema>

export type StreamEvent =
  | { kind: typeof SNAPSHOT_EVENT; sessions: SessionStatus[] }
  | { kind: typeof STATUS_EVENT; status: SessionStatus }
  | { kind: typeof NODE_EVENT; presences: NodePresence[] }
  | { kind: typeof RENEW_EVENT }

/** The presences among `values` that have a node event's shape, as one
 * event, or none when no value has it. */
function presenceEvents(values: unknown[]): StreamEvent[] {
  const presences = values.flatMap((value) => {
    const presence = nodePresenceSchema.safeParse(value)
    return presence.success ? [presence.data] : []
  })
  return presences.length === 0 ? [] : [{ kind: NODE_EVENT, presences }]
}

/** Splits server-sent events off the front of `text`, and what is left of
 * an event still arriving. Comments, such as keep-alives, events of other
 * names, and node presences of another shape are skipped. A `node` and a
 * `nodes` event both tell presences. */
export function parseEvents(text: string): { events: StreamEvent[]; rest: string } {
  const blocks = text.split(EVENT_END)
  const rest = blocks.pop() ?? ""
  const events: StreamEvent[] = []
  for (const block of blocks) {
    let name = ""
    const data: string[] = []
    for (const line of block.split(/\r?\n/)) {
      if (line.startsWith(EVENT_FIELD)) {
        name = line.slice(EVENT_FIELD.length).trim()
      } else if (line.startsWith(DATA_FIELD)) {
        data.push(line.slice(DATA_FIELD.length).trimStart())
      }
    }
    if (data.length === 0) {
      continue
    }
    const value: unknown = JSON.parse(data.join("\n"))
    if (name === SNAPSHOT_EVENT) {
      events.push({ kind: SNAPSHOT_EVENT, sessions: value as SessionStatus[] })
    } else if (name === STATUS_EVENT) {
      events.push({ kind: STATUS_EVENT, status: value as SessionStatus })
    } else if (name === NODE_EVENT) {
      events.push(...presenceEvents([value]))
    } else if (name === NODES_EVENT && Array.isArray(value)) {
      events.push(...presenceEvents(value))
    } else if (name === RENEW_EVENT) {
      events.push({ kind: RENEW_EVENT })
    }
  }
  return { events, rest }
}

/** A stream refused before it opened, with the server's reason. */
export class StreamRefused extends Error {
  readonly status: number

  constructor(status: number, reason: string) {
    super(reason)
    this.status = status
  }
}

/** Reads `GET /api/events` as the signed-in browser until it ends or
 * `signal` aborts, handing on each event. EventSource cannot send the
 * device token, so the stream is read with fetch. */
export async function readEvents(
  fetch: Fetch,
  storage: TokenStorage,
  signal: AbortSignal,
  onEvent: (event: StreamEvent) => void
): Promise<void> {
  const token = storage.getItem(DEVICE_TOKEN)
  const response = await fetch(EVENTS_PATH, {
    headers: token ? { Authorization: `Bearer ${token}` } : {},
    signal,
  })
  if (!response.ok || response.body === null) {
    throw new StreamRefused(response.status, (await response.text()) || response.statusText)
  }
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader()
  let pending = ""
  for (;;) {
    const { done, value } = await reader.read()
    if (done) {
      return
    }
    const { events, rest } = parseEvents(pending + value)
    pending = rest
    events.forEach(onEvent)
  }
}
