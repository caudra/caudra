import type { ModelCatalog } from "@/composer/catalog"
import type { ChatSession } from "@/chat/types"
import { LINK_END_TEXT } from "@/lib/link-end"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { sessionOn, sessionTarget, targetKey, type SocketTarget } from "@/nodes/routing"
import type { SessionControls } from "@/store/controls"
import { NO_NODE_CHAT, type ChatConnection, type ChatView, type NodeChat } from "@/chat/machine/model"

export const SESSION_REFUSED = "This machine refused the session. Check that the session is shared and its folder is within the node's link limits."

type Sessions = { sessions: Record<string, ChatSession> }
type Chats = { chatConnection: ChatConnection; nodeChats: Record<string, NodeChat> }
type Features = { serverFeatures: string[]; nodeChats: Record<string, NodeChat> }

/** The node a shown session is on, the server's own for one not shown. */
export function sessionNode(state: Sessions, sessionId: string | null): NodeId {
  return nodeOf(sessionId === null ? null : state.sessions[sessionId])
}

/** The chat socket to `target`: the server's own, or one to a linked node. */
export function chatConnectionOf(state: Chats, target: SocketTarget): ChatConnection {
  return target.node === SELF_NODE ? state.chatConnection : (state.nodeChats[targetKey(target)] ?? NO_NODE_CHAT).connection
}

/** Whether the chat socket `sessionId` goes over is open. */
export function chatOpenFor(state: Chats & Sessions, sessionId: string): boolean {
  return chatConnectionOf(state, sessionTarget(state, sessionId)) === "open"
}

/** Whether `sessionId` takes prompts once its chat connects: it shows, or
 * loads, while its chat socket is not open. */
export function waitsForChat(state: Chats & Sessions, sessionId: string): boolean {
  const readiness = state.sessions[sessionId]?.readiness
  return (readiness === "loading" || readiness === "ready") && !chatOpenFor(state, sessionId)
}

/** The request of the oldest start that waits for an answer about its folder. */
export function askingStart({ starts }: Pick<ChatView, "starts">): string | undefined {
  return Object.keys(starts).find((request) => starts[request]!.question !== undefined)
}

/** What the ACP host behind `target` says it supports. */
export function featuresOf(state: Features, target: SocketTarget): string[] {
  return target.node === SELF_NODE ? state.serverFeatures : (state.nodeChats[targetKey(target)] ?? NO_NODE_CHAT).features
}

/** What the session `target` names supports, the page having loaded it or not: the controls its
 * last load listed, or what the host behind its socket supports. */
export function targetFeatures(state: Features & { sessionControls: Record<string, SessionControls> }, target: { id: string; node: NodeId }): string[] {
  return state.sessionControls[target.id]?.features ?? featuresOf(state, sessionOn(target.node, target.id))
}

/** What `sessionId` supports: the controls its last load listed, or what
 * the ACP host it goes to supports when the host lists none per session. */
export function sessionFeatures(
  state: Features & Sessions & { sessionControls: Record<string, SessionControls> },
  sessionId: string | null
): string[] {
  const own = sessionId === null ? null : (state.sessionControls[sessionId]?.features ?? null)
  return own ?? featuresOf(state, sessionTarget(state, sessionId))
}

/** The models the ACP host behind `target` offers, once it told, else
 * those its node's own socket offers. */
export function modelsOf(state: { modelCatalog: ModelCatalog | null; nodeChats: Record<string, NodeChat> }, target: SocketTarget): ModelCatalog | null {
  if (target.node === SELF_NODE) return state.modelCatalog
  return state.nodeChats[targetKey(target)]?.models ?? state.nodeChats[target.node]?.models ?? null
}

/** Why the link behind `target` ended for good, in words, or null while it may come back. */
export function linkEndedText(state: Pick<Chats, "nodeChats">, target: SocketTarget): string | null {
  const ended = target.node === SELF_NODE ? null : (state.nodeChats[targetKey(target)]?.ended ?? null)
  if (ended === "refused" && target.session !== undefined) return SESSION_REFUSED
  return ended === null ? null : LINK_END_TEXT[ended]
}
