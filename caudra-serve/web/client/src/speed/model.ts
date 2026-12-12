import type { SpeedEndpoint, SpeedInterval, SpeedPoint, SpeedTheta } from "@/speed/api"

/** The standard normal's 90th percentile: an 80% band reaches this many standard deviations each side. */
const BAND_Z = 1.2815515655446004
const MIN_SECONDS_PER_TOKEN = 1e-6
type Covariance = SpeedEndpoint["covariance"]
type Row = readonly [number, number, number, number, number, number, number, number, number]

/** Seconds to the first visible token of `u` uncached tokens after `r` cached ones, after `h` hidden reasoning tokens. */
export function ttft(t: SpeedTheta | null, u: number, r: number, h = 0) {
  return t && dot(firstTokenRow(u, r, h), thetaRow(t))
}

export function decodeTps(t: SpeedTheta | null, context: number) {
  return t && 1 / Math.max(t.decode + t.decode_context * context / 1000, MIN_SECONDS_PER_TOKEN)
}

const dot = (a: readonly number[], b: readonly number[]) => a.reduce((sum, value, i) => sum + value * b[i]!, 0)
const thetaRow = (t: SpeedTheta): Row => [t.overhead, t.prefill, t.prefill_context, t.cached, t.decode, t.decode_context, t.reasoning, t.queue, t.shared_decode]
const firstTokenRow = (u: number, r: number, h: number): Row => [1, u, u * (r + u / 2) / 1000, r, 0, h * (u + r + h / 2) / 1000, h, 0, 0]

/** The 80% confidence interval of `row · θ` seconds: log-normal around a positive estimate, as the server computes it. */
function secondsBand(t: SpeedTheta | null, covariance: Covariance, row: Row): SpeedInterval | null {
  if (!t || !covariance) return null
  const estimate = dot(row, thetaRow(t))
  const reach = BAND_Z * Math.sqrt(Math.max(0, row.reduce((sum, weight, i) => sum + weight * dot(covariance[i]!, row), 0)))
  if (estimate <= 0) return { low: 0, high: reach }
  const factor = Math.exp(reach / estimate)
  return { low: estimate / factor, high: estimate * factor }
}

export function ttftBand(t: SpeedTheta | null, covariance: Covariance, u: number, r: number, h = 0) {
  return secondsBand(t, covariance, firstTokenRow(u, r, h))
}

export function decodeBand(t: SpeedTheta | null, covariance: Covariance, context: number) {
  const seconds = secondsBand(t, covariance, [0, 0, 0, 0, 1, context / 1000, 0, 0, 0])
  return seconds && { low: 1 / Math.max(seconds.high, MIN_SECONDS_PER_TOKEN), high: 1 / Math.max(seconds.low, MIN_SECONDS_PER_TOKEN) }
}

/** How tightly an interval pins its estimate, by the larger of its two relative reaches. */
export function precision({ low, high }: SpeedInterval, estimate: number) {
  const reach = estimate > 0 ? Math.max(high / estimate - 1, low > 0 ? estimate / low - 1 : Infinity) : Infinity
  return reach <= 0.1 ? "tight" : reach <= 0.35 ? "moderate" : "wide"
}

export function confidenceLevel(confidence: number) {
  return confidence >= 0.7 ? "High" : confidence >= 0.35 ? "Medium" : "Low"
}

type Spreads = Pick<SpeedEndpoint, "spread" | "reasoning_spread">

/** The spread of a prediction for `point`: responses that reasoned first stray by their own. */
export const spreadOf = (point: SpeedPoint, spreads: Spreads) => (point.reasoning ?? 0) > 0 ? spreads.reasoning_spread : spreads.spread

/** Share of responses whose actual time fell within the spread of their prediction. */
export function spreadCoverage(points: readonly SpeedPoint[], spreads: Spreads) {
  const predicted = points.filter((p) => p.predicted_total_s !== null && p.predicted_total_s > 0 && spreadOf(p, spreads))
  const inside = predicted.filter((p) => {
    const spread = spreadOf(p, spreads)!
    const ratio = p.total_s / p.predicted_total_s!
    return ratio >= spread.p10 && ratio <= spread.p90
  })
  return { inside: inside.length, total: predicted.length }
}

export function median(values: readonly number[]) {
  if (!values.length) return null
  const sorted = values.toSorted((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2
}

export const SHORT_SPAN_S = 0.25
export function deliverySpan(point: SpeedPoint): "unknown" | "short" | "sustained" {
  return point.visible_span_s == null ? "unknown" : point.visible_span_s < SHORT_SPAN_S ? "short" : "sustained"
}

export const MIN_INTERVAL_SAMPLES = 5
const FIRST_BIN_END = 256
const BIN_FACTOR = 4
export const reasoningGroup = (p: SpeedPoint) => p.reasoning === undefined ? "unknown" : p.reasoning > 0 ? "with" : "without"
type Group = ReturnType<typeof reasoningGroup>

function quantile(sorted: number[], fraction: number) {
  const index = (sorted.length - 1) * fraction
  const low = sorted[Math.floor(index)]!
  return low + (sorted[Math.ceil(index)]! - low) * (index % 1)
}

/** Half-open prompt bins with common edges across cohorts. Keep empty interior bins. */
export function firstTokenBins(points: readonly SpeedPoint[]) {
  const timed = points.filter((p) => p.ttft_s !== null)
  const max = Math.max(-1, ...timed.map((p) => p.uncached))
  const bins = []
  for (let low = 0, end = FIRST_BIN_END; low <= max; low = end, end *= BIN_FACTOR) {
    const values: Record<Group, number[]> = { with: [], without: [], unknown: [] }
    for (const p of timed) {
      if (p.uncached >= low && p.uncached < end) values[reasoningGroup(p)].push(p.ttft_s!)
    }
    const summary = (group: Group) => {
      const times = values[group].sort((a, b) => a - b)
      const count = times.length
      if (count < MIN_INTERVAL_SAMPLES) return { count, median: null, range: null }
      return { count, median: quantile(times, 0.5), range: [quantile(times, 0.1), quantile(times, 0.9)] as [number, number] }
    }
    bins.push({ low, end, with: summary("with"), without: summary("without"), unknown: summary("unknown") })
  }
  return bins
}

export function dailyMedians(points: readonly SpeedPoint[], decisionLatency = false) {
  const days = new Map<number, { decode: number[]; ttft: number[] }>()
  for (const point of points) {
    const day = new Date(point.at_ms).setHours(0, 0, 0, 0)
    const values = days.get(day) ?? { decode: [], ttft: [] }
    if (point.decode_tps !== null) values.decode.push(point.decode_tps)
    const seconds = decisionLatency ? point.total_s : point.ttft_s
    if (seconds !== null) values.ttft.push(seconds)
    days.set(day, values)
  }
  return [...days].sort(([a], [b]) => a - b).map(([day, values]) => ({ day, decode: median(values.decode), ttft: median(values.ttft) }))
}
