import { formatBytes } from "#web/lib/bytes"

/** The most often the text line changes, so the numbers stay readable. */
export const TEXT_EVERY_MS = 1000
/** How long the bytes may stand still before the line says it waits. */
export const STALL_AFTER_MS = 4000
/** How far a new estimate may stray from the one counting down, as a share of it, before the line follows it. */
const DRIFT = 0.25
/** Below this, an estimate counts as this many seconds when judging how far a new one strays. */
const DRIFT_FLOOR_SECONDS = 10
const SECONDS_PER_MINUTE = 60
const SECONDS_PER_HOUR = 3600
const MILLIS_PER_SECOND = 1000
const FEW_SECONDS = 5
const HOUR_ROUNDING_MINUTES = 5
export const WAITING = "waiting…"
const SEPARATOR = " · "

/** Bytes moving now, as a server measured them. */
export interface Transfer {
  /** Changes with the phase, which starts the readout afresh. */
  key: string
  done: number
  total: number | null
  /** Smoothed over the last few seconds, null until measured. */
  bytesPerSecond: number | null
  /** Only with a total and a rate, once measured long enough. */
  secondsLeft: number | null
}

/** What a transfer shows: the share done for the bar, and the line of text, which changes at most once a second. */
export interface Readout {
  key: string
  done: number
  /** When `done` last moved. */
  movedAt: number
  /** When `line` was last written. */
  shownAt: number
  /** The time left last shown, which counts down until a new estimate strays from it. */
  left: { seconds: number; at: number } | null
  /** Null without a total, which shows an indeterminate bar. */
  fraction: number | null
  line: string
}

/** `seconds` as a person says it: "less than 5 s", "about 40 s", "about 3 min", "about 1 h 10 min". */
export function humanTimeLeft(seconds: number): string {
  if (seconds < FEW_SECONDS) return `less than ${FEW_SECONDS} s`
  if (seconds < SECONDS_PER_MINUTE) {
    const rounded = Math.round(seconds / FEW_SECONDS) * FEW_SECONDS
    if (rounded < SECONDS_PER_MINUTE) return `about ${rounded} s`
  }
  if (seconds < SECONDS_PER_HOUR) {
    const minutes = Math.max(1, Math.round(seconds / SECONDS_PER_MINUTE))
    if (minutes < SECONDS_PER_MINUTE) return `about ${minutes} min`
  }
  const minutes = Math.round(seconds / SECONDS_PER_MINUTE / HOUR_ROUNDING_MINUTES) * HOUR_ROUNDING_MINUTES
  const hours = Math.floor(minutes / SECONDS_PER_MINUTE)
  const rest = minutes % SECONDS_PER_MINUTE
  return rest === 0 ? `about ${hours} h` : `about ${hours} h ${rest} min`
}

function fractionOf({ done, total }: Transfer): number | null {
  return total !== null && total > 0 ? Math.min(1, done / total) : null
}

/** The time left to show: the last one counted down, unless the new estimate strays too far from it. */
function timeLeft(previous: Readout | null, estimate: number, now: number): { seconds: number; at: number } {
  if (previous?.left == null) return { seconds: estimate, at: now }
  const counted = Math.max(0, previous.left.seconds - (now - previous.left.at) / MILLIS_PER_SECOND)
  const strays = Math.abs(estimate - counted) > DRIFT * Math.max(counted, DRIFT_FLOOR_SECONDS)
  return { seconds: strays ? estimate : counted, at: now }
}

/** The readout of `transfer` at `now`, following `previous`: the bar follows every sample, the line at most once a
 * second. Bytes that stood still for a while, or a rate of zero, read as waiting rather than as a time left. */
export function readTransfer(previous: Readout | null, transfer: Transfer, now: number): Readout {
  const fresh = previous === null || previous.key !== transfer.key
  const movedAt = fresh || transfer.done !== previous.done ? now : previous.movedAt
  const fraction = fractionOf(transfer)
  const totalLearned = !fresh && previous.fraction === null && fraction !== null
  if (!fresh && !totalLearned && now - previous.shownAt < TEXT_EVERY_MS) return { ...previous, done: transfer.done, movedAt, fraction }
  const stalled = transfer.bytesPerSecond === 0 || now - movedAt >= STALL_AFTER_MS
  const left = stalled || transfer.secondsLeft === null ? null : timeLeft(fresh ? null : previous, transfer.secondsLeft, now)
  const amount = transfer.total === null
    ? transfer.done === 0 ? null : formatBytes(transfer.done)
    : `${formatBytes(transfer.done)} of ${formatBytes(transfer.total)}`
  const pace = stalled ? WAITING : transfer.bytesPerSecond === null ? null : `${formatBytes(transfer.bytesPerSecond)}/s`
  const parts = [amount, pace, left && `${humanTimeLeft(left.seconds)} left`].filter((part) => part !== null)
  return { key: transfer.key, done: transfer.done, movedAt, shownAt: now, left, fraction, line: parts.join(SEPARATOR) }
}
