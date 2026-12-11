import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const count = z.int().nonnegative()
const seconds = z.number().nonnegative()
const nullableText = z.string().nullable()

export const speedThetaSchema = z.object({
  overhead: seconds, prefill: seconds, prefill_context: seconds, cached: seconds, decode: seconds, decode_context: seconds, reasoning: seconds,
  queue: seconds, shared_decode: seconds,
})
/** The rates in the order of `speedThetaSchema`, which the covariance rows follow. */
export const SPEED_PARAMETERS = 9
const interval = z.object({ low: z.number().nonnegative(), high: z.number().nonnegative() })
const spreadSchema = z.object({ p10: z.number(), p90: z.number() })
export const speedBandsSchema = z.object({ prefill_tps: interval, decode_tps: interval.nullable(), overhead_s: interval, ttft_s: interval })
export const speedPointSchema = z.object({
  at_ms: count, outcome: z.enum(["completed", "errored", "cancelled"]), purpose: nullableText, effort: nullableText, buffered: z.boolean(), in_flight: z.int().min(1),
  uncached: count, cached: count, output: count, context: count, decode_context: z.number().nonnegative(),
  reasoning: count.optional(), responses: z.int().min(1), visible_span_s: z.number().positive().nullable().optional(),
  ttft_s: seconds.nullable(), decode_tps: z.number().nonnegative().nullable(), total_s: seconds, predicted_total_s: seconds.nullable(),
})
export const speedEndpointSchema = z.object({
  id: count, kind: z.enum(["chat", "decision"]), provider: z.string(), origin: nullableText, model: z.string(), fast: z.boolean(), local: z.boolean(),
  last_used_ms: count, samples: count, status: z.enum(["measured", "stale", "prior", "unknown"]), buffered: z.boolean(), decodes: z.boolean(),
  confidence: z.number().min(0).max(1), effective_samples: z.number().nonnegative(), reference_context: z.number().nonnegative(), reference_reasoning: z.number().nonnegative(),
  theta: speedThetaSchema.nullable(), spread: spreadSchema.nullable(), reasoning_spread: spreadSchema.nullable(), bytes_per_token: z.number().positive(),
  covariance: z.array(z.array(z.number()).length(SPEED_PARAMETERS)).length(SPEED_PARAMETERS).nullable(),
  rates: z.object({ prefill_tps: z.number().nonnegative(), decode_tps: z.number().nonnegative().nullable() }).nullable(), ttft_s: seconds.nullable(),
  bands: speedBandsSchema.nullable(),
})
export const speedReportSchema = z.object({ version: z.literal(1), half_life_days: z.number(), endpoints: z.array(speedEndpointSchema) })
export const speedDetailSchema = z.object({ version: z.literal(1), endpoint: speedEndpointSchema, points: z.array(speedPointSchema).max(500) })
export const speedResetSchema = z.object({ removed: count })

export type SpeedTheta = z.infer<typeof speedThetaSchema>
export type SpeedInterval = z.infer<typeof interval>
export type SpeedBands = z.infer<typeof speedBandsSchema>
export type SpeedPoint = z.infer<typeof speedPointSchema>
export type SpeedEndpoint = z.infer<typeof speedEndpointSchema>
export type SpeedDetailReport = z.infer<typeof speedDetailSchema>

export const speedPath = (node: NodeId) => `${nodePrefix(node)}/manage/speed`
export const speedEndpointPath = (node: NodeId, id: number) => `${speedPath(node)}/endpoints/${id}`

export function speedClient(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  return {
    report: async (node: NodeId, signal?: AbortSignal) => speedReportSchema.parse(await (await send(speedPath(node), { signal })).json()),
    detail: async (node: NodeId, id: number, signal?: AbortSignal) => speedDetailSchema.parse(await (await send(speedEndpointPath(node, id), { signal })).json()),
    reset: async (node: NodeId, id?: number) => {
      const path = id === undefined ? speedPath(node) : speedEndpointPath(node, id)
      return speedResetSchema.parse(await (await send(path, { method: "DELETE" })).json())
    },
  }
}
