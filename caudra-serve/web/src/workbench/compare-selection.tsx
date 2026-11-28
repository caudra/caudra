import { toast } from "sonner"
import { GitCompareArrowsIcon, HistoryIcon, MousePointerClickIcon } from "lucide-react"

import { activeTab, type WorktreeRef } from "@/center/model"
import { menuParts, type MenuKind } from "#web/components/ui/menu-parts"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"
import { branchComparison, compareItemLabel, compareRefusal, compareSide, NOTHING_SELECTED, tabCompareItem, type CompareItem } from "@/workbench/compare"
import type { GitRefs } from "@/workbench/schema"
import { useOpenInTab } from "./open"

/** The compare items as menus in sentence case name them. */
export const COMPARE_LABELS = { select: "Select for compare", withSelected: "Compare with selected", withRevision: "Compare with revision…", selected: "Compare selected" }
/** The compare items as menus in title case name them. */
export const COMPARE_TITLES = { select: "Select for Compare", withSelected: "Compare with Selected", withRevision: "Compare with Revision…", selected: "Compare Selected" }
/** The palette's compare actions. */
export const COMPARE_ACTIONS = { branches: "Compare branches…", withSelected: "Compare active file with selected", withRevision: "Compare active file with revision…" }
const MENU_NOTE = "max-w-52 text-xs font-normal text-muted-foreground"
const PAIR = " ↔ "

export type CompareLabels = typeof COMPARE_LABELS

/** Select for Compare on an item, and Compare with Selected, null with the `reason` it cannot. */
export type ComparePick = { select: () => void; compareWithSelected: (() => void) | null; reason: string | null }

/** Opens what `next` changed against `old`: two files in a diff tab, two
 * folders in a compare tab that reads them directly, as they stand. */
export function useOpenComparison() {
  const open = useOpenInTab()
  return (old: CompareItem, next: CompareItem) => {
    if (next.kind === "folder") open.compare(next.worktree, compareSide(old), compareSide(next), { direct: true })
    else open.diff(next.worktree, next.path, "compare", {
      keep: true, base: old.rev, revision: next.rev, ...old.path === next.path ? {} : { from: old.path },
      label: `${compareItemLabel(old)}${PAIR}${compareItemLabel(next)}`,
    })
  }
}

/** What Select for Compare and Compare with Selected do for `target`, the selected item being the old side. */
export function useCompareWith(target: CompareItem): ComparePick {
  const selected = useApp(state => state.compareSelection)
  const setSelection = useApp(state => state.setCompareSelection)
  const openComparison = useOpenComparison()
  const reason = compareRefusal(selected, target)
  return {
    select: () => setSelection(target),
    compareWithSelected: reason === null && selected !== null ? () => openComparison(selected, target) : null,
    reason,
  }
}

/** Opens Compare Branches in `worktree`, whose refs are `refs`. */
export function useCompareBranches() {
  const open = useOpenInTab()
  return (worktree: WorktreeRef, refs: GitRefs) => {
    const { base, head } = branchComparison(refs)
    open.compare(worktree, base, head)
  }
}

/** The palette's compare actions: Compare Branches in `worktree`, whose refs
 * `readRefs` reads, and for the active tab's file, Compare with Selected where
 * the selection allows it and Compare with Revision. */
export function useCompareActions(worktree: WorktreeRef | null, readRefs: () => Promise<GitRefs>): { id: string; label: string; run: () => void }[] {
  const tab = useApp(state => state.center.tabs[activeTab(state.center)])
  const selected = useApp(state => state.compareSelection)
  const askRevision = useApp(state => state.setComparingRevision)
  const openComparison = useOpenComparison()
  const compareBranches = useCompareBranches()
  const file = tab?.kind === "file" || tab?.kind === "diff" || tab?.kind === "merge" ? tabCompareItem(tab) : null
  return [
    ...worktree ? [{ id: "compare-branches", label: COMPARE_ACTIONS.branches, run: () => { readRefs().then(refs => compareBranches(worktree, refs), (error: unknown) => { toast.error(errorMessage(error)) }) } }] : [],
    ...file && selected && compareRefusal(selected, file) === null ? [{ id: "compare-with-selected", label: COMPARE_ACTIONS.withSelected, run: () => openComparison(selected, file) }] : [],
    ...file ? [{ id: "compare-with-revision", label: COMPARE_ACTIONS.withRevision, run: () => askRevision(file) }] : [],
  ]
}

type CompareItemsProps = { target: CompareItem; kind: MenuKind; labels?: CompareLabels; revision?: boolean }

/** Select for Compare, Compare with Selected and, with `revision`, Compare with Revision, as menu items. */
export function CompareItems({ target, kind, labels = COMPARE_LABELS, revision }: CompareItemsProps) {
  const { Item, Label: Note } = menuParts(kind)
  const { select, compareWithSelected, reason } = useCompareWith(target)
  const askRevision = useApp(state => state.setComparingRevision)
  const selected = reason !== NOTHING_SELECTED
  return <>
    <Item onSelect={select}><MousePointerClickIcon />{labels.select}</Item>
    {selected && <Item disabled={compareWithSelected === null} onSelect={() => compareWithSelected?.()}><GitCompareArrowsIcon />{labels.withSelected}</Item>}
    {revision && <Item onSelect={() => askRevision(target)}><HistoryIcon />{labels.withRevision}</Item>}
    {selected && reason && <Note inset className={MENU_NOTE}>{reason}</Note>}
  </>
}
