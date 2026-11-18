import type { GitGraph, GitRefs } from "@/workbench/schema"
import { NO_GRAPH_REQUESTS, type GraphRequest, type GraphRequests } from "./requests"
import { NO_BRANCH_SESSIONS, type BranchSessions } from "./sessions"

export type Ref = GitGraph["commits"][number]["refs"][number]

const MINUTE = 60
const UNITS: [Intl.RelativeTimeFormatUnit, number][] = [
  ["year", 365 * 24 * 3600],
  ["month", 30 * 24 * 3600],
  ["week", 7 * 24 * 3600],
  ["day", 24 * 3600],
  ["hour", 3600],
  ["minute", MINUTE],
]
const relative = new Intl.RelativeTimeFormat("en", { numeric: "auto" })

/** How long before `now` the Unix time `seconds` was, such as "3 days ago". */
export function relativeTime(seconds: number, now = Date.now()): string {
  const elapsed = Math.round(now / 1000) - seconds
  const [unit, size] = UNITS.find(([, size]) => Math.abs(elapsed) >= size) ?? ["second", 1]
  return relative.format(-Math.trunc(elapsed / size), unit)
}

/** When the repository last fetched, such as "Fetched 5 minutes ago". */
export function fetchedText(seconds: number, now = Date.now()): string {
  return `Fetched ${Math.round(now / 1000) - seconds < MINUTE ? "just now" : relativeTime(seconds, now)}`
}

/** Mirrors `MAX_DIVERGENCE` in `caudra-files/src/scm/repo.rs`: a count past it stopped there. */
export const MAX_DIVERGENCE = 1000
const DETACHED_HEAD = "HEAD"

export type BranchState = GitRefs["branch_states"]["branches"][number]
export type BaseState = NonNullable<BranchState["base"]>

/** What the labels of a commit's refs read from the repository's refs, the
 * change requests of its remotes, and the sessions at work in its checkouts. */
export type RefStates = { current: string | null; defaultBranch: string | null; branches: ReadonlyMap<string, BranchState>; requests: GraphRequests; sessions: BranchSessions }

export const NO_REF_STATES: RefStates = { current: null, defaultBranch: null, branches: new Map(), requests: NO_GRAPH_REQUESTS, sessions: NO_BRANCH_SESSIONS }

export function refStates(refs: Pick<GitRefs, "current" | "branch_states"> | null, requests = NO_GRAPH_REQUESTS, sessions = NO_BRANCH_SESSIONS): RefStates {
  if (!refs) return { ...NO_REF_STATES, requests, sessions }
  const { default: defaultBranch, branches } = refs.branch_states
  return { current: refs.current, defaultBranch: defaultBranch?.name ?? null, branches: new Map(branches.map(state => [state.name, state])), requests, sessions }
}

/** One badge: a ref, the upstream on the same commit that it stands for
 * too, how the branch stands against its upstream and the default branch,
 * and the merged change request that took its commits in by squash or rebase. */
export type Label = { ref: Ref; twin: Ref | null; upstream: BranchState["upstream"]; base: BaseState | null; mergedBy: GraphRequest | null }

/** The badges of a commit's refs, the checked-out branch first, then the
 * branch it tracks, then branches, remote branches and tags. A branch and
 * its upstream on the same commit share one badge, and a detached `HEAD`
 * gets none of its own. A branch the default branch lacks commits of reads
 * as merged all the same when `merged`, a merged request, had the same head. */
export function refLabels(refs: readonly Ref[], states: RefStates, merged?: GraphRequest): Label[] {
  const named = refs.filter(ref => ref.kind !== "head" || ref.name !== DETACHED_HEAD)
  const remotes = new Map(named.filter(ref => ref.kind === "remote").map(ref => [ref.name, ref]))
  const twinOf = (ref: Ref) => {
    const upstream = ref.kind === "remote" || ref.kind === "tag" ? undefined : states.branches.get(ref.name)?.upstream?.name
    return upstream === undefined ? null : remotes.get(upstream) ?? null
  }
  const twins = new Set(named.flatMap(ref => twinOf(ref)?.name ?? []))
  const tracked = states.current === null ? undefined : states.branches.get(states.current)?.upstream?.name
  const rank = ({ ref }: Label) => ref.kind === "head" ? 0 : ref.name === tracked ? 1 : ref.kind === "branch" ? 2 : ref.kind === "remote" ? 3 : 4
  return named
    .filter(ref => ref.kind !== "remote" || !twins.has(ref.name))
    .map(ref => {
      const state = ref.kind === "tag" ? undefined : states.branches.get(ref.name)
      const base = state?.base ?? null
      return { ref, twin: twinOf(ref), upstream: state?.upstream ?? null, base, mergedBy: base?.state === "unmerged" ? merged ?? null : null }
    })
    .sort((a, b) => rank(a) - rank(b))
}

/** Mirrors `split_remote_branch` in `caudra-files/src/scm/repo.rs`: a
 * remote branch's name, such as `origin/topic`, split into the longest of
 * `remotes` it starts with and the branch on that remote. */
export function splitRemoteBranch(name: string, remotes: readonly string[]): [string, string] | null {
  const remote = remotes
    .filter(remote => name.length > remote.length + 1 && name.startsWith(`${remote}/`))
    .reduce<string | null>((longest, remote) => longest && longest.length >= remote.length ? longest : remote, null)
  return remote === null ? null : [remote, name.slice(remote.length + 1)]
}

/** A count of commits, which says where it stopped. */
export function commitCount(count: number): string {
  return count > MAX_DIVERGENCE ? `${MAX_DIVERGENCE}+` : String(count)
}

/** How a branch stands against the default branch, in words. */
export function baseText(base: BaseState, defaultBranch: string): string {
  switch (base.state) {
    case "merged": return `Merged into ${defaultBranch}`
    case "unmerged": return `${commitCount(base.ahead)} ahead of ${defaultBranch}`
    case "orphaned": return `No common history with ${defaultBranch}`
  }
}

/** A change request as its service writes it, such as "#123". */
export function requestName({ repo, request }: GraphRequest): string {
  return `${repo.sigil}${request.number}`
}

/** A change request's tooltip: its title, whether it is a draft, and its repository. */
export function requestTitle({ repo, request }: GraphRequest): string {
  return [request.title, ...request.draft ? ["Draft"] : [], `${repo.host}/${repo.repo}`].join("\n")
}

/** Whether a label's branch has every commit in the default branch, or a merged request took them in. */
export const isMerged = ({ base, mergedBy }: Label) => base?.state === "merged" || mergedBy !== null

/** A label's tooltip: its refs, then how it stands against its upstream and the default branch. */
export function labelTitle({ ref, twin, upstream, base, mergedBy }: Label, defaultBranch: string | null): string {
  const lines = [twin ? `${ref.name} and ${twin.name}` : ref.name]
  if (upstream && (upstream.ahead || upstream.behind)) lines.push(`${commitCount(upstream.ahead)} ahead of, ${commitCount(upstream.behind)} behind ${upstream.name}`)
  if (mergedBy) lines.push(`Merged by ${requestName(mergedBy)}`)
  else if (base && defaultBranch) lines.push(baseText(base, defaultBranch))
  return lines.join("\n")
}
