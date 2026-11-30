import { useLayoutEffect, useRef } from "react"

import { createClock, type Clock as ClockApi } from "@/chat/clock"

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

/** How long it is since `since`, as `format` says it, kept current by the page's clock without rendering again. */
export function Clock({ since, format, className }: { since: number; format?: (ms: number) => string; className?: string }) {
  const element = useRef<HTMLTimeElement>(null)
  useLayoutEffect(() => pageClock().watch(element.current!, since, format), [since, format])
  return <time ref={element} className={className} data-testid="clock" />
}
