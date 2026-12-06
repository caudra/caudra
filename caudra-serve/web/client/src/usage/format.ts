import type { Step } from "@/usage/api"
import { MS_PER_SECOND } from "@/usage/calendar"
import { weekOf } from "@/usage/text"

const WHOLE = 100
const ONE_PERCENT = 1 / WHOLE
/** Below this a cost shows its cents in more detail, so a few small turns do not read as nothing. */
const SMALL_COST = 1
/** From this on a cost or a count shows compactly, as $12K or 1.2M. */
const COMPACT_FROM = 10_000
const LOCALE = "en"

const DOLLARS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 2 })
const CENTS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 4 })
const COMPACT_DOLLARS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD", notation: "compact", maximumFractionDigits: 1 })
const COMPACT = new Intl.NumberFormat(LOCALE, { notation: "compact", maximumFractionDigits: 1 })
const WHOLE_NUMBER = new Intl.NumberFormat(LOCALE, { maximumFractionDigits: 0 })
const PERCENT = new Intl.NumberFormat(LOCALE, { maximumFractionDigits: 0 })
const SIGNED_PERCENT = new Intl.NumberFormat(LOCALE, { maximumFractionDigits: 0, signDisplay: "exceptZero" })

/** USD, in cents above a dollar, in more detail below it, and compactly from ten thousand. */
export function formatCost(usd: number): string {
  if (usd >= COMPACT_FROM) return COMPACT_DOLLARS.format(usd)
  return (usd > 0 && usd < SMALL_COST ? CENTS : DOLLARS).format(usd)
}

/** A count of tokens or turns, compactly from ten thousand. */
export function formatCount(count: number): string {
  return count >= COMPACT_FROM ? COMPACT.format(count) : WHOLE_NUMBER.format(count)
}

/** The share of prompt tokens read from the cache, as the terminal's `/usage` counts it, null with no prompt tokens. */
export function cacheHitRate({ input, cache_creation, cache_read }: { input: number; cache_creation: number; cache_read: number }): number | null {
  const prompt = input + cache_creation + cache_read
  return prompt === 0 ? null : cache_read / prompt
}

/** A share from 0 to 1 in percent. */
export const toPercent = (share: number) => share * WHOLE

export const formatPercent = (percent: number) => `${PERCENT.format(percent)}%`

/** A share from 0 to 1 as a whole percent, a dash for none. */
export function formatShare(share: number | null): string {
  return share === null ? "—" : formatPercent(toPercent(share))
}

/** `part` as a share from 0 to 1 of `whole`, null when the whole is nothing. */
export const fraction = (part: number, whole: number) => (whole > 0 ? part / whole : null)

/** A share from 0 to 1 of a whole that other parts share too, as a whole percent that reads 0% or 100% only when it
 * is exactly that, a dash for none. */
export function formatPart(share: number | null): string {
  if (share !== null && share > 0 && share < ONE_PERCENT) return `<${formatPercent(1)}`
  if (share !== null && share < 1 && share > 1 - ONE_PERCENT) return `>${formatPercent(WHOLE - 1)}`
  return formatShare(share)
}

/** How far `current` moved from `previous`, as a signed whole percent. Null when there was nothing before. */
export function deltaPercent(current: number, previous: number): number | null {
  return previous === 0 ? null : toPercent((current - previous) / previous)
}

export function formatDelta(delta: number): string {
  return `${SIGNED_PERCENT.format(delta)}%`
}

const BUCKET_FORMATS: Record<Step, Intl.DateTimeFormatOptions> = {
  hour: { hour: "numeric", minute: "2-digit" },
  day: { month: "short", day: "numeric" },
  week: { month: "short", day: "numeric" },
  month: { month: "short", year: "numeric" },
}
const LONG_BUCKET_FORMATS: Record<Step, Intl.DateTimeFormatOptions> = {
  hour: { weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" },
  day: { weekday: "short", month: "short", day: "numeric", year: "numeric" },
  week: { month: "short", day: "numeric", year: "numeric" },
  month: { month: "long", year: "numeric" },
}
const formats = new Map<string, Intl.DateTimeFormat>()

function bucketFormat(step: Step, tz: string, long: boolean): Intl.DateTimeFormat {
  const key = `${step} ${tz} ${long}`
  let format = formats.get(key)
  if (format === undefined) {
    format = new Intl.DateTimeFormat(LOCALE, { ...(long ? LONG_BUCKET_FORMATS : BUCKET_FORMATS)[step], timeZone: tz })
    formats.set(key, format)
  }
  return format
}

/** A bucket's start as an axis names it, in `tz`. */
export function bucketLabel(start: number, step: Step, tz: string): string {
  return bucketFormat(step, tz, false).format(start * MS_PER_SECOND)
}

/** A bucket's start as a tooltip or a table names it, in `tz`. A week names its Monday. */
export function longBucketLabel(start: number, step: Step, tz: string): string {
  const label = bucketFormat(step, tz, true).format(start * MS_PER_SECOND)
  return step === "week" ? weekOf(label) : label
}
