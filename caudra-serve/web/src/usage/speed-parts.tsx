import { Badge } from "#web/components/ui/badge"
import { Progress } from "#web/components/ui/progress"
import type { SpeedEndpoint, SpeedInterval } from "@/speed/api"
import { confidenceLevel } from "@/speed/model"

export const STATUS = {
  measured: ["Measured", "Fitted to recent responses from this endpoint."],
  stale: ["Stale", "Few recent responses count toward this estimate."],
  prior: ["Prior", "Borrowed from a similar endpoint until this one has its own responses."],
  unknown: ["Unknown", "Not enough data to estimate speed."],
} as const

const number = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 })
const whole = new Intl.NumberFormat(undefined, { maximumFractionDigits: 0 })
const percent = new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 0 })
const signed = new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 0, signDisplay: "exceptZero" })

export const rate = (n: number | null) => n === null ? "—" : number.format(n)
export const duration = (s: number | null) => s === null ? "—" : s < 1 ? `${Math.round(s * 1000)} ms` : `${number.format(s)} s`
export const rateRange = ({ low, high }: SpeedInterval) => `${whole.format(low)}–${whole.format(high)}`
export const durationRange = ({ low, high }: SpeedInterval) => high < 1 ? `${Math.round(low * 1000)}–${Math.round(high * 1000)} ms` : `${number.format(low)}–${number.format(high)} s`
export const spreadText = (spread: SpeedEndpoint["spread"]) => spread ? `${signed.format(spread.p10 - 1)} to ${signed.format(spread.p90 - 1)}` : "—"

/** An estimate over its 80% confidence interval. */
export function Estimate({ value, range }: { value: string; range: string | null }) {
  return <>
    {value}
    {range && <span title="80% confidence interval" aria-label={`80% confidence interval ${range}`} className="text-xs text-muted-foreground max-sm:ml-1.5 sm:block">{range}</span>}
  </>
}

export function Confidence({ endpoint: e }: { endpoint: SpeedEndpoint }) {
  const [status, hint] = STATUS[e.status]
  const level = e.status === "unknown" ? null : confidenceLevel(e.confidence)
  const share = percent.format(e.confidence)
  return <div className="inline-flex flex-col items-end gap-1 max-sm:items-start" title={`${hint} Confidence: ${share}.`}>
    <span className="inline-flex items-center gap-1">
      <Badge variant="secondary">{status}</Badge>
      {e.buffered && <Badge variant="outline" title="Sends the answer at once.">Buffered</Badge>}
    </span>
    {level && <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
      <Progress aria-label={`Confidence ${share}`} value={e.confidence * 100} className="h-1.5 w-12" />
      {level} · {share}
    </span>}
  </div>
}
