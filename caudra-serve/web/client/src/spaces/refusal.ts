import { z } from "zod"

/** One use of a tool that limits block, its scope written as in a permission rule: `shell` and `git push *`. */
export const blockedCallSchema = z.object({ tool: z.string(), scope: z.string() })
export type BlockedCall = z.infer<typeof blockedCallSchema>

export const periodSchema = z.enum(["day", "week", "month"])
export type Period = z.infer<typeof periodSchema>

export const budgetSchema = z.object({ usd: z.number().optional(), tokens: z.number().optional(), per: periodSchema })
export type Budget = z.infer<typeof budgetSchema>

export const limitPartSchema = z.union([
  z.enum(["tool", "website", "provider_account", "profile", "skill", "mcp_server", "connection", "repository"]),
  z.object({ model: z.enum(["chat", "decision", "embedding", "image"]) }),
])
export type LimitPart = z.infer<typeof limitPartSchema>

/** Whose limits refused: those of a space, a task or an agent. */
const levelOwnerSchema = z.union([
  z.object({ space: z.object({ id: z.string(), name: z.string() }) }),
  z.object({ task: z.string() }),
  z.object({ agent: z.string() }),
])
export type LevelOwner = z.infer<typeof levelOwnerSchema>

/** Why the limits of a session refused something. */
export const refusalSchema = z.discriminatedUnion("refusal", [
  /** `reads` says of a refused command that it only reads. */
  z.object({ refusal: z.literal("blocked"), part: limitPartSchema, item: z.string(), by: levelOwnerSchema, reads: z.boolean().optional() }),
  z.object({ refusal: z.literal("blocked_call"), call: blockedCallSchema, by: levelOwnerSchema }),
  /** A command that does more than read, where commands may only read. */
  z.object({ refusal: z.literal("not_read_only"), by: levelOwnerSchema }),
  z.object({ refusal: z.literal("outside_projects"), by: levelOwnerSchema }),
  z.object({ refusal: z.literal("unnamed"), part: limitPartSchema, by: levelOwnerSchema }),
  z.object({ refusal: z.literal("paused"), by: levelOwnerSchema }),
  z.object({ refusal: z.literal("spent"), by: levelOwnerSchema, budget: budgetSchema, next: z.string() }),
  z.object({ refusal: z.literal("unpriced"), by: levelOwnerSchema, model: z.string() }),
  z.object({ refusal: z.literal("gone") }),
  z.object({ refusal: z.literal("unreadable"), error: z.string() }),
])
export type Refusal = z.infer<typeof refusalSchema>
