import { useState } from "react"

import { BTW_TASKS_FEATURE, LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE } from "@/acp/controls"
import { ControlSection, LiveSwitch, RetryNow } from "#web/controls/parts"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { sessionFeatures, useApp } from "@/store"

/** The features each of which shows one of the task controls. */
export const TASK_CONTROL_FEATURES: readonly string[] = [BTW_TASKS_FEATURE, LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE]

/** A side question about a task that does not interrupt it, where the session lists it. */
export function AskAboutTask({ sessionId, taskId, ready }: { sessionId: string; taskId: string; ready: boolean }) {
  const offered = useApp((state) => sessionFeatures(state, sessionId).includes(BTW_TASKS_FEATURE))
  const askBtw = useApp((state) => state.askBtw)
  const setBtwOpen = useApp((state) => state.setBtwOpen)
  const [question, setQuestion] = useState("")
  const text = question.trim()
  if (!offered) return null
  return (
    <ControlSection title="Ask about this task">
      <Textarea
        value={question}
        onChange={(event) => setQuestion(event.target.value)}
        aria-label="Side question about this task"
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
        }}
      >
        Ask
      </Button>
    </ControlSection>
  )
}

/** The native controls that target one task: a side question about it, its
 * model and effort, and its retry wait, each where the session lists it. */
export function TaskControls({ sessionId, taskId, ready }: { sessionId: string; taskId: string; ready: boolean }) {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  return (
    <>
      <AskAboutTask sessionId={sessionId} taskId={taskId} ready={ready} />
      {features.includes(LIVE_SWITCH_FEATURE) && (
        <ControlSection title="Model and effort">
          <LiveSwitch sessionId={sessionId} taskId={taskId} ready={ready} />
        </ControlSection>
      )}
      {features.includes(RETRY_NOW_FEATURE) && (
        <ControlSection title="Retry">
          <RetryNow sessionId={sessionId} taskId={taskId} ready={ready} />
        </ControlSection>
      )}
    </>
  )
}
