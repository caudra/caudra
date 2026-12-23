import { useCallback, useSyncExternalStore } from "react"

import type { RequestWait } from "@/chat/request-wait"
import { CLOCK_MARK, waitOffer, waitText } from "@/status/wait-words"

/** How often a wait is read again, short enough that its seconds pass evenly. */
const READ_MS = 200

/** What `view` makes of `wait` as it goes on, so a caller draws again only when that changes. */
function useWait<T extends string | boolean | null>(wait: RequestWait | null, view: (wait: RequestWait, now: number) => T): T | null {
  const subscribe = useCallback((listener: () => void) => {
    if (wait === null) return () => {}
    const timer = setInterval(listener, READ_MS)
    return () => clearInterval(timer)
  }, [wait])
  const read = () => (wait === null ? null : view(wait, Date.now()))
  return useSyncExternalStore(subscribe, read, read)
}

/** Where the request stands, or null while there is nothing to say of it. */
export function useWaitText(wait: RequestWait | null): string | null {
  return useWait(wait, waitText)
}

/** What the reader can do about the wait, or null while there is nothing. */
export function useWaitOffer(wait: RequestWait | null): ReturnType<typeof waitOffer> {
  return useWait(wait, waitOffer)
}

/** The `text` of `wait`, whose time stays in view where its words are cut. */
export function WaitText({ wait, text }: { wait: RequestWait | null; text: string }) {
  const clock = text.lastIndexOf(CLOCK_MARK)
  return (
    <span className="status-wait" title={wait?.kind === "provider" ? wait.model : text} data-testid="request-wait">
      <span className="status-text">{text.slice(0, clock)}</span>
      <span className="status-wait-clock">{text.slice(clock)}</span>
    </span>
  )
}
