import { useOpenSession } from "#web/router"
import { Button } from "#web/components/ui/button"
import type { Interval, Metric, Rate } from "@/efficiency/model"
import { INTERVAL, OPEN_SESSION } from "@/efficiency/text"
import { useApp } from "@/store"
import { formatCost, formatShare } from "@/usage/format"

const SECONDS_PER_MINUTE = 60
const SECONDS_PER_HOUR = 3_600
const amount = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 })
const tenths = new Intl.NumberFormat("en", { maximumFractionDigits: 1 })

export const costText = (usd: number | null) => usd === null ? "—" : formatCost(usd)
export const numberText = (value: number | null) => value === null ? "—" : amount.format(value)
export const intervalText = ({ low, high }: Interval, format: (value: number) => string) => `${format(low)}–${format(high)}`

export function elapsed(seconds: number) {
  if (seconds < SECONDS_PER_MINUTE) return `${tenths.format(seconds)} s`
  if (seconds < SECONDS_PER_HOUR) return `${tenths.format(seconds / SECONDS_PER_MINUTE)} min`
  return `${tenths.format(seconds / SECONDS_PER_HOUR)} h`
}

export const metricText = (metric: Metric) => (value: number) =>
  metric === "duration" ? elapsed(value) : metric === "reasoning_share" ? formatShare(value) : amount.format(value)

/** A value over its 90% interval. */
export function Ranged({ value, interval }: { value: string; interval: string | null }) {
  return <>
    {value}
    {interval && <span title={INTERVAL} aria-label={`${INTERVAL} ${interval}`} className="text-xs text-muted-foreground max-sm:ml-1.5 sm:block">{interval}</span>}
  </>
}

export const RateCell = ({ rate }: { rate: Rate | null }) =>
  <Ranged value={formatShare(rate?.value ?? null)} interval={rate && intervalText(rate.interval, formatShare)} />

/** Opens the task's session when the workspace lists it. */
export function SessionLink({ id }: { id: string }) {
  const listed = useApp((state) => state.known[id] !== undefined)
  const openSession = useOpenSession()
  return listed
    ? <Button size="xs" variant="link" className="h-auto p-0" onClick={() => openSession(id)}>{OPEN_SESSION}</Button>
    : <span className="font-mono text-xs text-muted-foreground" title={id}>{id}</span>
}
