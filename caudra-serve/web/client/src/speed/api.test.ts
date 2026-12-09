import { expect, test } from "bun:test"

import { speedReportSchema, speedResetSchema } from "@/speed/api"
import { decisionEndpoint, speedEndpoint, speedPoint } from "@/speed/fixture"

const report = { version: 1 as const, half_life_days: 14, endpoints: [speedEndpoint] }

test("parses measured endpoints and endpoints without estimates or streaming timings", () => {
  const unknown = { ...speedEndpoint, status: "unknown" as const, theta: null, spread: null, origin: null, points: [{ ...speedPoint, decode_tps: null, ttft_s: null, predicted_total_s: null }] }
  const data = { ...report, endpoints: [...report.endpoints, unknown, decisionEndpoint] }
  expect(speedReportSchema.parse(data)).toEqual(data)
  expect(speedResetSchema.parse({ removed: 0 })).toEqual({ removed: 0 })
})

test("rejects an unknown version or kind, unusable confidence, or missing sample fields", () => {
  expect(speedReportSchema.safeParse({ ...report, version: 2 }).success).toBe(false)
  for (const change of [{ confidence: 1.1 }, { status: "offline" }, { kind: "embedding" }, { decodes: undefined }, { points: [{ ...speedPoint, outcome: undefined }] }, { points: [{ ...speedPoint, in_flight: 0 }] }]) {
    expect(speedReportSchema.safeParse({ ...report, endpoints: [{ ...speedEndpoint, ...change }] }).success).toBe(false)
  }
})
