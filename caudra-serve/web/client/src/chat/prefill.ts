import type { StructuredNotification } from "@/acp/structured"
import { waitOf, type RequestWait } from "@/chat/request-wait"
import type { ChatEvent } from "@/chat/types"

/** One EWMA over the reported deltas, as the TUI's `PromptRate` keeps it. */
export const RATE_SMOOTHING = 0.3
/** Under this a sample is mostly timer noise, so it waits to join the next one. */
export const MIN_SAMPLE_MS = 120
export const MS_PER_SECOND = 1000
const KILO = 1000
const PERCENT = 100
/** Session updates that show the response has begun. */
const ANSWERS: ReadonlySet<string> = new Set(["agent_message_chunk", "agent_thought_chunk", "tool_call"])
/** Server events after which the next request reports afresh. */
const RESTARTS: ReadonlySet<string> = new Set(["turnUsage", "retry", "stream_reset", "compacting", "compaction_done"])

/** How much of a request's prompt the provider has read. `cache` is part of `processed`. */
export interface PrefillProgress {
  processed: number
  total: number
  cache: number
}

/** The read rate, from the counts as they arrive: none until a second sample counts. */
export interface PrefillRate {
  baseline: { at: number; processed: number } | null
  perSecond: number | null
}

/** A conversation's prefill: what the provider has read of the prompt while it reads, whether
 * the response to the latest request has begun, after which progress belongs to no request,
 * whether a Stop is pending, which hides the bar until it is refused, and what the request waits
 * for while it has no output. */
export interface Prefill {
  progress: PrefillProgress | null
  rate: PrefillRate
  answered: boolean
  stopping: boolean
  wait: RequestWait | null
}

const NO_RATE: PrefillRate = { baseline: null, perSecond: null }

/** Nothing read, and the next request free to report. */
export const NO_PREFILL: Prefill = { progress: null, rate: NO_RATE, answered: false, stopping: false, wait: null }
const ANSWERED: Prefill = { ...NO_PREFILL, answered: true }
const STOPPING: Prefill = { ...NO_PREFILL, stopping: true }

/** The rate with the count `processed` seen at `at`, by the TUI's rules: the first sample is
 * the baseline, a sample that read nothing or came too soon waits for the next, and the first
 * counted one is the rate itself. */
export function sampled(rate: PrefillRate, processed: number, at: number): PrefillRate {
  const { baseline } = rate
  if (baseline === null) return { ...rate, baseline: { at, processed } }
  const elapsed = at - baseline.at
  const advanced = processed - baseline.processed
  if (advanced <= 0 || elapsed < MIN_SAMPLE_MS) return rate
  const sample = (advanced * MS_PER_SECOND) / elapsed
  return { baseline: { at, processed }, perSecond: rate.perSecond === null ? sample : rate.perSecond + (sample - rate.perSecond) * RATE_SMOOTHING }
}

/** A request whose total differs, or that has read less, is a new request: its rate starts over. */
function sameRequest(previous: PrefillProgress | null, next: PrefillProgress): boolean {
  return previous !== null && previous.total === next.total && previous.processed <= next.processed
}

/** The prefill once a progress frame said `progress` at `at`, null for a frame whose arrival is not
 * known. A frame after the response began or while a Stop is pending changes nothing, and one that
 * read the whole prompt ends it. */
export function progressed(prefill: Prefill, progress: PrefillProgress, at: number | null): Prefill {
  if (prefill.answered || prefill.stopping) return prefill
  if (progress.processed >= progress.total) return prefill.progress === null ? prefill : waiting(NO_PREFILL, prefill.wait)
  const rate = sameRequest(prefill.progress, progress) ? prefill.rate : NO_RATE
  return { ...prefill, progress, rate: at === null ? rate : sampled(rate, progress.processed, at) }
}

/** The prefill once the response began: no bar, and no later frame of this request shows one. */
export function answered(prefill: Prefill): Prefill {
  return prefill.answered && prefill.progress === null && prefill.wait === null ? prefill : ANSWERED
}

/** The prefill once a Stop was asked for, or refused: a pending Stop hides the bar and ignores
 * late frames, and a refused one keeps whether the response had begun, so only an unanswered
 * request draws again. */
export function stopped(prefill: Prefill, stopping: boolean): Prefill {
  if (!stopping) return prefill.stopping ? { ...prefill, stopping: false } : prefill
  return prefill.stopping && prefill.progress === null ? prefill : { ...prefill, progress: null, rate: NO_RATE, stopping: true }
}

/** The prefill of a request that waits for `wait`, the same object where nothing changes. */
function waiting(prefill: Prefill, wait: RequestWait | null): Prefill {
  return prefill.wait === wait ? prefill : { ...prefill, wait }
}

/** The prefill once the server said what the request waits for: a request just sent starts over,
 * and so does one the server says has no output where this page thought otherwise. */
function waited(prefill: Prefill, wait: RequestWait | null): Prefill {
  const same = wait === null || (wait.kind === "provider" && wait.accepted && !prefill.answered)
  return waiting(same ? prefill : restarted(prefill), wait)
}

/** What to say the request waits for: nothing while the bar says more or a Stop is pending. */
export function shownWait(prefill: Prefill): RequestWait | null {
  return prefill.progress === null && !prefill.stopping ? prefill.wait : null
}

/** The next request's prefill within the same turn: nothing read, and a pending Stop still holds. */
function restarted(prefill: Prefill): Prefill {
  return prefill.stopping ? STOPPING : NO_PREFILL
}

/** The prefill once `event` happened: progress draws the bar, the response's first chunk or call
 * answers the request, a Stop holds it until refused or the turn is over, a new request starts
 * over within the turn, and a new prompt or turn starts over entirely. A load does too, but for
 * what the request waits for, which the server told while it replayed. */
export function prefillAfter(prefill: Prefill, event: ChatEvent): Prefill {
  switch (event.type) {
    case "prefill":
      return progressed(event.ordered && prefill.answered ? restarted(prefill) : prefill, event.progress, event.at)
    case "request-wait":
      return waited(prefill, event.wait)
    case "update":
      return ANSWERS.has(event.update.sessionUpdate) ? answered(prefill) : prefill
    case "structured": {
      const told = event.notification.event
      if (!("type" in told)) return prefill
      if (told.type === "tool_pending") return answered(prefill)
      return RESTARTS.has(told.type) ? restarted(prefill) : prefill
    }
    case "stop-requested":
      return stopped(prefill, true)
    case "stop-refused":
      return stopped(prefill, false)
    case "ready":
      return waiting(NO_PREFILL, prefill.wait)
    case "prompt-sent":
    case "turn-started":
    case "turn-ended":
      return NO_PREFILL
    default:
      return prefill
  }
}

/** The progress `notification` reports, or null where it reports something else. */
function progressOf({ event }: StructuredNotification): PrefillProgress | null {
  return "type" in event && event.type === "prompt_progress" ? { processed: event.processed, total: event.total, cache: event.cache } : null
}

/** What `notification` tells the chat, as heard at `at`, `ordered` where a run's steps arrive in
 * order. */
export function eventsOf(notification: StructuredNotification, at: number | null, ordered = false): ChatEvent[] {
  const progress = progressOf(notification)
  if (progress !== null) return [{ type: "prefill", progress, at, ...(ordered ? { ordered } : {}) }]
  const told: ChatEvent = { type: "structured", notification }
  const wait = at === null ? undefined : waitOf(notification, at)
  return wait === undefined ? [told] : [told, { type: "request-wait", wait }]
}

/** How much of `total` `part` is, in whole percent. */
export function percentOf(part: number, total: number): number {
  return total > 0 ? Math.min(PERCENT, Math.floor((part / total) * PERCENT)) : 0
}

/** The rate as a few words: `1.2k tok/s`, `200 tok/s`. */
export function rateLabel(perSecond: number): string {
  return perSecond >= KILO ? `${(perSecond / KILO).toFixed(1)}k tok/s` : `${perSecond.toFixed(0)} tok/s`
}
