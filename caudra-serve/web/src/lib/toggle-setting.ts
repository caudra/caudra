import { useSyncExternalStore } from "react"

type Stored = { on: string; off: string; fallback: boolean }

/** A switch this browser remembers under `key`, as the hook every reader follows at once. A
 * choice the browser refuses to store lasts until the page reloads. */
export function toggleSetting(key: string, { on, off, fallback }: Stored): () => [boolean, (next: boolean) => void] {
  const listeners = new Set<() => void>()
  let unsaved: boolean | null = null
  const subscribe = (listener: () => void) => {
    listeners.add(listener)
    return () => { listeners.delete(listener) }
  }
  const read = () => {
    if (unsaved !== null) return unsaved
    const stored = localStorage.getItem(key)
    return fallback ? stored !== off : stored === on
  }
  const set = (next: boolean) => {
    try {
      localStorage.setItem(key, next ? on : off)
      unsaved = null
    } catch {
      unsaved = next
    }
    for (const listener of listeners) listener()
  }
  return () => [useSyncExternalStore(subscribe, read, read), set]
}
