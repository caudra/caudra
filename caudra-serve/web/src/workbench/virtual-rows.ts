import { useCallback, type RefObject } from "react"
import { useVirtualizer, type VirtualItem, type Virtualizer } from "@tanstack/react-virtual"

export type VirtualRows = { virtualizer: Virtualizer<HTMLDivElement, Element>; shown: VirtualItem[]; height: number }

/** The rows in sight of a list of fixed-height rows named by `keys`, which
 * starts `margin` pixels into the scrolled content. The
 * virtualizer answers from state it keeps to itself, which the compiler
 * cannot see change, so its answers are read here, outside the compiled
 * view, and handed on as plain values. */
export function useVirtualRows(scroll: RefObject<HTMLDivElement | null>, keys: readonly string[], size: number, overscan: number, margin = 0): VirtualRows {
  const getItemKey = useCallback((index: number) => keys[index]!, [keys])
  const virtualizer = useVirtualizer({ count: keys.length, getScrollElement: () => scroll.current, estimateSize: () => size, overscan, scrollMargin: margin, getItemKey })
  return { virtualizer, shown: virtualizer.getVirtualItems(), height: virtualizer.getTotalSize() }
}
