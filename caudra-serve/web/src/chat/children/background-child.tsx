import type { ComponentProps } from "react"

import { Button } from "#web/components/ui/button"
import { backgroundAnswerText, offersBackground } from "@/chat/children/background"
import { useApp } from "@/store"

import { BACKGROUND_CHILD, BACKGROUND_FAILED, BACKGROUNDING_CHILD } from "@/chat/children/words"

/** Moves a running subagent out of the turn waiting on it, where its session
 * can. `say` gets what the answer or the refusal said, and null as it asks. */
export function BackgroundChild({
  sessionId,
  subagentId,
  say,
  ...look
}: { sessionId: string; subagentId: string; say: (text: string | null) => void } & Pick<ComponentProps<typeof Button>, "className" | "size">) {
  const shown = useApp((state) => offersBackground(state, sessionId, subagentId))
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
