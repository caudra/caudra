import type { Ask } from "@/chat/types"
import { emptySession } from "@/chat/reducer"
import { nodeIdSchema, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode, NodeInstance } from "@/nodes/api"
import { instanceKey } from "@/nodes/routing"
import type { SessionStatus } from "@/status/stream"
import type { NodeListing } from "@/store/nodes"
import { steps, story, type Step } from "@/test/story"
import type { Effect } from "@/chat/machine/effects"
import type { Msg } from "@/chat/machine/messages"
import { initialModel, initialWorld, type ChatModel, type World } from "@/chat/machine/model"
import { update } from "@/chat/machine/update"

export type ChatStep = Step<ChatModel, Msg, World, Effect>

export const { message, model, world, effects } = steps<ChatModel, Msg, World, Effect>()

export const LINKED = nodeIdSchema.parse("L".repeat(43))
export const INSTANCE = "i-linked"
export const SECOND_INSTANCE = "i-second"
export const LINKED_KEY = instanceKey(LINKED, INSTANCE)
export const SECOND_KEY = instanceKey(LINKED, SECOND_INSTANCE)
export const SELF = SELF_NODE
export const SESSION = "s1"
export const SECOND_SESSION = "s2"
export const DIR = "/proj"
export const ASKED = "ask-1"
export const ALLOW = { optionId: "allow", name: "Allow", kind: "allow_once" as const }
export const ALLOWED = { outcome: { outcome: "selected" as const, optionId: ALLOW.optionId } }
export const CANCELLED = { outcome: { outcome: "cancelled" as const } }
export const DROPPED_CLOSE = 1006

/** Runs a story of the chat's update. */
export function chatStory(given: { model: ChatModel; world: World }, ...told: ChatStep[]): ChatModel {
  return story({ update, worldChanged: { type: "WorldChanged" } }, given, ...told)
}

export function given(model: Partial<ChatModel> = {}, world: Partial<World> = {}): { model: ChatModel; world: World } {
  return { model: { ...initialModel(), ...model }, world: { ...initialWorld(), ...world } }
}

export function instanceRow(instance: string, change: Partial<NodeInstance> = {}): NodeInstance {
  return {
    instance,
    process_kind: "headless",
    pid: 1,
    app_version: "0.2.0",
    linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: true, max_permission_mode: "ask", services: [], roots: [DIR] },
    ...change,
  }
}

export function linkedNode(instances: NodeInstance[] = [instanceRow(INSTANCE)], change: Partial<LinkedNode> = {}): LinkedNode {
  return {
    id: LINKED,
    label: "Linked machine",
    kind: "remote",
    online: true,
    instances,
    sessions: { total: 1, offline: 0 },
    scopes: [],
    created_at: null,
    last_seen: null,
    revoked_at: null,
    ...change,
  }
}

export function listing(...nodes: LinkedNode[]): NodeListing {
  return { kind: "listed", nodes }
}

/** A status that names the TUI on `node` holding `session`. */
export function heldBy(session: string, node: NodeId, instance: string): SessionStatus {
  return {
    session,
    node,
    state: "idle",
    subagents: [],
    more: 0,
    holder: "terminal",
    held_by: { node, instance, kind: "tui", pid: 1 },
  } as SessionStatus
}

export function shownSession(id: string, node: NodeId = SELF, instance?: string, cwd: string | null = DIR) {
  return { ...emptySession(id, cwd, node), ...(instance === undefined ? {} : { instance }) }
}

export function permission(requestId: string = ASKED): Ask {
  return { kind: "permission", requestId, toolCall: { toolCallId: "edit", title: "Edit the build" }, options: [ALLOW], replaced: false }
}

/** Answers the pending open of the socket to `key` as opened. */
export function opens(key: string, features: string[] = []): ChatStep {
  return effects.resolve("OpenSocket", ({ channel }) => ({ type: "SocketOpened", key, channel, features, models: null }), { key })
}

/** Answers the pending load of `sessionId` with its replay done. */
export function loads(sessionId: string, meta: unknown = undefined): ChatStep {
  return effects.resolve("Load", ({ restoration }) => ({ type: "LoadAnswered", restoration, configOptions: [], meta }), { sessionId })
}

/** Answers the pending ask where `sessionId` works with where the page has it. */
export function staysPut(sessionId: string): ChatStep {
  return effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: null }), { sessionId })
}

/** The side effects a load that shows asks of other slices. */
export const LOAD_SIDE_EFFECTS = ["ReceiveSessionMeta", "RefreshQueue", "RefreshProjects", "ScheduleFlush"] as const

/** Opens `sessionId`, the first on the server's own node, and loads it to ready. */
export function selfReady(sessionId: string = SESSION): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: sessionId, cwd: DIR, title: null } }),
    effects.expect("WriteRoute", { sessionId }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(sessionId),
    loads(sessionId),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      if (current.sessions[sessionId]?.readiness !== "ready") throw new Error(`${sessionId} did not load`)
    }),
  ]
}

/** Opens `sessionId`, the first on the linked instance at `instance`, and loads it to ready. */
export function linkedReady(sessionId: string = SESSION, instance: string = INSTANCE): ChatStep[] {
  const key = instanceKey(LINKED, instance)
  return [
    message({ type: "OpenedSession", listed: { id: sessionId, cwd: DIR, title: null, node: LINKED, instance } }),
    effects.expect("WriteRoute", { sessionId }),
    opens(key),
    staysPut(sessionId),
    loads(sessionId),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      if (current.sessions[sessionId]?.readiness !== "ready") throw new Error(`${sessionId} did not load`)
    }),
  ]
}
