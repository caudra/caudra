const SECOND_MS = 1000
const TENTH_MS = 100
const UNDER_A_TENTH = "<0.1s"
const MINUTE_S = 60
const HOUR_S = 3600
/** Below this a clock shows tenths of a second, so it ticks that often. */
const TENTHS_BELOW_S = 10
export const TICK_MS = 100

/** How long something took or has run: `<0.1s`, `3.2s`, `12s`, `1m 42s`, `1h 5m`. */
export function formatElapsed(ms: number): string {
  if (ms < TENTH_MS) return UNDER_A_TENTH
  const seconds = ms / SECOND_MS
  if (seconds < TENTHS_BELOW_S) return `${(Math.floor(seconds * 10) / 10).toFixed(1)}s`
  const whole = Math.floor(seconds)
  if (whole < MINUTE_S) return `${whole}s`
  if (whole < HOUR_S) return `${Math.floor(whole / MINUTE_S)}m ${whole % MINUTE_S}s`
  return `${Math.floor(whole / HOUR_S)}h ${Math.floor((whole % HOUR_S) / MINUTE_S)}m`
}

/** What a row says of a time: nothing below a second, which its details still say. */
export function rowElapsed(ms: number, format: (ms: number) => string = formatElapsed): string | null {
  return ms < SECOND_MS ? null : format(ms)
}

/** What a clock needs of the page, so a test can stand in for it. */
export interface ClockEnv {
  now: () => number
  /** Runs `tick` every `ms` until the stop it returns runs. */
  every: (tick: () => void, ms: number) => () => void
  hidden: () => boolean
  onVisibility: (changed: () => void) => void
}

export interface Clock {
  /** Keeps `element` showing how long it is since `since`, as `format` says it, until the stop it returns runs. */
  watch: (element: { textContent: string | null }, since: number, format?: (ms: number) => string) => () => void
}

/** One timer for every running clock on the page. It writes each element's
 * text itself, so a tick commits nothing in React, and it stops while the
 * page is hidden or nothing is watched. */
export function createClock(env: ClockEnv): Clock {
  const watched = new Map<{ textContent: string | null }, { since: number; format: (ms: number) => string; shown: string }>()
  let stop: (() => void) | null = null

  function tick() {
    const now = env.now()
    for (const [element, entry] of watched) {
      const text = entry.format(now - entry.since)
      if (text === entry.shown) continue
      element.textContent = text
      entry.shown = text
    }
  }

  function sync() {
    const wanted = watched.size > 0 && !env.hidden()
    if (wanted && stop === null) {
      tick()
      stop = env.every(tick, TICK_MS)
    } else if (!wanted && stop !== null) {
      stop()
      stop = null
    }
  }

  env.onVisibility(sync)
  return {
    watch(element, since, format = formatElapsed) {
      const shown = format(env.now() - since)
      element.textContent = shown
      watched.set(element, { since, format, shown })
      sync()
      return () => {
        watched.delete(element)
        sync()
      }
    },
  }
}
