import type { workbenchClient } from "@/workbench/client"
import type { GitGraph, GitRefs } from "@/workbench/schema"
import { nodeOf, type NodeId } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { ChatSession } from "@/chat/types"

const HISTORY_PAGE = 200
const MAX_HISTORY_PAGES = 10
type Commit = GitGraph["commits"][number]

export function composeSession(tree: Worktree | null, active: string | null, sessions: Record<string, ChatSession>, known: Record<string, ListedSession>): ListedSession | null {
  if (!tree) return null
  const matches = (session: { cwd: string | null; node?: NodeId; instance?: string }) => session.cwd === tree.root && nodeOf(session) === nodeOf(tree) && session.instance === tree.instance
  const open = Object.values(sessions).filter(session => matches(session) && session.readiness === "ready")
  const chosen = open.find(session => session.id === active) ?? open[0]
  if (chosen) return { id: chosen.id, cwd: tree.root, title: chosen.title, name: chosen.title ?? chosen.id, node: chosen.node, instance: chosen.instance }
  const listed = tree.sessions.map(session => ({ id: session.id, cwd: session.cwd, title: session.title, name: session.title, updatedAt: new Date(session.updated_at * 1000).toISOString(), node: tree.node, instance: tree.instance }))
  return [...listed, ...Object.values(known).filter(matches)].sort((a, b) => (b.updatedAt ?? "").localeCompare(a.updatedAt ?? ""))[0] ?? null
}

export function replacementNeeded(current: { title: string; body: string }, original: { title: string; body: string }) {
  return current.title !== original.title || current.body !== original.body
}

export function commitPrefill(branch: string, commits: Pick<Commit, "summary" | "body">[]) {
  if (commits.length === 1) return { title: commits[0]!.summary, body: commits[0]!.body ?? "" }
  if (!commits.length) return { title: "", body: "" }
  const words = branch.replace(/[-_/]+/g, " ").trim()
  return { title: words.charAt(0).toUpperCase() + words.slice(1), body: commits.map(commit => `- ${commit.summary}`).join("\n") }
}

export function needsPush(refs: GitRefs) {
  return !refs.upstream?.tip || refs.upstream.ahead > 0
}

export function baseRevision(refs: GitRefs | null, base: string) {
  const remote = refs ? pushRemote(refs) : undefined
  const tracked = `${remote}/${base}`
  return refs?.remotes.some(ref => ref.name === tracked) ? tracked : base
}

export function pushRemote(refs: GitRefs) {
  return refs.remote_names.filter(name => refs.upstream?.name.startsWith(`${name}/`)).sort((a, b) => b.length - a.length)[0]
    ?? (refs.remote_names.includes("origin") ? "origin" : refs.remote_names.length === 1 ? refs.remote_names[0] : undefined)
}

/** Walk the head until every parent reaches known base history. Reading both histories in
 * topological pages lets a short branch stop early without fetching the whole repository. */
export async function branchPrefill(client: Pick<ReturnType<typeof workbenchClient>, "graph">, head: string, base: string) {
  const commits: Commit[] = []
  const ancestors = new Set<string>()
  let headOffset: number | null = 0
  let baseOffset: number | null = 0
  for (let page = 0; page < MAX_HISTORY_PAGES; page++) {
    const [headPage, basePage]: [GitGraph | null, GitGraph | null] = await Promise.all([
      headOffset === null ? null : client.graph({ source: "ref", ref: head, offset: headOffset, limit: HISTORY_PAGE }),
      baseOffset === null ? null : client.graph({ source: "ref", ref: base, offset: baseOffset, limit: HISTORY_PAGE }),
    ])
    if (headPage) { commits.push(...headPage.commits); headOffset = headPage.next }
    if (basePage) { for (const commit of basePage.commits) ancestors.add(commit.id); baseOffset = basePage.next }
    const byId = new Map(commits.map(commit => [commit.id, commit]))
    const exclusive = new Set<string>()
    const pending = commits[0] ? [commits[0].id] : []
    let complete = true
    while (pending.length) {
      const id = pending.pop()!
      if (ancestors.has(id) || exclusive.has(id)) continue
      const commit = byId.get(id)
      if (!commit) { complete = false; continue }
      exclusive.add(id)
      if (!commit.parents.length && baseOffset !== null) complete = false
      pending.push(...commit.parents)
    }
    if (complete) return commitPrefill(head, commits.filter(commit => exclusive.has(commit.id)).reverse())
    if (headOffset === null && baseOffset === null) break
  }
  return { title: "", body: "" }
}
