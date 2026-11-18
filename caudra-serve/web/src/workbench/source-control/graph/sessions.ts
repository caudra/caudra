import { nodeOf, type NodeId } from "@/lib/node"
import { within } from "@/lib/paths"
import type { Project, Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { ROLL_UP, sessionAttention, type Attention } from "@/sessions/organization"
import type { AppState } from "@/store"
import type { Ref } from "./format"

const DETACHED_HEAD = "HEAD"

/** A session at work in a checkout, and what it wants of the user. */
export type BranchSession = { session: ListedSession; pill: Attention }

/** The sessions at work in a repository's checkouts, by the branch each
 * checkout has, and those in the graph's own checkout while it is detached. */
export type BranchSessions = { branches: ReadonlyMap<string, readonly BranchSession[]>; detached: readonly BranchSession[] }

export const NO_BRANCH_SESSIONS: BranchSessions = { branches: new Map(), detached: [] }

/** What each session the page has a status for on `node` wants, leaving out those that want nothing. */
export function pillsOn(state: Pick<AppState, "statuses" | "sessions" | "unseenSessions" | "known">, node: NodeId): Record<string, Attention> {
  const pills: Record<string, Attention> = {}
  for (const id of new Set([...Object.keys(state.statuses), ...Object.keys(state.unseenSessions)])) {
    if (!Object.hasOwn(state.known, id) || nodeOf(state.known[id]) !== node) continue
    const pill = sessionAttention(state, id)
    if (pill !== null) pills[id] = pill
  }
  return pills
}

/** The sessions of `pills` in the checkouts of `worktree`'s repository, each
 * in the innermost one that holds its directory, the most pressing first. */
export function branchSessions(projects: readonly Project[], worktree: Pick<Worktree, "id" | "instance">, known: Readonly<Record<string, ListedSession>>, pills: Readonly<Record<string, Attention>>): BranchSessions {
  const trees = projects.find(project => project.instance === worktree.instance && project.worktrees?.some(tree => tree.id === worktree.id))?.worktrees
  if (!trees) return NO_BRANCH_SESSIONS
  const branches = new Map<string, BranchSession[]>()
  const detached: BranchSession[] = []
  for (const [id, pill] of Object.entries(pills)) {
    const session = known[id]
    if (!session) continue
    const tree = trees.filter(tree => within(tree.root, session.cwd)).reduce<Worktree | null>((inner, tree) => inner && inner.root.length >= tree.root.length ? inner : tree, null)
    if (!tree) continue
    const found = { session, pill }
    if (tree.branch !== null) branches.set(tree.branch, [...branches.get(tree.branch) ?? [], found])
    else if (tree.id === worktree.id) detached.push(found)
  }
  const pressing = (a: BranchSession, b: BranchSession) => ROLL_UP.indexOf(a.pill) - ROLL_UP.indexOf(b.pill)
  for (const found of branches.values()) found.sort(pressing)
  return { branches, detached: detached.sort(pressing) }
}

/** The sessions at work on a commit: in the checkouts of its branches, and in
 * the graph's own checkout when it is detached there. */
export function commitSessions(refs: readonly Ref[], sessions: BranchSessions): BranchSession[] {
  const found = refs.flatMap(ref => ref.kind === "head" && ref.name === DETACHED_HEAD ? sessions.detached
    : ref.kind === "head" || ref.kind === "branch" ? sessions.branches.get(ref.name) ?? [] : [])
  return found.filter((session, at) => found.findIndex(other => other.session.id === session.session.id) === at)
}
