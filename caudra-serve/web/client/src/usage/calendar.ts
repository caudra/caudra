import type { Step } from "@/usage/api"

export const MS_PER_SECOND = 1000
const HOUR = 3600
const DAY = 86_400
const DAYS_PER_WEEK = 7
const WEEKDAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
const formatters = new Map<string, Intl.DateTimeFormat>()

/** A wall-clock time in a zone, with its month from 1 and its weekday from Monday as 0. */
interface Local {
  year: number
  month: number
  day: number
  hour: number
  minute: number
  second: number
  weekday: number
}

function formatter(tz: string): Intl.DateTimeFormat {
  let shown = formatters.get(tz)
  if (shown === undefined) {
    shown = new Intl.DateTimeFormat("en-US", { timeZone: tz, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric", weekday: "short" })
    formatters.set(tz, shown)
  }
  return shown
}

function local(epoch: number, tz: string): Local {
  const parts: Record<string, string> = {}
  for (const { type, value } of formatter(tz).formatToParts(epoch * MS_PER_SECOND)) parts[type] = value
  return {
    year: Number(parts.year),
    month: Number(parts.month),
    day: Number(parts.day),
    hour: Number(parts.hour),
    minute: Number(parts.minute),
    second: Number(parts.second),
    weekday: WEEKDAYS.indexOf(parts.weekday ?? ""),
  }
}

/** Seconds `tz` runs ahead of UTC at `epoch`. */
function offset(epoch: number, tz: string): number {
  const { year, month, day, hour, minute, second } = local(epoch, tz)
  return Date.UTC(year, month - 1, day, hour, minute, second) / MS_PER_SECOND - epoch
}

/** The epoch of a wall-clock time in `tz`, as jiff resolves it: the earlier of a time a fall back repeats, and the
 * first instant after the gap for a time a spring forward skips. Days and months past their end roll over. */
function epochOf(year: number, month: number, day: number, hour: number, tz: string): number {
  const wall = Date.UTC(year, month - 1, day, hour) / MS_PER_SECOND
  const before = offset(wall - DAY, tz)
  const after = offset(wall + DAY, tz)
  const held = [wall - Math.max(before, after), wall - Math.min(before, after)].find((epoch) => epoch + offset(epoch, tz) === wall)
  if (held !== undefined) return held
  let earliest = wall - after
  let latest = wall - before
  while (latest - earliest > 1) {
    const middle = Math.floor((earliest + latest) / 2)
    if (offset(middle, tz) === after) latest = middle
    else earliest = middle
  }
  return latest
}

/** The start of the `step` that holds `epoch` in `tz`. Weeks start on Monday. */
export function startOf(step: Step, epoch: number, tz: string): number {
  const { year, month, day, hour, weekday } = local(epoch, tz)
  switch (step) {
    case "hour":
      return epochOf(year, month, day, hour, tz)
    case "day":
      return epochOf(year, month, day, 0, tz)
    case "week":
      return epochOf(year, month, day - weekday, 0, tz)
    case "month":
      return epochOf(year, month, 1, 0, tz)
  }
}

/** The start of the step `count` steps after the calendar date `date` starts, `count` before when negative. */
function stepFrom(step: Exclude<Step, "hour">, date: Local, count: number, tz: string): number {
  if (step === "month") return epochOf(date.year, date.month + count, 1, 0, tz)
  return epochOf(date.year, date.month, date.day + count * (step === "week" ? DAYS_PER_WEEK : 1), 0, tz)
}

/** `count` steps after the step that starts at `start`, `count` before when negative. */
export function addSteps(step: Step, start: number, count: number, tz: string): number {
  return step === "hour" ? start + count * HOUR : stepFrom(step, local(start, tz), count, tz)
}

/** The start of each step from the one holding `from` up to `to`, at most `limit` of them, the latest kept. */
export function stepStarts(step: Step, from: number, to: number, tz: string, limit: number): number[] {
  const first = startOf(step, from, tz)
  const last = startOf(step, to - 1, tz)
  const date = local(last, tz)
  const starts: number[] = []
  for (let back = 0; starts.length < limit; back++) {
    const start = step === "hour" ? last - back * HOUR : stepFrom(step, date, -back, tz)
    if (start < first || start >= (starts.at(-1) ?? Infinity)) break
    starts.push(start)
  }
  return starts.reverse()
}

/** Months, as `12m` shows them, back from `epoch`. */
export function monthsBefore(epoch: number, months: number, tz: string): number {
  const { year, month, day } = local(epoch, tz)
  return epochOf(year, month - months, day, 0, tz)
}
