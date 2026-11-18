import type { ComponentProps } from "react"

import { Button } from "#web/components/ui/button"
import { BACKGROUND_FEATURE, type BackgroundAnswer } from "@/orchestration/model"
import { sessionFeatures, useApp, type AppState } from "@/store"

import { taskEndWord } from "@/chat/children/session"
import { BACKGROUND_CHILD, BACKGROUND_FAILED, BACKGROUND_WHILE_STOPPING, BACKGROUNDING_CHILD, notRunningText } from "@/chat/children/words"

/** Whether `sessionId` offers to move its child `subagentId` to the
 * background: the session takes requests and lists the feature, and the
 * child works, in its turn, with no stop asked. */
function offered(state: AppState, sessionId: string, subagentId: string): boolean {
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

/** Moves a running subagent out of the turn waiting on it, where its session
 * can. `say` gets what the answer or the refusal said, and null as it asks. */
export function BackgroundChild({
  sessionId,
  subagentId,
  say,
  ...look
}: { sessionId: string; subagentId: string; say: (text: string | null) => void } & Pick<ComponentProps<typeof Button>, "className" | "size">) {
  const shown = useApp((state) => offered(state, sessionId, subagentId))
  const asking = useApp((state) => state.sessions[sessionId]?.subagents.find((row) => row.id === subagentId)?.backgrounding === true)
  const backgroundChild = useApp((state) => state.backgroundChild)
  if (!shown) return null
  const move = () => {
    say(null)
    backgroundChild(sessionId, subagentId)
      .then((answer) => {
        if (answer !== null) say(backgroundAnswerText(answer))
      })
      .catch((failure: unknown) => say(failure instanceof Error ? failure.message : BACKGROUND_FAILED))
  }
  return (
    <Button type="button" variant="outline" {...look} disabled={asking} onClick={move}>
      {asking ? BACKGROUNDING_CHILD : BACKGROUND_CHILD}
    </Button>
  )
}
