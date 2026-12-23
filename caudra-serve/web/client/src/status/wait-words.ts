import { formatElapsed } from "@/chat/clock"
import type { RequestWait } from "@/chat/request-wait"

/** Most answers start sooner, and words that come and go read as a flicker. */
export const WAIT_SHOWN_AFTER_MS = 2000
/** A shorter wait before the next try ends before a reader could act on it. */
const RETRY_OFFERED_FROM_MS = 5000
export const SEND_AGAIN = "Send again"
export const SWITCH_MODEL = "Switch model"
export const SEND_AGAIN_NOTE = "You can keep waiting. Sending again may lose the request's place in the provider's queue, and the provider may bill both."
export const RETRY_NOTE = "The request failed. Caudra tries it again when the time runs out."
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

/** What the reader can do about the wait: send a slow request again, or end the wait before the next try. */
export function waitOffer(wait: RequestWait, now: number): "resend" | "retry" | null {
  if (wait.kind === "retry") return wait.delayMs >= RETRY_OFFERED_FROM_MS && now < wait.retryAt ? "retry" : null
  return isSlow(wait, now) ? "resend" : null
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
