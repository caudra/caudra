import { expect, test } from "bun:test"

import { speedDetailSchema, speedReportSchema, speedResetSchema } from "@/speed/api"
import { decisionEndpoint, decisionPoint, speedEndpoint, speedPoint } from "@/speed/fixture"

const report = { version: 1 as const, half_life_days: 14, endpoints: [speedEndpoint] }

test("parses measured endpoints and endpoints without estimates or streaming timings", () => {
  const unknown = { ...speedEndpoint, status: "unknown" as const, theta: null, spread: null, covariance: null, origin: null, rates: null, ttft_s: null, bands: null }
  const data = { ...report, endpoints: [...report.endpoints, unknown, decisionEndpoint] }
  expect(speedReportSchema.parse(data)).toEqual(data)
  expect(speedResetSchema.parse({ removed: 0 })).toEqual({ removed: 0 })
})

test("rejects an unknown version or kind, unusable confidence, or missing sample fields", () => {
  expect(speedReportSchema.safeParse({ ...report, version: 2 }).success).toBe(false)
  for (const change of [{ confidence: 1.1 }, { status: "offline" }, { kind: "embedding" }, { decodes: undefined }, { rates: undefined }, { ttft_s: undefined }, { bands: undefined }, { covariance: [[0]] }]) {
    expect(speedReportSchema.safeParse({ ...report, endpoints: [{ ...speedEndpoint, ...change }] }).success).toBe(false)
  }
})

test("parses endpoint detail with or without streaming timings", () => {
  for (const [endpoint, point] of [[speedEndpoint, speedPoint], [decisionEndpoint, decisionPoint]] as const) {
    const detail = { version: 1 as const, endpoint, points: [point] }
    expect(speedDetailSchema.parse(detail)).toEqual(detail)
    const { reasoning, visible_span_s, ...legacy } = point
    expect(speedDetailSchema.parse({ ...detail, points: [legacy] }).points).toEqual([legacy])
    for (const change of [{ decode_context: undefined }, { outcome: undefined }, { in_flight: 0 }, { reasoning: -1 }, { reasoning: 1.5 }, { visible_span_s: 0 }, { visible_span_s: -1 }]) {
      expect(speedDetailSchema.safeParse({ ...detail, points: [{ ...point, ...change }] }).success).toBe(false)
    }
  }
})
