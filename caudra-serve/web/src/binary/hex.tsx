import { useMemo, useState } from "react"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { HexView } from "#web/hex/hex-view"
import type { HexSource } from "#web/hex/source"
import { PANE, SIDES, type BinarySideName, type BinarySource } from "./source"

export const JUMP_TO_DIFFERENCE = "Jump to first difference"
export const NO_BYTES = "This side has no bytes to show."
const SIDE_NAMES: Record<BinarySideName, string> = { old: "Before", new: "After" }
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"

/** One side of a binary diff in the hex viewer, with a switch between the sides and a jump to
 * where they first differ. */
export function BinaryHex({ source }: { source: BinarySource }) {
  const present = SIDES.filter(side => source.side(side))
  const [chosen, setChosen] = useState<BinarySideName>(present.at(-1) ?? "new")
  const side = present.includes(chosen) ? chosen : present[0]
  const [jumpTo, setJumpTo] = useState<{ offset: number; nonce: number } | undefined>()
  const size = side ? source.side(side)?.size ?? null : null
  const hex = useMemo<HexSource | null>(() => side && source.read && size !== null
    ? { size, read: (offset, length, signal) => source.read!(side, offset, length, signal) }
    : null, [source, side, size])
  const difference = source.firstDifference
  return <div className={PANE}>
    <div className="flex flex-wrap items-center gap-2 border-b p-2">
      {present.length > 1 && <ToggleGroup type="single" role="radiogroup" aria-label="Side" variant="outline" size="sm" spacing={0} value={side}
        onValueChange={value => { if (value) setChosen(value as BinarySideName) }}>
        {present.map(name => <ToggleGroupItem key={name} value={name} className={OPTION}>{SIDE_NAMES[name]}</ToggleGroupItem>)}
      </ToggleGroup>}
      {difference !== null && difference !== undefined && <button type="button" className={`rounded border ${OPTION}`}
        onClick={() => setJumpTo(previous => ({ offset: difference, nonce: (previous?.nonce ?? 0) + 1 }))}>{JUMP_TO_DIFFERENCE}</button>}
    </div>
    {hex ? <HexView key={side} source={hex} jumpTo={jumpTo} label={`${SIDE_NAMES[side!]}: ${source.path}`} className="min-h-0 flex-1" />
      : <p className="px-3 py-6 text-center text-xs text-muted-foreground">{NO_BYTES}</p>}
  </div>
}
