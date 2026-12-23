import { formatElapsed } from "@/chat/clock"
import type { RequestWait } from "@/chat/request-wait"

/** Most answers start sooner, and words that come and go read as a flicker. */
export const WAIT_SHOWN_AFTER_MS = 2000
/** What sets a wait's words apart from its time. */
export const CLOCK_MARK = " · "
const SECOND_MS = 1000
const MINUTE_S = 60

function wholeSeconds(ms: number): string {
  const seconds = Math.floor(ms / SECOND_MS)
  return seconds < MINUTE_S ? `${seconds}s` : formatElapsed(ms)
}

/** Whether the provider takes longer than its model usually does. */
export function isSlow(wait: RequestWait, now: number): boolean {
  return wait.kind === "provider" && now - wait.sentAt >= wait.slowAfterMs
}

/** Where the request stands at `now`, or null while the wait is too short to need words. */
export function waitText(wait: RequestWait, now: number): string | null {
  if (wait.kind === "retry") {
    const left = Math.ceil((wait.retryAt - now) / SECOND_MS) * SECOND_MS
    return `${wait.message}${CLOCK_MARK}${left > 0 ? `retrying in ${wholeSeconds(left)}` : "retrying now"}`
  }
  const waited = now - wait.sentAt
  if (waited < WAIT_SHOWN_AFTER_MS) return null
  const { provider } = wait
  const stands = isSlow(wait, now) ? `${provider} is slow to respond` : wait.accepted ? `${provider} accepted the request` : `Waiting for ${provider}`
  return `${stands}${CLOCK_MARK}${wholeSeconds(waited)}`
}
