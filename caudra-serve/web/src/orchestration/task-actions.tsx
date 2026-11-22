import { ArrowDownToLineIcon, CpuIcon, RotateCwIcon } from "lucide-react"
import { useState, type ReactNode } from "react"

import { LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE } from "@/acp/controls"
import { backgroundAnswerText, offersBackground } from "@/chat/children/background"
import { BACKGROUND_CHILD, BACKGROUND_FAILED, BACKGROUNDING_CHILD } from "@/chat/children/words"
import { RETRY_NOW_LABEL, RETRYING_NOW_TEXT } from "@/controls/model"
import { useControl, type Said } from "@/headless/use-control"
import type { RowAction } from "#web/components/surfaces/list-card"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { LiveSwitch } from "#web/controls/parts"
import { sessionFeatures, useApp } from "@/store"

export const TASK_MENU = "Task actions"
export const SWITCH_MODEL = "Model and effort"
const SWITCH_MODEL_DETAIL = "For this subagent's next request."

/** What the menu of a subagent's details offers: moving it to the background,
 * ending its retry wait, and switching its model, each where the session can.
 * `said` is what the last of them answered, and `dialog` the model switch. */
export function useTaskActions(sessionId: string, taskId: string, ready: boolean): { actions: RowAction[]; said: Said; dialog: ReactNode } {
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const offered = useApp((state) => offersBackground(state, sessionId, taskId))
  const backgrounding = useApp((state) => state.sessions[sessionId]?.subagents.find((row) => row.id === taskId)?.backgrounding === true)
  const backgroundChild = useApp((state) => state.backgroundChild)
  const retryNow = useApp((state) => state.retryNow)
  const { said, pending, run } = useControl()
  const [switching, setSwitching] = useState(false)
  const actions: RowAction[] = []
  if (offered && ready)
    actions.push({
      label: backgrounding ? BACKGROUNDING_CHILD : BACKGROUND_CHILD,
      icon: ArrowDownToLineIcon,
      disabled: backgrounding || pending,
      onSelect: () =>
        void run(async () => {
          const answer = await backgroundChild(sessionId, taskId).catch((cause: unknown) => {
            throw cause instanceof Error ? cause : new Error(BACKGROUND_FAILED)
          })
          return answer === null ? null : backgroundAnswerText(answer)
        }),
    })
  if (features.includes(RETRY_NOW_FEATURE))
    actions.push({
      label: RETRY_NOW_LABEL,
      icon: RotateCwIcon,
      disabled: !ready || pending,
      onSelect: () =>
        void run(async () => {
          await retryNow(sessionId, taskId)
          return RETRYING_NOW_TEXT
        }),
    })
  if (features.includes(LIVE_SWITCH_FEATURE)) actions.push({ label: SWITCH_MODEL, icon: CpuIcon, disabled: !ready, movesFocus: true, onSelect: () => setSwitching(true) })
  const dialog = (
    <Dialog open={switching} onOpenChange={setSwitching}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{SWITCH_MODEL}</DialogTitle>
          <DialogDescription>{SWITCH_MODEL_DETAIL}</DialogDescription>
        </DialogHeader>
        <DialogBody>
          <LiveSwitch sessionId={sessionId} taskId={taskId} ready={ready} />
        </DialogBody>
      </DialogContent>
    </Dialog>
  )
  return { actions, said, dialog }
}
