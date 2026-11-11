import { useEffect, useState, useSyncExternalStore, type RefObject } from "react"

export const SPLIT_KEY = "caudra-diff-split"
/** The storage key of the old side's share of a split diff, in percent. */
export const SIDES_KEY = "caudra-diff-sides"
export const EVEN_SHARE = 50
export const WHOLE = 100
const UNIFIED = "unified"
const SPLIT = "split"
/** Narrower than this, a diff shows unified even when split is chosen. */
const SPLIT_MIN_WIDTH = 720

const listeners = new Set<() => void>()
/** The choice browser storage refused, which this page keeps until it reloads. */
let unsaved: boolean | null = null

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

const split = () => unsaved ?? localStorage.getItem(SPLIT_KEY) !== UNIFIED

/** Whether diffs show both sides next to each other where the pane is wide enough, on unless
 * this browser chose unified, and its setter, which every diff follows at once. */
export function useSplitDiffs(): [boolean, (on: boolean) => void] {
  const on = useSyncExternalStore(subscribe, split)
  const setOn = (next: boolean) => {
    try {
      localStorage.setItem(SPLIT_KEY, next ? SPLIT : UNIFIED)
      unsaved = null
    } catch {
      unsaved = next
    }
    for (const listener of listeners) listener()
  }
  return [on, setOn]
}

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
