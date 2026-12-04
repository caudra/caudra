/** The presenter's timer: `offset` counts the time run before `startedAt`, the time it last started
 * or resumed, null before the first start; `pausedAt` is when it paused, null while it runs. With
 * `countdownMs` it counts down from that length. */
export interface TimerState {
  startedAt: number | null
  pausedAt: number | null
  offset: number
  countdownMs: number | null
}

/** How far the elapsed share of the talk may run past the share of slides reached and still be on
 * pace, and how far before it is late. */
const PACE_SLACK = 0.05
const LATE = 0.15
const SECOND_MS = 1_000
const MINUTE_S = 60
const HOUR_S = 3_600

export type Pace = "on" | "behind" | "late"

export const STOPPED: TimerState = { startedAt: null, pausedAt: null, offset: 0, countdownMs: null }

export function running(timer: TimerState): boolean {
  return timer.startedAt !== null && timer.pausedAt === null
}

/** How long the timer has run by `now`. */
export function elapsed(timer: TimerState, now: number): number {
  return timer.offset + (timer.startedAt === null ? 0 : (timer.pausedAt ?? now) - timer.startedAt)
}

/** The timer started, or resumed where it paused, at `now`. */
export function started(timer: TimerState, now: number): TimerState {
  return running(timer) ? timer : { ...timer, offset: elapsed(timer, now), startedAt: now, pausedAt: null }
}

/** The timer paused at `now`. */
export function paused(timer: TimerState, now: number): TimerState {
  return running(timer) ? { ...timer, pausedAt: now } : timer
}

/** The timer back at zero, stopped, keeping its countdown. */
export function reset(timer: TimerState): TimerState {
  return { ...STOPPED, countdownMs: timer.countdownMs }
}

/** How the talk keeps pace with a countdown: the share of its time gone by `elapsedMs` against the
 * share of the `count` slides reached at index `slide`. Past the countdown it is late. */
export function paceOf(elapsedMs: number, countdownMs: number, slide: number, count: number): Pace {
  if (elapsedMs > countdownMs) return "late"
  const behind = elapsedMs / countdownMs - (slide + 1) / count
  return behind <= PACE_SLACK ? "on" : behind <= LATE ? "behind" : "late"
}

/** `ms` as m:ss, or h:mm:ss from an hour, with a leading minus when negative. */
export function clockText(ms: number): string {
  const sign = ms < 0 ? "-" : ""
  const seconds = Math.floor(Math.abs(ms) / SECOND_MS)
  const [hours, minutes, rest] = [Math.floor(seconds / HOUR_S), Math.floor((seconds % HOUR_S) / MINUTE_S), seconds % MINUTE_S]
  const twoDigits = (value: number) => String(value).padStart(2, "0")
  return hours > 0 ? `${sign}${hours}:${twoDigits(minutes)}:${twoDigits(rest)}` : `${sign}${minutes}:${twoDigits(rest)}`
}

/** Whether `value` reads as a timer state. */
export function isTimerState(value: unknown): value is TimerState {
  if (typeof value !== "object" || value === null) return false
  const { startedAt, pausedAt, offset, countdownMs } = value as Record<string, unknown>
  const time = (field: unknown) => field === null || (typeof field === "number" && Number.isFinite(field))
  return time(startedAt) && time(pausedAt) && typeof offset === "number" && Number.isFinite(offset) && time(countdownMs)
}
