import { expect, test } from "bun:test"

import { speedPoint } from "@/speed/fixture"
import { dailyMedians, decodeTps, prefillTps, ttft } from "@/speed/model"

const t = { overhead: 1, prefill: 0.001, prefill_context: 0.002, cached: 0.0001, decode: 0.1, decode_context: 0.05 }

test("prefill uses the average context across uncached input; cached reads and overhead affect only first token time", () => {
  expect(ttft(t, 1000, 500)).toBeCloseTo(4.05)
  expect(prefillTps(t, 1000, 500)).toBeCloseTo(1000 / 3)
  expect(decodeTps(t, 2000)).toBeCloseTo(5)
})

test("missing fits and undefined rates stay missing", () => {
  expect(ttft(null, 100, 0)).toBeNull()
  expect(ttft(t, Infinity, 0)).toBeNull()
  expect(prefillTps(t, 0, 10)).toBeNull()
  expect(decodeTps({ ...t, decode: 0 }, 0)).toBeNull()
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
