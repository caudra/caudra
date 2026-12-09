import type { SpeedPoint, SpeedTheta } from "@/speed/api"

const positive = (value: number) => Number.isFinite(value) && value > 0 ? value : null
const prefillSeconds = (t: SpeedTheta, u: number, r: number) => t.prefill * u + t.prefill_context * u * (r + u / 2) / 1000

export function ttft(t: SpeedTheta | null, uncached: number, cached: number) {
  return t && positive(t.overhead + prefillSeconds(t, uncached, cached) + t.cached * cached)
}

export function prefillTps(t: SpeedTheta | null, uncached: number, cached: number) {
  return t && positive(uncached / prefillSeconds(t, uncached, cached))
}

export function decodeTps(t: SpeedTheta | null, context: number) {
  return t && positive(1 / (t.decode + t.decode_context * context / 1000))
}

export function median(values: readonly number[]) {
  if (!values.length) return null
  const sorted = values.toSorted((a, b) => a - b)
  const mid = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2
}

export function dailyMedians(points: readonly SpeedPoint[]) {
  const days = new Map<number, { decode: number[]; ttft: number[] }>()
  for (const point of points) {
    const day = new Date(point.at_ms).setHours(0, 0, 0, 0)
    const values = days.get(day) ?? { decode: [], ttft: [] }
    if (point.decode_tps !== null) values.decode.push(point.decode_tps)
    if (point.ttft_s !== null) values.ttft.push(point.ttft_s)
    days.set(day, values)
  }
  return [...days].sort(([a], [b]) => a - b).map(([day, values]) => ({ day, decode: median(values.decode), ttft: median(values.ttft) }))
}
