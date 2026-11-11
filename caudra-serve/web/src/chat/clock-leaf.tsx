import { useLayoutEffect, useRef } from "react"

import { pageClock } from "@/chat/clock"

/** How long it is since `since`, kept current by the page's clock without rendering again. */
export function Clock({ since, className }: { since: number; className?: string }) {
  const element = useRef<HTMLTimeElement>(null)
  useLayoutEffect(() => pageClock().watch(element.current!, since), [since])
  return <time ref={element} className={className} data-testid="clock" />
}
