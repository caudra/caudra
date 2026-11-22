import { z } from "zod"

export const TOKENS_ESTIMATE_FEATURE = "tokens/estimate"
export const TOKENS_ESTIMATE = "_caudra/tokens/estimate"

const count = z.number().int().nonnegative()

/** What each item of a `_caudra/tokens/estimate` would add to the session's
 * context, null for one the agent reads elsewhere, and their sum. */
export const tokenEstimateSchema = z.object({
  tokens: z.array(count.nullable()),
  total: count
})
export type TokenEstimate = z.infer<typeof tokenEstimateSchema>
