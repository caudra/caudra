import type { ModelCatalog } from "@/composer/catalog"
import type { ChatSession } from "@/chat/types"
import { LINK_END_TEXT } from "@/lib/link-end"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { instanceKey, sessionTarget } from "@/nodes/routing"
import type { SessionControls } from "@/store/controls"
import { NO_NODE_CHAT, type ChatConnection, type NodeChat } from "@/chat/machine/model"

type Sessions = { sessions: Record<string, ChatSession> }
type Chats = { chatConnection: ChatConnection; nodeChats: Record<string, NodeChat> }
type Features = { serverFeatures: string[]; nodeChats: Record<string, NodeChat> }

/** The node a shown session is on, the server's own for one not shown. */
export function sessionNode(state: Sessions, sessionId: string | null): NodeId {
  return nodeOf(sessionId === null ? null : state.sessions[sessionId])
}

/** The chat socket to `node`: the server's own, or a linked node's. */
export function chatConnectionOf(state: Chats, node: NodeId, instance?: string): ChatConnection {
  return node === SELF_NODE ? state.chatConnection : (state.nodeChats[instanceKey(node, instance)] ?? NO_NODE_CHAT).connection
}

/** Whether the chat socket of the node that holds `sessionId` is open. */
export function chatOpenFor(state: Chats & Sessions, sessionId: string): boolean {
  const { node, instance } = sessionTarget(state, sessionId)
  return chatConnectionOf(state, node, instance) === "open"
}

/** Whether `sessionId` takes prompts once its chat connects: it shows, or
 * loads, while its chat socket is not open. */
export function waitsForChat(state: Chats & Sessions, sessionId: string): boolean {
  const readiness = state.sessions[sessionId]?.readiness
  return (readiness === "loading" || readiness === "ready") && !chatOpenFor(state, sessionId)
}

/** What the node's ACP host says it supports. */
export function featuresOf(state: Features, node: NodeId, instance?: string): string[] {
  return node === SELF_NODE ? state.serverFeatures : (state.nodeChats[instanceKey(node, instance)] ?? NO_NODE_CHAT).features
}

/** What the session `target` names supports, the page having loaded it or not: the controls its
 * last load listed, or what the host of the node and instance it works on supports. */
export function targetFeatures(state: Features & { sessionControls: Record<string, SessionControls> }, target: { id: string; node: NodeId; instance?: string }): string[] {
  return state.sessionControls[target.id]?.features ?? featuresOf(state, target.node, target.instance)
}

/** What `sessionId` supports: the controls its last load listed, or what
 * the ACP host of its owning instance supports when the host lists none per session. */
export function sessionFeatures(
  state: Features & Sessions & { sessionControls: Record<string, SessionControls> },
  sessionId: string | null
): string[] {
  const own = sessionId === null ? null : (state.sessionControls[sessionId]?.features ?? null)
  if (own) return own
  const { node, instance } = sessionTarget(state, sessionId)
  return featuresOf(state, node, instance)
}

/** The models the node offers, once it told. */
export function modelsOf(state: { modelCatalog: ModelCatalog | null; nodeChats: Record<string, NodeChat> }, node: NodeId, instance?: string): ModelCatalog | null {
  return node === SELF_NODE ? state.modelCatalog : (state.nodeChats[instanceKey(node, instance)] ?? NO_NODE_CHAT).models
}

/** Why the node's link ended for good, in words, or null while it may come back. */
export function linkEndedText(state: Pick<Chats, "nodeChats">, node: NodeId, instance?: string): string | null {
  const ended = node === SELF_NODE ? null : (state.nodeChats[instanceKey(node, instance)]?.ended ?? null)
  return ended === null ? null : LINK_END_TEXT[ended]
}
