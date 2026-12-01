import { useEffect, useState } from "react"
import { useShallow } from "zustand/react/shallow"

import { EMPTY_OVERVIEW, fetchOverview, mergeOverviews, type Located, type Overview, type OverviewScope } from "@/home/api"
import { signedIn } from "@/lib/api"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { groupProject, projectGroup, type SessionGroup } from "@/projects/api"
import { everyProject, machineReachable, useApp, type AppState } from "@/store"

/** A node to ask for its overview, and what of it. */
interface Asked extends Located {
  scope: OverviewScope
}

/** What the picked row covers on its node: its project, or one of its checkouts. */
function scopeOf(state: AppState, group: SessionGroup): Asked {
  const node = nodeOf(group)
  const located = group.instance === undefined ? { node } : { node, instance: group.instance }
  const project = groupProject(group, everyProject(state))
  if (project === undefined || projectGroup(project).sessions === group.sessions) {
    return { ...located, scope: project === undefined ? null : { project: project.id } }
  }
  const tree = project.worktrees?.find((worktree) => worktree.root === group.root)
  return { ...located, scope: tree === undefined ? { project: project.id } : { worktree: tree.id } }
}

/** The nodes to ask: the picked row's, else every reachable node and
 * instance that lists projects, the server's own always. */
function askedOf(state: AppState): Asked[] {
  if (state.group !== null) return [scopeOf(state, state.group)]
  const keyOf = (node: string, instance?: string) => `${node}/${instance ?? ""}`
  const seen = new Map<string, Asked>([[keyOf(SELF_NODE), { node: SELF_NODE, scope: null }]])
  for (const project of everyProject(state)) {
    const node = nodeOf(project)
    if (!machineReachable(state, node)) continue
    const key = keyOf(node, project.instance)
    if (!seen.has(key)) seen.set(key, project.instance === undefined ? { node, scope: null } : { node, instance: project.instance, scope: null })
  }
  return [...seen.values()]
}

/** The fewest commits an overview may ask for, as Home reads only its cards. */
const FEWEST_COMMITS = 1

/** The open board cards where the picked row says, while
 * `shown`, asked again when a board or a session list changes. Null until
 * the first answer. */
export function useOverview(shown: boolean, limit: number): { overview: Overview | null; error: string | null } {
  const asked = useApp(useShallow((state) => askedOf(state).map((row) => JSON.stringify(row))))
  const clock = useApp((state) => [...Object.values(state.boardClocks), ...Object.values(state.sessionClocks)].reduce((sum, value) => sum + value, 0))
  const [overview, setOverview] = useState<Overview | null>(null)
  const [error, setError] = useState<string | null>(null)
  const key = asked.join("\n")
  useEffect(() => {
    if (!shown) return
    let current = true
    const rows = asked.map((row) => JSON.parse(row) as Asked)
    void Promise.allSettled(rows.map(({ scope, ...where }) => fetchOverview(signedIn(fetch, localStorage), where, scope, limit, FEWEST_COMMITS))).then((results) => {
      if (!current) return
      const answered = results.flatMap((result) => (result.status === "fulfilled" ? [result.value] : []))
      const failed = results.find((result) => result.status === "rejected")
      setOverview(answered.length === 0 ? EMPTY_OVERVIEW : mergeOverviews(answered, limit))
      setError(failed === undefined ? null : failed.reason instanceof Error ? failed.reason.message : String(failed.reason))
    })
    return () => {
      current = false
    }
  }, [shown, key, clock, limit])
  return { overview, error }
}
