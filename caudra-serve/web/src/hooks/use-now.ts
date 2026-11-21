import { useSyncExternalStore } from "react"

const MINUTE_MS = 60_000
const listeners = new Set<() => void>()
let now = Date.now()
let ticking: ReturnType<typeof setInterval> | undefined

function tick() {
  now = Date.now()
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void) {
  if (listeners.size === 0) {
    now = Date.now()
    ticking = setInterval(tick, MINUTE_MS)
  }
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
    if (listeners.size === 0) clearInterval(ticking)
  }
}

const read = () => now

/** The time, read again each minute by one clock every caller shares. */
export function useNow(): number {
  return useSyncExternalStore(subscribe, read, read)
}

/** What `view` makes of the time, read again each minute, so a caller draws again only when that changes. */
export function useClock<T>(view: (now: number) => T): T {
  const viewed = () => view(now)
  return useSyncExternalStore(subscribe, viewed, viewed)
}
