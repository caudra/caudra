import { z } from "zod"

export const TASK_METHODS = ["_caudra/task/backgrounded", "_caudra/task/completed"] as const
/** The states of a task that has not ended. */
export const ACTIVE_TASKS: ReadonlySet<string> = new Set(["queued", "running", "cancelling"])
export const taskReportSchema = z.object({
  sessionId: z.string(),
  taskId: z.string(),
  toolCallId: z.string().optional(),
  command: z.string().optional(),
  cwd: z.string().nullable().optional(),
  state: z.string().optional(),
  exitCode: z.number().int().nullable().optional(),
  signal: z.number().int().nullable().optional(),
  output: z.string().optional(),
  truncated: z.boolean().optional(),
  outputTotalBytes: z.number().int().nonnegative().optional()
})
export type TaskReport = z.infer<typeof taskReportSchema>

export const TASK_OUTPUT = "_caudra/task/output"
/** The server pushes a running background shell's output as `taskOutput` events and answers `_caudra/task/output`. */
export const TASK_OUTPUT_FEATURE = "task/output"
const count = z.number().int().nonnegative()
/** The last bytes a background shell printed so far, of `bytes` in all, and the call that started it. */
export const taskOutputSchema = z.strictObject({
  taskId: z.string(),
  invocationId: z.string(),
  toolCallId: z.string(),
  subagentId: z.string().optional(),
  state: z.string(),
  tail: z.string(),
  bytes: count,
  lines: count.optional(),
})
export type TaskOutput = z.infer<typeof taskOutputSchema>
/** Names a background shell by its task, or by the call that started it in the conversation of `subagentId`, the
 * session's own when absent. `invocationId` refuses a read once the task ran again. */
export type TaskOutputTarget = { taskId: string; invocationId?: string } | { toolCallId: string; subagentId?: string }
export const taskOutputRequestSchema = z.union([
  z.strictObject({ sessionId: z.string(), taskId: z.string(), invocationId: z.string().optional() }),
  z.strictObject({ sessionId: z.string(), toolCallId: z.string(), subagentId: z.string().optional() }),
])
