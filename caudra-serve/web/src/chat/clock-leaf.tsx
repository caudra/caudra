import { useLayoutEffect, useRef } from "react"

import { createClock, rowElapsed, type Clock as ClockApi } from "@/chat/clock"

let shared: ClockApi | null = null

/** The page's one clock. */
function pageClock(): ClockApi {
  shared ??= createClock({
    now: () => Date.now(),
    every: (tick, ms) => {
      const timer = setInterval(tick, ms)
      return () => clearInterval(timer)
    },
    hidden: () => document.hidden,
    onVisibility: (changed) => document.addEventListener("visibilitychange", changed),
  })
  return shared
}

/** How long it is since `since`, as `format` says it after `prefix`, kept current by the page's
 * clock without rendering again. Empty for the first second. */
export function Clock({ since, format, prefix = "", className }: { since: number; format?: (ms: number) => string; prefix?: string; className?: string }) {
  const element = useRef<HTMLTimeElement>(null)
  useLayoutEffect(() => pageClock().watch(element.current!, since, (ms) => {
    const elapsed = rowElapsed(ms, format)
    return elapsed === null ? "" : `${prefix}${elapsed}`
  }), [since, format, prefix])
  return <time ref={element} className={className} data-testid="clock" />
}
