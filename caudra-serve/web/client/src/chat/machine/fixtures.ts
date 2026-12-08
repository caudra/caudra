import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { Ask } from "@/chat/types"
import { emptySession, itemsOf } from "@/chat/reducer"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode, NodeInstance } from "@/nodes/api"
import { sessionOn, targetKey } from "@/nodes/routing"
import type { SessionStatus } from "@/events/stream"
import type { NodeListing } from "@/store/nodes"
import { steps, story, type Step } from "@/test/story"
import type { Effect } from "@/chat/machine/effects"
import type { Msg } from "@/chat/machine/messages"
import { initialModel, initialWorld, type ChatModel, type World } from "@/chat/machine/model"
import { update } from "@/chat/machine/update"

export type ChatStep = Step<ChatModel, Msg, World, Effect>

export const { message, model, world, effects } = steps<ChatModel, Msg, World, Effect>()

export const LINKED = testNodeId("linked")
export const INSTANCE = "i-linked"
export const SECOND_INSTANCE = "i-second"
export const FIRST_TENURE = 1
export const NEXT_TENURE = 2
export const SELF = SELF_NODE
export const SESSION = "s1"
export const SECOND_SESSION = "s2"
export const LINKED_KEY = targetKey(sessionOn(LINKED, SESSION))
export const SECOND_KEY = targetKey(sessionOn(LINKED, SECOND_SESSION))
export const DIR = "/proj"
export const ASKED = "ask-1"
export const ALLOW = { optionId: "allow", name: "Allow", kind: "allow_once" as const }
export const ALLOWED = { outcome: { outcome: "selected" as const, optionId: ALLOW.optionId } }
export const CANCELLED = { outcome: { outcome: "cancelled" as const } }
export const DROPPED_CLOSE = 1006
export const SAID = "earlier prompt"
export const REPLIED = "earlier reply"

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

/** A status that names the TUI on `node` holding `session` in `tenure`. */
export function heldBy(session: string, node: NodeId, instance: string, tenure = FIRST_TENURE): SessionStatus {
  return {
    session,
    node,
    state: "idle",
    subagents: [],
    more: 0,
    holder: "terminal",
    held_by: { node, instance, kind: "tui", pid: 1, tenure },
  } as SessionStatus
}

export function shownSession(id: string, node: NodeId = SELF, cwd: string | null = DIR) {
  return emptySession(id, cwd, node)
}

type Permission = Extract<Ask, { kind: "permission" }>

export function permissionWith(change: Partial<Permission>): Ask {
  return { ...(permission() as Permission), ...change }
}

export const REJECTS = [
  { optionId: "reject_once", name: "Reject once", kind: "reject_once" as const },
  { optionId: "reject_always", name: "Reject always", kind: "reject_always" as const },
]

export function permission(requestId: string = ASKED): Ask {
  return { kind: "permission", requestId, toolCall: { toolCallId: "edit", title: "Edit the build" }, options: [ALLOW], replaced: false }
}

/** Answers the pending open of the socket to `key` as opened. */
export function opens(key: string, features: string[] = []): ChatStep {
  return effects.resolve("OpenSocket", ({ channel }) => ({ type: "SocketOpened", key, channel, features, models: null }), { key })
}

/** Answers the pending load of `sessionId` with its replay done. */
export function loads(sessionId: string, meta: unknown = undefined, modesMeta: unknown = undefined): ChatStep {
  return effects.resolve("Load", ({ restoration }) => ({ type: "LoadAnswered", restoration, configOptions: [], meta, modesMeta }), { sessionId })
}

/** Answers the pending ask where `sessionId` works with where the page has it. */
export function staysPut(sessionId: string): ChatStep {
  return effects.resolve("AskDirectory", ({ restoration }) => ({ type: "DirectoryAnswered", restoration, cwd: null }), { sessionId })
}

/** The side effects a load that shows asks of other slices. */
export const LOAD_SIDE_EFFECTS = ["ReceiveSessionMeta", "RefreshQueue", "RefreshProjects", "DiscardReview"] as const

/** Opens `sessionId`, the first on the server's own node, and loads it to ready. */
export function selfReady(sessionId: string = SESSION, cwd: string = DIR): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: sessionId, cwd, title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId }),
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

/** Opens `sessionId` on the server's own socket, already open, and loads it to ready. */
export function alsoReady(sessionId: string, cwd: string = DIR): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: sessionId, cwd, title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId }),
    loads(sessionId),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      if (current.sessions[sessionId]?.readiness !== "ready") throw new Error(`${sessionId} did not load`)
    }),
  ]
}

export function chunk(sessionUpdate: "user_message_chunk" | "agent_message_chunk", text: string): SessionUpdate {
  return { sessionUpdate, content: { type: "text", text } }
}

/** What the instance at `key` says about `sessionId` unasked, over its current socket. */
export function says(sessionId: string, update: SessionUpdate, key: string = SELF): ChatStep {
  return (run) => message({ type: "ReceivedUpdate", key, channel: run.model.links[key]!.channel!, sessionId, update })(run)
}

/** The transcript a load of `sessionId` replays, held until the load is answered. */
export function replays(sessionId: string = SESSION, turns: [string, string][] = [[SAID, REPLIED]], key: string = SELF): ChatStep[] {
  return [
    ...turns.flatMap(([said, replied]) => [says(sessionId, chunk("user_message_chunk", said), key), says(sessionId, chunk("agent_message_chunk", replied), key)]),
    effects.ignore("Held"),
  ]
}

/** What `sessionId` shows: each message as its role and text, anything else as its type. */
export function transcript(current: ChatModel, sessionId: string = SESSION): (string | [string, string])[] {
  return itemsOf(current.sessions[sessionId]!).map((item) => (item.type === "message" ? [item.role, item.text] : item.type))
}

/** Closes the current socket to `key` with `code`. */
export function drops(key: string = SELF, code: number = DROPPED_CLOSE): ChatStep {
  return (run) => message({ type: "SocketClosed", key, channel: run.model.links[key]!.channel!, code })(run)
}

/** Drops the socket to `key`, waits out the reconnect, and opens the next. */
export function reconnects(key: string = SELF): ChatStep[] {
  return [
    drops(key),
    effects.ignore("AbortDirectories"),
    effects.resolve("StartTimer", ({ then }) => then, { id: `retry:${key}` }),
    opens(key),
    effects.ignore("SetServerFeatures"),
  ]
}

/** Opens `sessionId` on the linked node over its own socket, and loads it to ready. */
export function linkedReady(sessionId: string = SESSION): ChatStep[] {
  const key = targetKey(sessionOn(LINKED, sessionId))
  return [
    message({ type: "OpenedSession", listed: { id: sessionId, cwd: DIR, title: null, node: LINKED }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId }),
    opens(key),
    staysPut(sessionId),
    loads(sessionId),
    effects.ignore(...LOAD_SIDE_EFFECTS),
    model((current) => {
      if (current.sessions[sessionId]?.readiness !== "ready") throw new Error(`${sessionId} did not load`)
    }),
  ]
}
