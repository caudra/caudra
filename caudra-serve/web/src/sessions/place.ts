import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { checkouts, type Project } from "@/projects/api"
import { everyProject, sessionNode, type AppState } from "@/store"

/** Where a session starts: a directory on a machine, on one of its instances when it runs several. */
export interface SessionPlace {
  node: NodeId
  instance?: string
  cwd: string
}

function withInstance(node: NodeId, cwd: string, instance: string | undefined): SessionPlace {
  return instance === undefined ? { node, cwd } : { node, instance, cwd }
}

/** The checkout whose sessions changed last, among `projects`. */
export function latestCheckout(projects: Project[]): SessionPlace | null {
  let latest: { place: SessionPlace; at: number } | null = null
  for (const { group, project } of checkouts(projects)) {
    const tree = project.worktrees?.find((worktree) => worktree.root === group.root)
    const at = Math.max(0, ...(tree ?? project).sessions.map((session) => session.updated_at))
    if (latest === null || at > latest.at) latest = { place: withInstance(nodeOf(group), group.root, group.instance), at }
  }
  return latest?.place ?? null
}

/** Where a new session starts unless the user picks elsewhere: `place` when
 * it names a directory, else the picked sidebar row, else the focused chat's
 * directory, else the checkout whose sessions changed last. */
export function defaultPlace(state: AppState, place?: Partial<SessionPlace>): SessionPlace | null {
  if (place?.cwd !== undefined) return withInstance(place.node ?? SELF_NODE, place.cwd, place.instance)
  if (state.group !== null) return withInstance(nodeOf(state.group), state.group.root, state.group.instance)
  const active = state.activeSessionId === null ? undefined : state.sessions[state.activeSessionId]
  if (active?.cwd) return withInstance(sessionNode(state, state.activeSessionId), active.cwd, active.instance)
  return latestCheckout(everyProject(state))
}
