import type { StateCreator } from "zustand/vanilla"

import { Refused, signedIn } from "@/lib/api"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { scopedMemberships } from "@/spaces/names"
import { sessionSpace } from "@/spaces/scope"
import type { AppState } from "@/store"
import type { Fetch, TokenStorage } from "@/store/shell"

export const MESSAGING = "/api/messaging"
export const OWNER = "hub:owner"
const NO_CONTENT = 204
const UNAVAILABLE = 503

export type Participant = {
  node: string
  machine: string
  instance: string
  session: string
  name: string
  handle: string | null
  agent: string | null
  inbound: string
  /** The space the session works in as far as this page knows, left out for General. */
  space?: SpaceId
  /** Its topics and groups by `scopedName`. */
  topics: string[]
  groups: string[]
  broadcasts: boolean
  revision: string
  control: boolean
}

export type AgentDefinition = {
  cwd: string
  model: string | null
  profile: string | null
  mode: string
  inbound_policy: string
  permission_ceiling: string
  enabled: boolean
  wake: { max_concurrent: number; per_hour: number }
  budget: { daily_usd?: number; chain_usd?: number; max_hops: number; chain_turns?: number } | null
  /** Its topics and groups by `scopedName`. */
  topics?: string[]
  groups?: string[]
  broadcasts?: boolean
}

export type AgentView = {
  wake?: { wakeable: boolean; reason?: string }
  space?: SpaceId
  agent: { id: string; node: string; lifecycle: "active" | "paused" | "retired"; seen_ms: number }
  alias: { alias: string; requires_agent_id: boolean } | null
  revision: { revision: number; definition: AgentDefinition } | null
  conversation: { session: string; generation: number } | null
}

export type Topic = { name: string; description: string; archived: boolean; revision: number; count: number; latest_ms: number | null }
export type WorkGroup = {
  name: string
  patterns: string[]
  paused: boolean
  created_ms: number
  policy: { concurrency: number; max_attempts: number; max_backlog: number }
  counts: { pending: number; active: number; paused: number; completed: number; failed: number; cancelled: number }
}
export type Activity = {
  seq: number
  created_ms: number
  kind: string
  topic: string | null
  sender: string
  sender_session: string
  sender_handle: string | null
  statuses: string[]
  unread: boolean
  node: string | null
  node_label: string | null
  replies: number
  skipped: number
  root_seq: number | null
  parent_seq: number | null
}
export type ActivityPage = { items: Activity[]; next: number | null }
export type Trace = {
  message: Activity
  text: string
  deliveries: { recipient_session: string; recipient_node?: string | null; recipient_name: string | null; recipient_handle: string | null; status: string; reason: string | null; updated_ms: number }[]
  thread: Activity[]
  work: { name: string; group: string; state: string }[]
}
export type Machine = { node: string; machine: string; online: boolean; mail: boolean }
export type Snapshot = {
  participants: Participant[]
  topics: Topic[]
  agents: AgentView[]
  groups: WorkGroup[]
  machines: Machine[]
  activity: ActivityPage
  unread: number
  paused: boolean
}

export type Request = <T>(path: string, body?: unknown, method?: string) => Promise<T>
type Read = { data: Snapshot | null; error: string | null; updated: number; unavailable: boolean }
type RosterPage = { participants: Participant[]; next: string | null }
type Setup = { facts: { hub: { status?: { agents: { agent: string; wakeable: boolean; reason?: string }[] } } } }
export type MessagingState = {
  messaging: Read
  mailRequest: Request
  refreshMessaging: () => Promise<void>
  watchMessaging: (signal: AbortSignal) => Promise<void>
}

const initial: Read = { data: null, error: null, updated: 0, unavailable: false }

export function createMessagingSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], MessagingState> {
  return (set, get) => {
    const send = signedIn(fetch, storage)
    let generation = 0
    const mailRequest: Request = async (path, body, method) => {
      const response = await send(path, body === undefined ? { method } : {
        method: method ?? "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      })
      return response.status === NO_CONTENT ? undefined : response.json()
    }

    async function refreshMessaging() {
      const ticket = ++generation
      try {
        const [snapshot, registered, setup] = await Promise.all([
          mailRequest<Omit<Snapshot, "agents"> & RosterPage>(MESSAGING),
          mailRequest<AgentView[]>("/api/agents"),
          mailRequest<Setup>(`${MESSAGING}/status`),
        ])
        if (ticket !== generation) return
        const wake = new Map(setup.facts.hub.status?.agents.map(agent => [agent.agent, agent]))
        const agents = registered.map(entry => ({
          ...entry,
          wake: wake.get(entry.agent.id),
          revision: entry.revision && { ...entry.revision, definition: scopedMemberships(entry.revision.definition, entry.space ?? GENERAL) },
        }))
        let next = snapshot.next
        while (next) {
          const page = await mailRequest<RosterPage>(`${MESSAGING}/participants?after=${encodeURIComponent(next)}`)
          if (ticket !== generation) return
          snapshot.participants.push(...page.participants)
          next = page.next
        }
        const agentSpaces = new Map(agents.map(({ agent, space }) => [agent.id, space]))
        const participants = snapshot.participants.map(peer => {
          const space = agentSpaces.get(peer.agent ?? "") ?? sessionSpace(get(), get().known[peer.session] ?? { id: peer.session }) ?? GENERAL
          return space === GENERAL ? peer : { ...scopedMemberships(peer, space), space }
        })
        const topics = new Map(snapshot.topics.map(topic => [topic.name, topic]))
        const subscriptions = [...participants.map(peer => peer.topics), ...agents.map(agent => agent.revision?.definition.topics ?? [])]
        for (const patterns of subscriptions) {
          for (const name of patterns) {
            if (!name.includes("*") && !topics.has(name)) topics.set(name, { name, description: "", archived: false, revision: 0, count: 0, latest_ms: null })
          }
        }
        const data = { ...snapshot, participants, agents, topics: [...topics.values()] }
        set({ messaging: { data, updated: Date.now(), unavailable: false, error: null } })
      } catch (error) {
        if (ticket !== generation) return
        const unavailable = error instanceof Refused && error.status === UNAVAILABLE && error.message.includes("mail_unavailable")
        set({ messaging: unavailable ? { ...initial, unavailable } : { ...get().messaging, error: String(error) } })
      }
    }

    async function watchMessaging(signal: AbortSignal) {
      const events = await send(`${MESSAGING}/events`, { signal })
      if (!events.body) return
      const reader = events.body.pipeThrough(new TextDecoderStream()).getReader()
      let pending = ""
      while (!signal.aborted) {
        const { done, value } = await reader.read()
        if (done) return
        const frames = (pending + value).split(/\r?\n\r?\n/)
        pending = frames.pop() ?? ""
        if (frames.some(frame => /^data:/m.test(frame))) await refreshMessaging()
      }
    }
    return { messaging: initial, refreshMessaging, mailRequest, watchMessaging }
  }
}
