import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import type { LinkedNode } from "@/nodes/api"
import { startRoots } from "@/nodes/routing"
import { checkouts, type Project } from "@/projects/api"
import { GENERAL } from "@/spaces/api"
import { pickedSpaces } from "@/spaces/scope"
import { everyProject, projectsOf, sessionNode, type AppState } from "@/store"

/** Where a session may start on a machine: its projects, and the roots it shares that none of them covers. */
export interface PlaceOptions {
  /** Undefined until the machine listed its projects. */
  projects: Project[] | undefined
  roots: string[]
}

/** What `projects`, listed by `machine` (the server's own when undefined), offers. */
export function placeOptions(machine: LinkedNode | undefined, projects: Project[] | null): PlaceOptions {
  return { projects: projects ?? undefined, roots: startRoots(machine).filter((root) => !projects?.some((project) => project.root === root)) }
}

/** Where a session starts: a directory on a machine. */
export interface SessionPlace {
  node: NodeId
  cwd: string
}

/** The checkout whose sessions changed last, among `projects`. */
export function latestCheckout(projects: Project[]): SessionPlace | null {
  let latest: { place: SessionPlace; at: number } | null = null
  for (const { group, project } of checkouts(projects)) {
    const tree = project.worktrees?.find((worktree) => worktree.root === group.root)
    const at = Math.max(0, ...(tree ?? project).sessions.map((session) => session.updated_at))
    if (latest === null || at > latest.at) latest = { place: { node: nodeOf(group), cwd: group.root }, at }
  }
  return latest?.place ?? null
}

/** Where a new session starts unless the user picks elsewhere: `place` when
 * it names a directory, else the picked sidebar row, else the focused chat's
 * directory, else the checkout whose sessions changed last. In a picked space
 * it is the latest checkout that this space may use, else the latest whose
 * home is a space in it, where its chats open. Else it is none, as a chat in
 * any other folder opens outside the picked space. */
export function defaultPlace(state: AppState, place?: Partial<SessionPlace>): SessionPlace | null {
  if (place?.cwd !== undefined) return { node: place.node ?? SELF_NODE, cwd: place.cwd }
  const node = place?.node
  if (state.group !== null && (node === undefined || node === nodeOf(state.group))) return { node: nodeOf(state.group), cwd: state.group.root }
  const { space } = state
  const inside = pickedSpaces(state)
  const projects = node === undefined ? everyProject(state) : projectsOf(state, node) ?? []
  if (space !== null && inside !== null) {
    return latestCheckout(projects.filter(({ spaces = [GENERAL] }) => spaces.includes(space))) ?? latestCheckout(projects.filter(({ spaces }) => inside.has(spaces?.[0] ?? GENERAL)))
  }
  const active = state.activeSessionId === null ? undefined : state.sessions[state.activeSessionId]
  if (active?.cwd && (node === undefined || node === sessionNode(state, state.activeSessionId))) return { node: sessionNode(state, state.activeSessionId), cwd: active.cwd }
  return latestCheckout(projects)
}
