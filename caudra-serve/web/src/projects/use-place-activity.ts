import { useShallow } from "zustand/react/shallow"

import { nodeOf, type NodeId } from "@/lib/node"
import { placeOf } from "@/projects/api"
import { activity, type Activity } from "@/sessions/organization"
import { projectsOf, useApp } from "@/store"

/** What the sessions placed at `place` itself do, among the sessions a list
 * showed. A project's place leaves out its worktrees, which are places of their own. */
export function usePlaceActivity(place: { root: string; node?: NodeId }): Activity {
  return useApp(
    useShallow((state) => {
      const node = nodeOf(place)
      const projects = projectsOf(state, node) ?? []
      const ids = new Set([...Object.keys(state.statuses), ...Object.keys(state.unseenSessions)])
      return activity(
        state,
        [...ids].filter((id) => {
          const session = Object.hasOwn(state.known, id) ? state.known[id]! : null
          return session !== null && nodeOf(session) === node && placeOf(session.cwd, projects)?.root === place.root
        })
      )
    })
  )
}
