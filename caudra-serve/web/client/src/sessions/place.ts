import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { instancePolicy } from "@/nodes/routing"
import { checkouts, type Project } from "@/projects/api"
import { everyProject, sessionNode, type AppState } from "@/store"

/** Where a session may start on a machine: its projects, and the roots it shares that none of them covers. */
export interface PlaceOptions {
  /** True while the machine runs several instances and none is chosen, which lists nothing. */
  needsInstance: boolean
  /** Undefined until the machine listed its projects. */
  projects: Project[] | undefined
  roots: string[]
}

/** What `listed`, the projects of `machine` (the server's own when
 * undefined), offers on `instance`. */
export function placeOptions(machine: LinkedNode | undefined, instance: string | undefined, listed: Project[] | null): PlaceOptions {
  const needsInstance = machine !== undefined && machine.instances.length > 1 && instance === undefined
  const projects = listed?.filter((project) => !needsInstance && (instance === undefined || project.instance === instance))
  const roots = (instancePolicy(machine, instance)?.roots ?? []).filter((root) => !projects?.some((project) => project.root === root))
  return { needsInstance, projects, roots }
}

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
