import { useShallow } from "zustand/react/shallow"

import { nodeOf, type NodeId } from "@/lib/node"
import { checkoutAt, placeOf, type Project } from "@/projects/api"
import { activity, type Activity } from "@/sessions/organization"
import { projectsOf, useApp } from "@/store"

/** What the sessions on `node` that a list showed and whose directory `holds` do together. */
function useActivityWhere(node: NodeId, holds: (cwd: string, projects: Project[]) => boolean): Activity {
  return useApp(
    useShallow((state) => {
      const projects = projectsOf(state, node) ?? []
      const ids = new Set([...Object.keys(state.statuses), ...Object.keys(state.unseenSessions)])
      return activity(
        state,
        [...ids].filter((id) => {
          const session = Object.hasOwn(state.known, id) ? state.known[id]! : null
          return session !== null && nodeOf(session) === node && holds(session.cwd, projects)
        })
      )
    })
  )
}

/** What the sessions placed at `place` itself do, among the sessions a list
 * showed. A main checkout leaves out the linked worktrees, which are places of their own. */
export function usePlaceActivity(place: { root: string; node?: NodeId }): Activity {
  return usePlacesActivity(nodeOf(place), [place.root])
}

/** What the sessions on `node` placed at any of `roots` do together, as
 * {@link usePlaceActivity} places them. */
export function usePlacesActivity(node: NodeId, roots: string[]): Activity {
  return useActivityWhere(node, (cwd, projects) => {
    const root = placeOf(cwd, projects)?.root
    return root !== undefined && roots.includes(root)
  })
}

/** What the sessions of `project` do, in each of its checkouts too, as its row lists them. */
export function useProjectActivity(project: Project): Activity {
  return useActivityWhere(nodeOf(project), (cwd, projects) => {
    const found = checkoutAt(cwd, projects)?.project
    return found?.id === project.id && found.instance === project.instance
  })
}
