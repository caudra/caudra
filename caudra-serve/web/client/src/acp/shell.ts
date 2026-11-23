import { RequestError } from "@agentclientprotocol/sdk"
import { z } from "zod"

export const SHELL_STOP = "_caudra/shell/stop"
export const SHELL_BACKGROUND = "_caudra/shell/background"
/** The server stops a running foreground shell command, or moves it to the background, by the call that started it. */
export const SHELL_CONTROL_FEATURE = "shell/control"
const INVALID_REQUEST = -32600

/** A foreground shell command by the call that started it in the conversation of `subagentId`, the session's own when
 * absent. */
export type ShellCall = { toolCallId: string; subagentId?: string }
export const shellControlRequestSchema = z.strictObject({
  sessionId: z.string(),
  toolCallId: z.string(),
  subagentId: z.string().optional(),
})
export const shellStopResultSchema = z.strictObject({})
/** The background task the command runs on once moved. */
export const shellBackgroundResultSchema = z.strictObject({ taskId: z.string() })

/** Why a stop or a move changed nothing: the command already ended, already runs in the background, can never move
 * (a workflow's), or stayed in the foreground because the session took no new background task. */
export const SHELL_CONFLICTS = ["settled", "inBackground", "unmovable", "stayed"] as const
export type ShellConflict = (typeof SHELL_CONFLICTS)[number]
export const shellConflictSchema = z.strictObject({
  code: z.literal(INVALID_REQUEST),
  message: z.string(),
  data: z.strictObject({ details: z.string(), kind: z.enum(SHELL_CONFLICTS) }),
})

/** The conflict a refused stop or move names, `null` for any other failure. */
export function shellConflict(error: unknown): ShellConflict | null {
  if (!(error instanceof RequestError)) return null
  const parsed = shellConflictSchema.safeParse({ code: error.code, message: error.message, data: error.data })
  return parsed.success ? parsed.data.data.kind : null
}
