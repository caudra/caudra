import type { SubagentState } from "@/acp/meta"
import type { Readiness } from "@/chat/types"

/** Why a child's composer takes no guidance. */
export type DockBlock = "loading" | "past" | SettledState | "stopping" | "reconnecting" | "needs-update" | "held" | "read-only"

type SettledState = Exclude<SubagentState, "working">

export interface DockFacts {
  /** The state of the child shown, or null while the page knows none. */
  state: SubagentState | null
  stopping: boolean
  /** The view shows an earlier run of the task, not its current one. */
  past: boolean
  /** The chat socket to the session's node is open. */
  open: boolean
  readiness: Readiness | undefined
  /** The server guides subagents. */
  guides: boolean
  /** This page may change the session. */
  writable: boolean
}

/** Why the composer under a child's conversation is disabled, or null while
 * it takes guidance. How the run ended comes first, then whether it is the
 * current run, then whether the page reaches the server, before which the
 * server's features are not known. */
export function dockBlock(facts: DockFacts): DockBlock | null {
  if (facts.state === null) return "loading"
  if (facts.state !== "working") return facts.state
  if (facts.past) return "past"
  if (facts.stopping) return "stopping"
  if (!facts.open || facts.readiness === "loading") return "reconnecting"
  if (!facts.guides) return "needs-update"
  if (facts.readiness === "held") return "held"
  if (facts.readiness !== "ready" || !facts.writable) return "read-only"
  return null
}
