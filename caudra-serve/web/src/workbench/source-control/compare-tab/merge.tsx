import { ChevronDownIcon, GitMergeIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import type { Mergeability, MergeStrategy, ResolvedSide } from "@/workbench/schema"

export const MERGE = "Merge"
export const MERGE_OPTIONS = "More Merge Options"
export const SWITCH = "Switch"
export const UNCOMMITTED = "You have uncommitted changes. Commit or stash them first, because an abort may not restore them."
/** The strategies the menu offers, each by its name there. */
export const STRATEGIES = { no_fast_forward: "Create Merge Commit", fast_forward_only: "Fast-forward Only", squash: "Squash" } as const satisfies Partial<Record<MergeStrategy, string>>

type State = Mergeability["state"]
type Mergeable = Extract<State, "fast_forward" | "clean" | "conflicts">

/** What the compare offers to merge: one side into the checked-out other,
 * or else a switch to the base to merge into. */
export type MergePlan =
  | {
    kind: "merge"
    /** The checked-out side, and the name of its branch. */
    into: ResolvedSide & { branch: string }
    from: ResolvedSide
    /** How merging `from` into `into` goes. */
    state: Mergeable
    /** Whether it merges the base into the head, which reads as updating the head. */
    update: boolean
  }
  | { kind: "switch"; branch: string }
export type MergeInto = Extract<MergePlan, { kind: "merge" }>

function mergeable(state: State): state is Mergeable {
  return state === "fast_forward" || state === "clean" || state === "conflicts"
}

/** The branch `side` is, when it is the checked-out one: `current` itself, or `HEAD` while on it. */
export function checkedOut(side: ResolvedSide, current: string | null): string | null {
  return current !== null && (side.kind === "head" || (side.kind === "branch" && side.name === current)) ? current : null
}

/** How merging the base into the head goes, from how merging the head into the base does. */
function reversed(state: State): State {
  return state === "up_to_date" ? "fast_forward" : state === "fast_forward" ? "up_to_date" : state
}

/** What merging `head` into `base`, whose mergeability is `state`, offers with branch `current` checked out. */
export function mergePlan(current: string | null, base: ResolvedSide, head: ResolvedSide, state: State): MergePlan | null {
  const intoBase = checkedOut(base, current)
  if (intoBase !== null) return mergeable(state) ? { kind: "merge", into: { ...base, branch: intoBase }, from: head, state, update: false } : null
  const intoHead = checkedOut(head, current)
  const back = reversed(state)
  if (intoHead !== null) return mergeable(back) ? { kind: "merge", into: { ...head, branch: intoHead }, from: base, state: back, update: true } : null
  return mergeable(state) && base.kind === "branch" ? { kind: "switch", branch: base.name } : null
}

/** The strategy the primary button merges with: only a fast-forward where it can, else a merge commit. */
export function primaryStrategy(state: Mergeable): MergeStrategy {
  return state === "fast_forward" ? "fast_forward_only" : "no_fast_forward"
}

/** What the confirmation says merging `plan` with `strategy` does, warning of `uncommitted` changes that aborting a stopped merge may not bring back. */
export function mergeDialog({ into, from, state }: MergeInto, strategy: MergeStrategy, uncommitted: boolean) {
  const conflicts = state !== "conflicts" ? "" : ` Git stops on the conflicting files for you to resolve them in Merge Changes.${uncommitted ? ` ${UNCOMMITTED}` : ""}`
  const moves = `${into.branch} moves up to ${from.name}. No merge commit is made.`
  const commits = `Git creates a merge commit on ${into.branch} that brings in ${from.name}.${conflicts}`
  const description = strategy === "fast_forward_only" ? moves
    : strategy === "squash" ? `Git stages the changes of ${from.name} on ${into.branch} as one change and commits nothing. Review and commit them in Changes.${conflicts}`
    : commits
  return { title: `Merge ${from.name} into ${into.branch}?`, description, action: strategy === "squash" ? STRATEGIES.squash : MERGE }
}

type MergeActionsProps = {
  plan: MergePlan
  busy: boolean
  merge: (plan: MergeInto, strategy: MergeStrategy) => void
  switchTo: (branch: string) => void
}

/** Merge as a split button with a menu of strategies, or a switch to the branch to merge into. */
export function MergeActions({ plan, busy, merge, switchTo }: MergeActionsProps) {
  if (plan.kind === "switch") return <>
    <span className="text-muted-foreground">Check out {plan.branch} to merge</span>
    <Button variant="outline" size="xs" className="pointer-coarse:min-h-11" disabled={busy} onClick={() => switchTo(plan.branch)}>{SWITCH}</Button>
  </>
  const label = plan.update ? `Update ${plan.into.branch} from ${plan.from.name}` : MERGE
  return <span className="inline-flex shrink-0">
    <Button size="xs" className="rounded-r-none pointer-coarse:min-h-11" disabled={busy} onClick={() => merge(plan, primaryStrategy(plan.state))}><GitMergeIcon />{label}</Button>
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button size="icon-xs" className="rounded-l-none border-l border-l-primary-foreground/30 pointer-coarse:min-h-11" aria-label={MERGE_OPTIONS} disabled={busy}><ChevronDownIcon /></Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-48">
        <DropdownMenuItem onSelect={() => merge(plan, "no_fast_forward")}>{STRATEGIES.no_fast_forward}</DropdownMenuItem>
        <DropdownMenuItem disabled={plan.state !== "fast_forward"} onSelect={() => merge(plan, "fast_forward_only")}>{STRATEGIES.fast_forward_only}</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => merge(plan, "squash")}>{STRATEGIES.squash}</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  </span>
}
