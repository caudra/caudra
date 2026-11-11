import { useSyncExternalStore } from "react"

export const SPLIT_KEY = "caudra-diff-split"
const UNIFIED = "unified"
const SPLIT = "split"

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
