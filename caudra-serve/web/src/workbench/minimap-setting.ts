import { useSyncExternalStore } from "react"

export const MINIMAP_KEY = "caudra-editor-minimap"
const OFF = "off"
const ON = "on"

const listeners = new Set<() => void>()
/** The choice browser storage refused, which this page keeps until it reloads. */
let unsaved: boolean | null = null

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

const shown = () => unsaved ?? localStorage.getItem(MINIMAP_KEY) !== OFF

/** Whether editors show their minimap, on unless this browser turned it off, and its setter,
 * which every editor follows at once. */
export function useMinimap(): [boolean, (on: boolean) => void] {
  const on = useSyncExternalStore(subscribe, shown)
  const setOn = (next: boolean) => {
    try {
      localStorage.setItem(MINIMAP_KEY, next ? ON : OFF)
      unsaved = null
    } catch {
      unsaved = next
    }
    for (const listener of listeners) listener()
  }
  return [on, setOn]
}
