import { ArrowDownToLineIcon } from "lucide-react"
import type { ComponentProps } from "react"

import type { RowAction } from "#web/components/surfaces/list-card"
import { Button } from "#web/components/ui/button"
import { backgroundAnswerText, offersBackground } from "@/chat/children/background"
import { useApp } from "@/store"

import { BACKGROUND_CHILD, BACKGROUND_FAILED, BACKGROUNDING_CHILD } from "@/chat/children/words"

/** The move of a running subagent out of the turn waiting on it, as a menu
 * action, where its session can; null where it cannot. `say` gets what the
 * answer or the refusal said, and null as it asks. */
export function useBackgroundAction(sessionId: string | undefined, subagentId: string, say: (text: string | null) => void): RowAction | null {
  const shown = useApp((state) => sessionId !== undefined && offersBackground(state, sessionId, subagentId))
  const asking = useApp((state) => sessionId !== undefined && state.sessions[sessionId]?.subagents.find((row) => row.id === subagentId)?.backgrounding === true)
  const backgroundChild = useApp((state) => state.backgroundChild)
  if (!shown || sessionId === undefined) return null
  return {
    label: asking ? BACKGROUNDING_CHILD : BACKGROUND_CHILD,
    icon: ArrowDownToLineIcon,
    disabled: asking,
    testId: "background-child",
    onSelect: () => {
      say(null)
      backgroundChild(sessionId, subagentId)
        .then((answer) => {
          if (answer !== null) say(backgroundAnswerText(answer))
        })
        .catch((failure: unknown) => say(failure instanceof Error ? failure.message : BACKGROUND_FAILED))
    },
  }
}

/** The move to the background as a button of its own. */
export function BackgroundChild({
  sessionId,
  subagentId,
  say,
  ...look
}: { sessionId: string; subagentId: string; say: (text: string | null) => void } & Pick<ComponentProps<typeof Button>, "className" | "size">) {
  const action = useBackgroundAction(sessionId, subagentId, say)
  if (action === null) return null
  return (
    <Button type="button" variant="outline" {...look} disabled={action.disabled} onClick={action.onSelect}>
      {action.label}
    </Button>
  )
}
