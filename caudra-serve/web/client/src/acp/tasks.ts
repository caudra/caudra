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
