import { nodeOf, type NodeId } from "@/lib/node"
import { sessionNode, type AppState } from "@/store"

export function newTerminalDirectory(state: AppState): string | null {
  const active = state.activeSessionId === null ? null : state.sessions[state.activeSessionId]
  return state.group?.root ?? active?.cwd ?? null
}

/** The node {@link newTerminalDirectory} is on. */
export function newTerminalNode(state: AppState): NodeId {
  return state.group === null ? sessionNode(state, state.activeSessionId) : nodeOf(state.group)
}
