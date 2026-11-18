import { Columns2Icon, Rows2Icon } from "lucide-react"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"

export const TOO_NARROW = "Too narrow for side by side"
const SPLIT = "split"
const UNIFIED = "unified"
/** Toolbar-sized options whose hit area still reaches 44px. */
const OPTION = "relative h-8 px-2.5 text-xs after:absolute after:inset-x-0 after:-inset-y-1.5"

/** Split or unified, marking the layout a diff shows: unified where the pane is too narrow for
 * split, which stays chosen for when it is wide enough again. */
export function DiffLayoutToggle({ split, fits, onSplit }: { split: boolean; fits: boolean; onSplit: (split: boolean) => void }) {
  return (
    <ToggleGroup
      type="single"
      role="radiogroup"
      aria-label="Diff layout"
      variant="outline"
      spacing={0}
      value={split && fits ? SPLIT : UNIFIED}
      onValueChange={(value) => { if (value) onSplit(value === SPLIT) }}
    >
      <ToggleGroupItem value={SPLIT} disabled={!fits} title={fits ? undefined : TOO_NARROW} className={`${OPTION} disabled:pointer-events-auto disabled:cursor-not-allowed`}>
        <Columns2Icon aria-hidden />Split
      </ToggleGroupItem>
      <ToggleGroupItem value={UNIFIED} className={OPTION}>
        <Rows2Icon aria-hidden />Unified
      </ToggleGroupItem>
    </ToggleGroup>
  )
}
