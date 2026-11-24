import type { StructuredNotification } from "@/acp/structured"
import { ACTIVE_TASKS, type TaskOutput } from "@/acp/tasks"
import type { ChatSession, LiveTaskOutput } from "@/chat/types"

type Outputs = ChatSession["taskOutputs"]

/** `outputs` once task `output` names printed what it says: kept while the task runs, dropped once it ended. */
export function withTaskOutput(outputs: Outputs, output: TaskOutput): Outputs {
  if (!ACTIVE_TASKS.has(output.state)) return withoutTaskOutput(outputs, output.taskId)
  const { taskId, state: _state, ...live } = output
  return { ...outputs, [taskId]: live }
}

/** `outputs` without task `taskId`, the same object where they hold none of it. */
export function withoutTaskOutput(outputs: Outputs, taskId: string): Outputs {
  if (outputs === undefined || !Object.hasOwn(outputs, taskId)) return outputs
  const { [taskId]: _ended, ...rest } = outputs
  return rest
}

/** What background task `taskId` printed so far, while it runs and the server said. */
export function liveTaskOutput(session: Pick<ChatSession, "taskOutputs">, taskId: string): LiveTaskOutput | null {
  return session.taskOutputs?.[taskId] ?? null
}

/** The running background task the call `toolCallId` of subagent `subagentId`, or of the session itself, moved
 * into or started, with what it printed so far. */
export function liveCallOutput(
  session: Pick<ChatSession, "taskOutputs">, toolCallId: string, subagentId?: string,
): { taskId: string; output: LiveTaskOutput } | null {
  for (const [taskId, output] of Object.entries(session.taskOutputs ?? {})) {
    if (output.toolCallId === toolCallId && output.subagentId === subagentId) return { taskId, output }
  }
  return null
}

/** A `_caudra/task/output` answer as the event a push brings, for the chat to store either the same way. */
export function taskOutputNotification(sessionId: string, output: TaskOutput): StructuredNotification {
  return { sessionId, runId: null, event: { type: "taskOutput", ...output } }
}
