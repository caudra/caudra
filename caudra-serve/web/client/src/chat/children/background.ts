import { taskEndWord } from "@/chat/children/session"
import { BACKGROUND_FAILED, BACKGROUND_WHILE_STOPPING, notRunningText } from "@/chat/children/words"
import { sessionFeatures } from "@/chat/machine/selectors"
import { BACKGROUND_FEATURE, type BackgroundAnswer } from "@/orchestration/model"

export function offersBackground(state: Parameters<typeof sessionFeatures>[0], sessionId: string, subagentId: string): boolean {
  const session = state.sessions[sessionId]
  const row = session?.subagents.find((candidate) => candidate.id === subagentId)
  return session?.readiness === "ready" && row?.state === "working" && !row.background && !row.stopping && sessionFeatures(state, sessionId).includes(BACKGROUND_FEATURE)
}

/** What an answer that did not move the child says, or null when it moved. */
export function backgroundAnswerText(answer: BackgroundAnswer): string | null {
  switch (answer.outcome) {
    case "backgrounded":
      return null
    case "cancelling":
      return BACKGROUND_WHILE_STOPPING
    case "not_running": {
      const ended = taskEndWord(answer.status)
      return ended === null ? BACKGROUND_FAILED : notRunningText(ended)
    }
  }
}
