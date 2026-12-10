import { expect, test } from "bun:test"

import { SPEED_PARAMETERS } from "@/speed/api"
import { speedPoint } from "@/speed/fixture"
import { confidenceLevel, dailyMedians, decodeBand, decodeTps, precision, spreadCoverage, ttft, ttftBand } from "@/speed/model"

const t = { overhead: 1, prefill: 0.001, prefill_context: 0.002, cached: 0.0001, decode: 0.1, decode_context: 0.05, reasoning: 0.2 }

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

test("bands follow the covariance of the rates a time adds up from, as the server's do", () => {
  const covariance = Array.from({ length: SPEED_PARAMETERS }, () => Array.from({ length: SPEED_PARAMETERS }, () => 0))
  covariance[0]![0] = 0.01
  expect(ttftBand(t, covariance, 0, 0)!.high).toBeCloseTo(Math.exp(0.12815515655446004))
  expect(ttftBand(t, null, 0, 0)).toBeNull()
  const steady = decodeBand(t, covariance, 0)!
  expect(steady.low).toBeCloseTo(10)
  expect(steady.high).toBeCloseTo(10)
})

test("precision and confidence read as words, and coverage counts only predicted responses", () => {
  expect(precision({ low: 95, high: 105 }, 100)).toBe("tight")
  expect(precision({ low: 80, high: 120 }, 100)).toBe("moderate")
  expect(precision({ low: 50, high: 200 }, 100)).toBe("wide")
  expect([0.9, 0.5, 0.1].map(confidenceLevel)).toEqual(["High", "Medium", "Low"])
  expect(spreadCoverage([
    { ...speedPoint, total_s: 2, predicted_total_s: 2 },
    { ...speedPoint, total_s: 5, predicted_total_s: 2 },
    { ...speedPoint, predicted_total_s: null },
  ], { p10: 0.8, p90: 1.4 })).toEqual({ inside: 1, total: 2 })
})
