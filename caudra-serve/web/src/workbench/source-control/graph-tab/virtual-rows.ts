import type { RefObject } from "react"
import { useVirtualizer, type VirtualItem, type Virtualizer } from "@tanstack/react-virtual"

import { ROW_HEIGHT } from "../graph/lanes"
import { OVERSCAN } from "../graph/use-graph"

export type CommitRows = { virtualizer: Virtualizer<HTMLDivElement, Element>; shown: VirtualItem[]; height: number }

/** The rows of the commit table in sight. The virtualizer answers from state
 * it keeps to itself, which the compiler cannot see change, so its answers
 * are read here, outside the compiled tab, and handed on as plain values. */
export function useCommitRows(scroll: RefObject<HTMLDivElement | null>, keys: readonly string[]): CommitRows {
  const virtualizer = useVirtualizer({ count: keys.length, getScrollElement: () => scroll.current, estimateSize: () => ROW_HEIGHT, overscan: OVERSCAN, getItemKey: index => keys[index]! })
  return { virtualizer, shown: virtualizer.getVirtualItems(), height: virtualizer.getTotalSize() }
}
