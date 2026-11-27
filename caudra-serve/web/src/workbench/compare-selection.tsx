import { GitCompareArrowsIcon, HistoryIcon, MousePointerClickIcon } from "lucide-react"

import { menuParts, type MenuKind } from "#web/components/ui/menu-parts"
import { useApp } from "@/store"
import { compareItemLabel, compareRefusal, compareSide, NOTHING_SELECTED, type CompareItem } from "@/workbench/compare"
import { useOpenInTab } from "./open"

/** The compare items as menus in sentence case name them. */
export const COMPARE_LABELS = { select: "Select for compare", withSelected: "Compare with selected", withRevision: "Compare with revision…", selected: "Compare selected" }
/** The compare items as menus in title case name them. */
export const COMPARE_TITLES = { select: "Select for Compare", withSelected: "Compare with Selected", withRevision: "Compare with Revision…", selected: "Compare Selected" }
const MENU_NOTE = "max-w-52 text-xs font-normal text-muted-foreground"
const PAIR = " ↔ "

export type CompareLabels = typeof COMPARE_LABELS

/** Select for Compare on an item, and Compare with Selected, null with the `reason` it cannot. */
export type ComparePick = { select: () => void; compareWithSelected: (() => void) | null; reason: string | null }

/** Opens what `next` changed against `old`: two files in a diff tab, two folders in a compare tab. */
export function useOpenComparison() {
  const open = useOpenInTab()
  return (old: CompareItem, next: CompareItem) => {
    if (next.kind === "folder") open.compare(next.worktree, compareSide(old), compareSide(next))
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
