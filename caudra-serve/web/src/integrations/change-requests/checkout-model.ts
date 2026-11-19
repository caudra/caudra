import { nodeOf } from "@/lib/node"
import type { Project, Worktree } from "@/projects/api"
import { sameHost } from "@/integrations/connection"
import type { CheckoutSource, RequestRef } from "@/integrations/schema"

const MAX_SLUG = 80

export function sameWorktree(left: Worktree | null, right: Worktree | null): boolean {
  return left !== null && right !== null && left.id === right.id && nodeOf(left) === nodeOf(right) && left.instance === right.instance
}

export function checkoutRemote(tree: Worktree, request: Pick<RequestRef, "host" | "repo">, remoteNames: string[]): string | null {
  if (tree.remotes === undefined) return remoteNames.length === 1 ? remoteNames[0]! : null
  return tree.remotes.find(remote => sameHost(remote.host, request.host) && remote.path === request.repo)?.name ?? null
}

export function checkoutPlan(source: CheckoutSource, number: number, remote: string) {
  const slug = source.head_ref.replace(/[^A-Za-z0-9-]+/g, "-").replace(/^-+|-+$/g, "").slice(0, MAX_SLUG).replace(/-+$/g, "") || "change"
  const branch = source.same_repository ? source.head_ref : `pr/${number}-${slug}`
  const upstream = source.same_repository ? `${remote}/${branch}` : undefined
  return { branch, upstream, base: upstream ?? branch, refspec: source.same_repository ? `refs/heads/${branch}:refs/remotes/${remote}/${branch}` : `${source.fetch_ref}:refs/heads/${branch}` }
}

export function checkoutTarget(projects: Project[], request: Pick<RequestRef, "host" | "repo">, current: Worktree | null) {
  const sameTree = (tree: Worktree) => sameWorktree(tree, current)
  const matches = projects.flatMap(project => {
    const trees = project.worktrees?.filter(tree => (tree.remotes ?? (tree.remote ? [tree.remote] : [])).some(remote => sameHost(remote.host, request.host) && remote.path === request.repo)) ?? []
    const tree = trees.find(sameTree) ?? trees[0]
    return tree ? [{ project, tree }] : []
  })
  return matches.find(({ project }) => project.worktrees?.some(sameTree)) ?? matches[0] ?? null
}
