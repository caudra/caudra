import { z } from "zod"

import type { InstallProgress, Tab } from "@/browser/schema"
import type { TodoStatus } from "@/chat/todos/model"
import { nodeIdSchema, type NodeId } from "@/lib/node"
import { instanceSchema, nodeSpacesSchema } from "@/nodes/api"
import type { Project } from "@/projects/api"
import type { SpaceId } from "@/spaces/api"
import { DEVICE_TOKEN, type Fetch, type ServerInfo, type TokenStorage } from "@/store/shell"
import type { TerminalInfo } from "@/terminal/api"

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
/** The server's version and process, first on every stream. */
export const INFO_EVENT = "info"
/** A node's projects, as it lists them. */
export const PROJECTS_EVENT = "projects"
/** A node's session list may have changed: its clock moved. */
export const SESSIONS_EVENT = "sessions"
/** The terminals a node runs. */
export const TERMINALS_EVENT = "terminals"
/** Whether a project's browser runs, its pages, and how its install goes. */
export const BROWSER_EVENT = "browser"
/** A repository's board changed: its clock moved. */
export const BOARD_EVENT = "board"
/** A node's computers may have changed: its clock moved. */
export const COMPUTERS_EVENT = "computers"
/** The browsers signed in to the server changed: their clock moved. */
export const DEVICES_EVENT = "devices"
/** An app's state changed, it was published or rolled back to `revision`, or it was removed. */
export const APPS_EVENT = "apps_changed"
/** Where every app stands, once as a stream opens while the server runs apps. */
export const APPS_SNAPSHOT_EVENT = "apps"
/** The hub's inbox may have changed: its version moved. Told only by a hub that routes mail. */
export const INBOX_EVENT = "inbox"
/** The spaces or what they hold changed. Told only while spaces are in use, and once more as the last one goes. */
export const SPACES_EVENT = "spaces"
const EVENT_FIELD = "event:"
const DATA_FIELD = "data:"
const EVENT_END = /\r?\n\r?\n/

export type BlockKind = "permission" | "question" | "auth" | "plan" | "secret" | "provider"
/** What a session does, as the terminal around a TUI is told: `done` and
 * `error` are outcomes nobody looked at yet. */
export type PaneState = "idle" | "working" | "done" | "error" | { blocked: BlockKind | null }
export type Holder = "server" | "terminal"

export interface Subagent {
  id: string
  name: string
  started_at_ms: number
  /** Whether it runs in the background, absent where the holder does not say. */
  background?: boolean
}

export type ProcessKind = "tui" | "headless" | "server"

/** The process of a linked node that holds a session. */
export interface HeldBy {
  node: NodeId
  instance: string
  kind: ProcessKind
  pid: number
  /** The holder's tenure of the session, which rises when another process
   * behind the same instance takes it over, as another TUI of a node does. */
  tenure: number
}

/** One item of a session's todo list, its text cut to 80 characters. */
export interface LiveTodo {
  text: string
  status: TodoStatus
}

/** At most 48 consecutive items of a session's todo list around its focus,
 * and counts of the whole list. */
export interface TodoSummary {
  items: LiveTodo[]
  /** Where `items` start in the whole list. */
  first: number
  done: number
  total: number
  cancelled: number
  /** The item in progress, else the first pending one, in the whole list;
   * absent once nothing is left to do. */
  focus?: number
}

/** A shell command a session runs, by the tool call that started it, in
 * `subagent`'s conversation when set, and as background task `task` when set. */
export interface RunningShell {
  call_id: string
  subagent?: string
  task?: string
  /** When it started in epoch ms; 0 or absent where the holder does not say. */
  started_at_ms?: number
}

/** The provider that gives a conversation of a session no answers: the main
 * agent's, else the oldest stuck subagent's. */
export interface SessionStall {
  /** The provider as the user knows it, such as "Anthropic". */
  provider: string
  /** `spent` while no usable account has quota left, `failing` after a while of failed attempts. */
  cause: "spent" | "failing"
  /** When quota comes back in epoch ms, absent where the provider did not say. */
  until_ms?: number
  /** The stuck subagent, absent for the main agent. */
  subagent?: { id: string; name: string }
  /** How many more conversations of the session are stuck. */
  more: number
}

export type AgentMode = "build" | "plan"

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
  /** The shell commands still running, absent where the holder does not say. */
  shells?: number
  /** The newest of them, oldest first, absent where the holder does not say. */
  running_shells?: RunningShell[]
  /** The main agent's todo list, absent where it never wrote one or the
   * holder does not say, as a terminal or an older node. */
  todos?: TodoSummary
  /** Whether the main agent builds or plans, absent where the holder does
   * not say, as a terminal or an older node. */
  mode?: AgentMode
  /** Absent while no provider stalls the session, and where the holder does
   * not say, as a terminal or an older node. */
  stall?: SessionStall
  holder: Holder | null
  /** The server closed the session, which has not stopped yet. */
  stopping?: boolean
  held_by?: HeldBy
  /** The link of the process that holds it ended; it may still run there. */
  offline?: boolean
  /** The store of the session's node saved it, so the node's lists hold it.
   * A session is told open before its holder first saves it. */
  saved?: boolean
  /** The space it works in: General when absent, null while nobody decided it. */
  space?: SpaceId | null
}

const nodePresenceSchema = z.object({
  node: nodeIdSchema,
  online: z.boolean(),
  revoked: z.boolean(),
  /** The hub forgot the node, which a new invitation pairs again. */
  removed: z.boolean().optional(),
  instances: z.array(instanceSchema),
  /** Absent once the server holds nothing of the node, as after a revoke. */
  management: z.enum(["managing", "operational", "opted_out"]).optional(),
  /** A process of the node last tried to link speaking another link wire version. */
  incompatible: z.boolean().optional(),
  spaces: nodeSpacesSchema.optional(),
})
/** Whether a node is linked, whether it was revoked, each instance's policy, and whether it lets the server manage it. */
export type NodePresence = z.infer<typeof nodePresenceSchema>

/**
 * `state_clock` moves with every committed change to the app's state, `activity_clock` as its runs,
 * trigger occurrences, connections or pauses change, `health_clock` as its health or the reasons behind
 * it change. A removed app has none, and an older server sends no `activity_clock` or `health_clock`.
 */
const appChangeSchema = z.object({
  app: z.string(),
  revision: z.string().nullable(),
  state_clock: z.number().nullable(),
  activity_clock: z.number().nullish(),
  health_clock: z.number().nullish(),
})
export type AppChange = z.infer<typeof appChangeSchema>

export interface BrowserNews {
  node: NodeId
  project: string
  running: boolean
  /** The named profile the project uses, `null` while it uses its own. */
  profile: string | null
  tabs: Tab[]
  install: InstallProgress
}

export type StreamEvent =
  | { kind: typeof INFO_EVENT; info: ServerInfo }
  | { kind: typeof SNAPSHOT_EVENT; sessions: SessionStatus[] }
  | { kind: typeof STATUS_EVENT; status: SessionStatus }
  | { kind: typeof NODE_EVENT; presences: NodePresence[] }
  | { kind: typeof PROJECTS_EVENT; node: NodeId; tree: Project[] }
  | { kind: typeof SESSIONS_EVENT; node: NodeId; clock: number }
  | { kind: typeof TERMINALS_EVENT; node: NodeId; terminals: TerminalInfo[] }
  | { kind: typeof BROWSER_EVENT; browser: BrowserNews }
  | { kind: typeof BOARD_EVENT; node: NodeId; repository: string; clock: number }
  | { kind: typeof COMPUTERS_EVENT; node: NodeId; clock: number }
  | { kind: typeof DEVICES_EVENT; clock: number }
  | { kind: typeof APPS_EVENT; change: AppChange }
  | { kind: typeof APPS_SNAPSHOT_EVENT; apps: AppChange[] }
  | { kind: typeof INBOX_EVENT; version: number }
  | { kind: typeof SPACES_EVENT; revision: number }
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
    if (name === INFO_EVENT) {
      events.push({ kind: INFO_EVENT, info: value as ServerInfo })
    } else if (name === SNAPSHOT_EVENT) {
      events.push({ kind: SNAPSHOT_EVENT, sessions: value as SessionStatus[] })
    } else if (name === STATUS_EVENT) {
      events.push({ kind: STATUS_EVENT, status: value as SessionStatus })
    } else if (name === NODE_EVENT) {
      events.push(...presenceEvents([value]))
    } else if (name === NODES_EVENT && Array.isArray(value)) {
      events.push(...presenceEvents(value))
    } else if (name === PROJECTS_EVENT) {
      const { node, tree } = value as { node: NodeId; tree: Project[] }
      events.push({ kind: PROJECTS_EVENT, node, tree })
    } else if (name === SESSIONS_EVENT) {
      const { node, clock } = value as { node: NodeId; clock: number }
      events.push({ kind: SESSIONS_EVENT, node, clock })
    } else if (name === TERMINALS_EVENT) {
      const { node, terminals } = value as { node: NodeId; terminals: TerminalInfo[] }
      events.push({ kind: TERMINALS_EVENT, node, terminals })
    } else if (name === BROWSER_EVENT) {
      events.push({ kind: BROWSER_EVENT, browser: value as BrowserNews })
    } else if (name === BOARD_EVENT) {
      const { node, repository, clock } = value as { node: NodeId; repository: string; clock: number }
      events.push({ kind: BOARD_EVENT, node, repository, clock })
    } else if (name === COMPUTERS_EVENT) {
      const { node, clock } = value as { node: NodeId; clock: number }
      events.push({ kind: COMPUTERS_EVENT, node, clock })
    } else if (name === DEVICES_EVENT) {
      events.push({ kind: DEVICES_EVENT, clock: (value as { clock: number }).clock })
    } else if (name === APPS_EVENT) {
      const change = appChangeSchema.safeParse(value)
      if (change.success) events.push({ kind: APPS_EVENT, change: change.data })
    } else if (name === APPS_SNAPSHOT_EVENT) {
      const apps = z.array(appChangeSchema).safeParse(value)
      if (apps.success) events.push({ kind: APPS_SNAPSHOT_EVENT, apps: apps.data })
    } else if (name === INBOX_EVENT) {
      events.push({ kind: INBOX_EVENT, version: (value as { version: number }).version })
    } else if (name === SPACES_EVENT) {
      events.push({ kind: SPACES_EVENT, revision: (value as { revision: number }).revision })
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
 * `signal` aborts, handing on each event, and telling `onHeard` of every
 * chunk, keep-alive comments included. EventSource cannot send the device
 * token, so the stream is read with fetch. */
export async function readEvents(
  fetch: Fetch,
  storage: TokenStorage,
  signal: AbortSignal,
  onEvent: (event: StreamEvent) => void,
  onHeard: () => void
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
  signal.addEventListener("abort", () => void reader.cancel(signal.reason).catch(() => undefined), { once: true })
  let pending = ""
  for (;;) {
    const { done, value } = await reader.read()
    if (done) {
      signal.throwIfAborted()
      return
    }
    onHeard()
    const { events, rest } = parseEvents(pending + value)
    pending = rest
    events.forEach(onEvent)
  }
}
