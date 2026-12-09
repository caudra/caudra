import type { SpeedPoint, SpeedTheta } from "@/speed/api"

export function ttft(t: SpeedTheta | null, u: number, r: number) {
  return t && (t.overhead + t.prefill * u + t.prefill_context * u * (r + u / 2) / 1000 + t.cached * r)
}

export function decodeTps(t: SpeedTheta | null, context: number) {
  return t && 1 / Math.max(t.decode + t.decode_context * context / 1000, 1e-6)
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
