import type { OpenTarget } from "@/chat/machine/messages"
import { within } from "@/lib/paths"
import type { Project, Worktree } from "@/projects/api"

/** What a worktree's maker chip says before the session's title. */
export const MADE_BY = "Made by"

/** A linked worktree and the ones sessions working in it added. */
export interface WorktreeNode {
  worktree: Worktree
  /** How many linked worktrees it sits under. */
  depth: number
  children: WorktreeNode[]
}

/** The checkout of `project` that holds `cwd` innermost. */
function holder(project: Project, cwd: string): Worktree | undefined {
  let found: Worktree | undefined
  for (const worktree of project.worktrees ?? []) {
    if (within(worktree.root, cwd) && worktree.root.length >= (found?.root.length ?? 0)) found = worktree
  }
  return found
}

/** The linked worktrees of `project`, each under the linked worktree where
 * the session that added it worked then, in listing order. One added from the main
 * checkout, from elsewhere, or by nobody known sits at the top, and so does
 * the first one listed of any that would sit under each other. */
export function worktreeForest(project: Project): WorktreeNode[] {
  const linked = project.worktrees?.filter((worktree) => !worktree.main) ?? []
  const parents = new Map<string, string>()
  for (const worktree of linked) {
    const parent = worktree.origin ? holder(project, worktree.origin.added_in) : undefined
    if (parent !== undefined && !parent.main && parent.id !== worktree.id) parents.set(worktree.id, parent.id)
  }
  for (const worktree of linked) {
    const seen = new Set([worktree.id])
    let at = parents.get(worktree.id)
    while (at !== undefined && !seen.has(at)) {
      seen.add(at)
      at = parents.get(at)
    }
    if (at === worktree.id) parents.delete(worktree.id)
  }
  const under = new Map<string | undefined, Worktree[]>()
  for (const worktree of linked) {
    const parent = parents.get(worktree.id)
    under.set(parent, [...(under.get(parent) ?? []), worktree])
  }
  const grow = (worktree: Worktree, depth: number): WorktreeNode => ({
    worktree,
    depth,
    children: (under.get(worktree.id) ?? []).map((child) => grow(child, depth + 1)),
  })
  return (under.get(undefined) ?? []).map((worktree) => grow(worktree, 0))
}

/** The session that added `worktree`, as a chat tab opens it on the worktree's machine. */
export function makerOf(worktree: Worktree): OpenTarget | undefined {
  const { origin } = worktree
  if (!origin) return undefined
  return { id: origin.session, title: origin.title, cwd: origin.cwd, ...(worktree.node ? { node: worktree.node, instance: worktree.instance } : {}) }
}

/** Every checkout of `project`, the main one first, then each linked
 * worktree followed by the ones under it. */
export function worktreeOutline(project: Project): Pick<WorktreeNode, "worktree" | "depth">[] {
  const main = (project.worktrees ?? []).filter((worktree) => worktree.main).map((worktree) => ({ worktree, depth: 0 }))
  const outline = ({ worktree, depth, children }: WorktreeNode): Pick<WorktreeNode, "worktree" | "depth">[] => [{ worktree, depth }, ...children.flatMap(outline)]
  return [...main, ...worktreeForest(project).flatMap(outline)]
}

/** `node` and every worktree under it, parents first. */
export function subtree(node: WorktreeNode): Worktree[] {
  return [node.worktree, ...node.children.flatMap(subtree)]
}
