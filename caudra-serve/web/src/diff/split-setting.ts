import { useEffect, useState, type RefObject } from "react"

import { toggleSetting } from "#web/lib/toggle-setting"

export const SPLIT_KEY = "caudra-diff-split"
/** The storage key of the old side's share of a split diff, in percent. */
export const SIDES_KEY = "caudra-diff-sides"
export const EVEN_SHARE = 50
export const WHOLE = 100
/** Narrower than this, a diff shows unified even when split is chosen. */
const SPLIT_MIN_WIDTH = 720

/** Whether diffs show both sides next to each other where the pane is wide enough, on unless
 * this browser chose unified, and its setter, which every diff follows at once. */
export const useSplitDiffs = toggleSetting(SPLIT_KEY, { on: "split", off: "unified", fallback: true })

/** Whether the element `ref` holds is wide enough for a diff's sides next to each other. */
export function useSplitFits(ref: RefObject<HTMLElement | null>) {
  const [fits, setFits] = useState(true)
  useEffect(() => {
    const element = ref.current
    if (!element) return
    const observer = new ResizeObserver(() => setFits(element.clientWidth === 0 || element.clientWidth >= SPLIT_MIN_WIDTH))
    observer.observe(element)
    return () => observer.disconnect()
  }, [ref])
  return fits
}

/** The old side's share of a split diff in percent, where the last one dragged its divider. */
export function sidesShare() {
  const share = Number(localStorage.getItem(SIDES_KEY))
  return share > 0 && share < WHOLE ? share : EVEN_SHARE
}

/** Keeps `share` for the split diffs opened next. */
export function keepSidesShare(share: number) {
  try {
    localStorage.setItem(SIDES_KEY, String(share))
  } catch {
    // Storage that is full or refused keeps the share it had.
  }
}
