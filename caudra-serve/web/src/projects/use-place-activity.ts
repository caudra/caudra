import { useShallow } from "zustand/react/shallow"

import { nodeOf, type NodeId } from "@/lib/node"
import { checkoutAt, type Project } from "@/projects/api"
import { activity, type Activity } from "@/sessions/organization"
import { projectsOf, useApp, type AppState } from "@/store"

interface Placements extends Pick<AppState, "known" | "statuses" | "unseenSessions"> {
  node: NodeId
  byProject: Map<string, string[]>
  byRoot: Map<string, string[]>
}

const placements = new WeakMap<Project[], Placements>()
const NONE: Activity = { pill: null, count: 0, subagents: 0, shells: 0 }

function add(groups: Map<string, string[]>, key: string, id: string) {
  const ids = groups.get(key)
  if (ids) ids.push(id)
  else groups.set(key, [id])
}

function sessionsAt(state: AppState, node: NodeId): Placements | undefined {
  const projects = projectsOf(state, node)
  if (!projects?.length) return
  const { known, statuses, unseenSessions } = state
  const cached = placements.get(projects)
  if (cached?.node === node && cached.known === known && cached.statuses === statuses && cached.unseenSessions === unseenSessions) return cached
  const byProject = new Map<string, string[]>()
  const byRoot = new Map<string, string[]>()
  for (const id of new Set([...Object.keys(statuses), ...Object.keys(unseenSessions)])) {
    if (!Object.hasOwn(known, id)) continue
    const session = known[id]!
    if (nodeOf(session) !== node) continue
    const place = checkoutAt(session.cwd, projects)
    if (!place) continue
    add(byProject, place.project.id, id)
    add(byRoot, place.worktree?.root ?? place.project.root, id)
  }
  const next = { node, known, statuses, unseenSessions, byProject, byRoot }
  placements.set(projects, next)
  return next
}

/** What the sessions placed at `place` itself do, among the sessions a list
 * showed. A main checkout leaves out the linked worktrees, which are places of their own. */
export function usePlaceActivity(place: { root: string; node?: NodeId }): Activity {
  return usePlacesActivity(nodeOf(place), [place.root])
}

/** What the sessions on `node` placed at any of `roots` do together, as
 * {@link usePlaceActivity} places them. */
export function usePlacesActivity(node: NodeId, roots: string[]): Activity {
  return useApp(useShallow((state) => {
    const groups = sessionsAt(state, node)?.byRoot
    if (!groups) return NONE
    const ids = roots.length === 1 ? groups.get(roots[0]!) : [...new Set(roots)].flatMap(root => groups.get(root) ?? [])
    return ids?.length ? activity(state, ids) : NONE
  }))
}

/** What the sessions of `project` do, in each of its checkouts too, as its row lists them. */
export function useProjectActivity(project: Project): Activity {
  return useApp(useShallow((state) => {
    const ids = sessionsAt(state, nodeOf(project))?.byProject.get(project.id)
    return ids ? activity(state, ids) : NONE
  }))
}
