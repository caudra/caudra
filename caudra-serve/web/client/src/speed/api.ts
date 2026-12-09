import { z } from "zod"

import { signedIn } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const count = z.int().nonnegative()
const seconds = z.number().nonnegative()
const nullableText = z.string().nullable()

export const speedThetaSchema = z.object({
  overhead: seconds, prefill: seconds, prefill_context: seconds, cached: seconds, decode: seconds, decode_context: seconds,
})
export const speedPointSchema = z.object({
  at_ms: count, outcome: z.enum(["completed", "errored", "cancelled"]), purpose: nullableText, effort: nullableText, buffered: z.boolean(), in_flight: z.int().min(1),
  uncached: count, cached: count, output: count, context: count,
  ttft_s: seconds.nullable(), decode_tps: z.number().nonnegative().nullable(), total_s: seconds, predicted_total_s: seconds.nullable(),
})
export const speedEndpointSchema = z.object({
  id: count, kind: z.enum(["chat", "decision"]), provider: z.string(), origin: nullableText, model: z.string(), fast: z.boolean(), local: z.boolean(),
  last_used_ms: count, samples: count, status: z.enum(["measured", "stale", "prior", "unknown"]), buffered: z.boolean(), decodes: z.boolean(),
  confidence: z.number().min(0).max(1), effective_samples: z.number().nonnegative(), reference_context: z.number().nonnegative(),
  theta: speedThetaSchema.nullable(), spread: z.object({ p10: z.number(), p90: z.number() }).nullable(), points: z.array(speedPointSchema).max(500),
})
export const speedReportSchema = z.object({ version: z.literal(1), half_life_days: z.number(), endpoints: z.array(speedEndpointSchema) })
export const speedResetSchema = z.object({ removed: count })

export type SpeedTheta = z.infer<typeof speedThetaSchema>
export type SpeedPoint = z.infer<typeof speedPointSchema>
export type SpeedEndpoint = z.infer<typeof speedEndpointSchema>

export const speedPath = (node: NodeId) => `${nodePrefix(node)}/manage/speed`

export function speedClient(fetch: Fetch, storage: TokenStorage) {
  const send = signedIn(fetch, storage)
  return {
    report: async (node: NodeId, signal?: AbortSignal) => speedReportSchema.parse(await (await send(speedPath(node), { signal })).json()),
    reset: async (node: NodeId, id?: number) => {
      const path = id === undefined ? speedPath(node) : `${speedPath(node)}/endpoints/${id}`
      return speedResetSchema.parse(await (await send(path, { method: "DELETE" })).json())
    },
  }
}
