import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { z } from "zod"
import { structuredEventNotificationSchema } from "@/acp/structured"

export const BTW_FEATURE = "btw"
export const BTW_ASK = "_caudra/btw/ask"
export const BTW_CANCEL = "_caudra/btw/cancel"
export const BTW_STARTED = "_caudra/btw/started"
export const BTW_UPDATE = "_caudra/btw/update"
export const BTW_ENDED = "_caudra/btw/ended"

const count = z.number().int().nonnegative()
/** A native owner also names the run a stop takes, the thread, the task the
 * thread reads, who asked, and whether it clarifies a question form. */
const aside = {
  sessionId: z.string(),
  asideId: z.string(),
  runId: count.optional(),
  threadId: count.optional(),
  taskId: z.string().optional(),
  controller: z.object({ id: z.string(), label: z.string() }).optional(),
  clarifying: z.boolean().optional()
}
/** A question of the waiting form as a suggestion may answer it: the labels a pick may name,
 * whether it takes more than one, and whether it takes a typed answer instead. */
export const suggestQuestionSchema = z.object({
  labels: z.array(z.string()),
  multiple: z.boolean(),
  typed: z.boolean()
})
export const summaryTargetSchema = z.enum(["chat", "plan"])
export const btwAskSchema = z.object({
  sessionId: z.string(),
  question: z.string(),
  catchUp: z.object({ focus: z.string().optional() }).optional(),
  newThread: z.boolean().optional(),
  clarify: z.object({ context: z.string(), questions: z.array(suggestQuestionSchema).optional() }).optional(),
  summarize: z.object({ target: summaryTargetSchema }).optional(),
  suggest: z.boolean().optional()
})
/** The server's reading of a suggested answer, checked against the form's labels. `question`
 * counts from 1 in the form's order. */
export const suggestionSchema = z.object({
  answers: z.array(
    z.object({
      question: count.min(1),
      pick: z.array(z.string()),
      custom: z.string().optional(),
      why: z.string().optional()
    })
  )
})
/** A native owner names the run answering, which a stop must name. */
export const btwAskedSchema = z.object({ asideId: z.string(), runId: count.optional() })
export const btwCancelledSchema = z.object({ cancelled: z.boolean() })
const toolStatusSchema = z.enum(["running", "completed", "failed"])
export const btwUpdateSchema = z.discriminatedUnion("type", [
  z.object({ ...aside, type: z.literal("event"), notification: structuredEventNotificationSchema }),
  z.object({
    ...aside,
    type: z.literal("session"),
    update: z.looseObject({
      sessionUpdate: z.enum(["agent_message_chunk", "agent_thought_chunk", "tool_call", "tool_call_update"])
    }).transform((update) => update as SessionUpdate)
  }),
  z.object({ ...aside, type: z.literal("text"), text: z.string() }),
  z.object({ ...aside, type: z.literal("thinking"), text: z.string() }),
  z.object({
    ...aside,
    type: z.literal("tool"),
    toolCallId: z.string(),
    tool: z.string(),
    status: toolStatusSchema,
    summary: z.string().optional()
  })
])
export const btwEndedSchema = z.object({
  ...aside,
  outcome: z.enum(["answered", "cancelled", "failed"]),
  answer: z.string().optional(),
  error: z.string().optional(),
  suggestion: suggestionSchema.optional()
})

export const btwStartedSchema = z.object({ ...aside, question: z.string() })
export const btwNotificationSchema = z.discriminatedUnion("method", [
  z.object({ method: z.literal(BTW_STARTED), params: btwStartedSchema }),
  z.object({ method: z.literal(BTW_UPDATE), params: btwUpdateSchema }),
  z.object({ method: z.literal(BTW_ENDED), params: btwEndedSchema })
])

export type BtwUpdate = z.infer<typeof btwUpdateSchema>
export type BtwEnded = z.infer<typeof btwEndedSchema>
export type BtwStarted = z.infer<typeof btwStartedSchema>
export type BtwAsked = z.infer<typeof btwAskedSchema>
export type SuggestQuestion = z.infer<typeof suggestQuestionSchema>
export type SummaryTarget = z.infer<typeof summaryTargetSchema>
export type Suggestion = z.infer<typeof suggestionSchema>
/** What an ask asks besides a typed question: the canned catch-up, a summary of the thread,
 * or answers suggested to these questions of the form its `clarify` describes. */
export type BtwPurpose = { catchUp: { focus?: string } } | { summarize: { target: SummaryTarget } } | { suggest: SuggestQuestion[] }
