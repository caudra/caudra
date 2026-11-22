import { useState } from "react"

import { BTW_TASKS_FEATURE } from "@/acp/controls"
import { ControlSection } from "#web/controls/parts"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { sessionFeatures, useApp } from "@/store"

export const ASK_ABOUT_TASK = "Ask about this task"
export const ASK_FIELD = "Side question about this task"

/** Whether the session takes side questions about its tasks. */
export function useAsksAboutTasks(sessionId: string): boolean {
  return useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
}

/** A side question about task `taskId` that does not interrupt it, which
 * opens the side panel to its answer. `asked` runs once it is sent. */
export function AskAboutTaskField({ sessionId, taskId, ready, asked }: { sessionId: string; taskId: string; ready: boolean; asked?: () => void }) {
  const askBtw = useApp((state) => state.askBtw)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const [question, setQuestion] = useState("")
  const text = question.trim()
  return (
    <>
      <Textarea
        value={question}
        onChange={(event) => setQuestion(event.target.value)}
        aria-label={ASK_FIELD}
        placeholder="Ask without interrupting it"
        className="text-base md:text-sm"
      />
      <Button
        type="button"
        variant="outline"
        className="min-h-11 self-start"
        disabled={!ready || !text}
        onClick={() => {
          setQuestion("")
          setBtwOpen(sessionId)
          void askBtw(sessionId, text, taskId)
          asked?.()
        }}
      >
        Ask
      </Button>
    </>
  )
}

/** A side question about a task, where the session lists it. */
export function AskAboutTask({ sessionId, taskId, ready }: { sessionId: string; taskId: string; ready: boolean }) {
  if (!useAsksAboutTasks(sessionId)) return null
  return (
    <ControlSection title={ASK_ABOUT_TASK}>
      <AskAboutTaskField sessionId={sessionId} taskId={taskId} ready={ready} />
    </ControlSection>
  )
}
