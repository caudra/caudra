import { expect, test } from "bun:test"

import { SPEED_PARAMETERS } from "@/speed/api"
import { speedPoint } from "@/speed/fixture"
import { confidenceLevel, dailyMedians, decodeBand, decodeTps, deliverySpan, firstTokenBins, precision, spreadCoverage, ttft, ttftBand } from "@/speed/model"

const t = { overhead: 1, prefill: 0.001, prefill_context: 0.002, cached: 0.0001, decode: 0.1, decode_context: 0.05, reasoning: 0.2, queue: 0, shared_decode: 0 }

test("prefill uses the average context across uncached input; cached reads, overhead and hidden reasoning affect only first token time", () => {
  expect(ttft(t, 1000, 500)).toBeCloseTo(4.05)
  expect(ttft(t, 1000, 500, 100)).toBeCloseTo(31.8)
  expect(decodeTps(t, 2000)).toBeCloseTo(5)
})

test("missing fits stay missing and decode uses a one-microsecond floor", () => {
  expect(ttft(null, 100, 0)).toBeNull()
  expect(decodeTps(null, 0)).toBeNull()
  expect(decodeTps({ ...t, decode: 0 }, 0)).toBe(1_000_000)
})

test("daily medians use local dates and ignore missing measurements separately", () => {
  const day = new Date(2026, 8, 8).valueOf()
  const before = new Date(2026, 8, 7).valueOf()
  expect(dailyMedians([
    { ...speedPoint, at_ms: day, decode_tps: 4, ttft_s: null },
    { ...speedPoint, at_ms: day + 1, decode_tps: 8, ttft_s: 2 },
    { ...speedPoint, at_ms: day - 1, decode_tps: null, ttft_s: 1 },
  ])).toEqual([{ day: before, decode: null, ttft: 1 }, { day, decode: 6, ttft: 2 }])
})

test("short delivery is strictly under 250 ms; an absent span is not sustained", () => {
  expect([0.000001, 0.2499, 0.25, 30, null, undefined].map((visible_span_s) => deliverySpan({ ...speedPoint, visible_span_s })))
    .toEqual(["short", "short", "sustained", "sustained", "unknown", "unknown"])
})

test("observed intervals split reasoning within fixed uncached bins and keep gaps", () => {
  const timed = (ttft_s: number | null, uncached: number, reasoning?: number) => ({ ...speedPoint, uncached, ttft_s, reasoning })
  const bins = firstTokenBins([
    ...[4, 1, 5, 2, 3].map((s) => timed(s, 255, 0)),
    ...[100, 200, 300, 400, 500].map((s) => timed(s, 255, 7)),
    timed(null, 255, 0), timed(1, 255), timed(11, 256, 1), timed(0, 4096, 0),
  ])
  expect(bins.map((b) => b.low)).toEqual([0, 256, 1024, 4096])
  expect(bins[0]?.without).toEqual({ count: 5, median: 3, range: [1.4, 4.6] })
  expect(bins[0]?.with).toEqual({ count: 5, median: 300, range: [140, 460] })
  expect(bins[0]?.unknown.count).toBe(1)
  expect(bins[1]?.with).toEqual({ count: 1, median: null, range: null })
  expect(bins[2]?.without).toEqual({ count: 0, median: null, range: null })
  expect(bins[3]?.without.count).toBe(1)
  expect(firstTokenBins([timed(null, 10, 0)])).toEqual([])
})

test("bands follow the covariance of the rates a time adds up from, as the server's do", () => {
  const covariance = Array.from({ length: SPEED_PARAMETERS }, () => Array.from({ length: SPEED_PARAMETERS }, () => 0))
  covariance[0]![0] = 0.01
  expect(ttftBand(t, covariance, 0, 0)!.high).toBeCloseTo(Math.exp(0.12815515655446004))
  expect(ttftBand(t, null, 0, 0)).toBeNull()
  const steady = decodeBand(t, covariance, 0)!
  expect(steady.low).toBeCloseTo(10)
  expect(steady.high).toBeCloseTo(10)
})

test("precision and confidence read as words, and coverage counts only predicted responses against their own spread", () => {
  expect(precision({ low: 95, high: 105 }, 100)).toBe("tight")
  expect(precision({ low: 80, high: 120 }, 100)).toBe("moderate")
  expect(precision({ low: 50, high: 200 }, 100)).toBe("wide")
  expect([0.9, 0.5, 0.1].map(confidenceLevel)).toEqual(["High", "Medium", "Low"])
  expect(spreadCoverage([
    { ...speedPoint, total_s: 2, predicted_total_s: 2 },
    { ...speedPoint, total_s: 5, predicted_total_s: 2 },
    { ...speedPoint, total_s: 3, predicted_total_s: 2, reasoning: 40 },
    { ...speedPoint, predicted_total_s: null },
  ], { spread: { p10: 0.8, p90: 1.4 }, reasoning_spread: { p10: 0.7, p90: 1.6 } })).toEqual({ inside: 2, total: 3 })
})
