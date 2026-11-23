import { MessageCircleQuestionIcon, SquareIcon } from "lucide-react"
import { useState } from "react"

import { childMenuLabel } from "#web/chat/subagent-card"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { RowMenu, type RowAction } from "#web/components/surfaces/list-card"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { SaidLine } from "#web/controls/parts"
import { ASK_ABOUT_TASK, AskAboutTaskField, useAsksAboutTasks } from "#web/controls/task-controls"
import { offered, useTaskActions } from "#web/orchestration/task-actions"
import { useControl } from "@/headless/use-control"
import type { Subagent } from "@/chat/types"
import { controlsOf, useApp } from "@/store"
import { ASK_DETAIL, STOP_CHILD, STOP_FAILED, STOP_KEEPS, STOPPING_CHILD } from "@/chat/children/words"

/** The ⋯ menu in a child's head, for its current run only: moving it to the
 * background, stopping it once the reader confirms, its retry wait while it
 * waits to retry, its model and effort, and a side question about it, each
 * where the session offers it. `actionable` is false for a past run, a child
 * that ended, or a session this page cannot change; a side question then
 * still asks while the session is `ready`. What an action answered shows under the head. */
export function ChildHeadMenu({ sessionId, subagent, actionable, ready }: { sessionId: string; subagent: Subagent; actionable: boolean; ready: boolean }) {
  const retrying = useApp((state) => subagent.childSessionId !== undefined && controlsOf(state, subagent.childSessionId).runtime.retry !== null)
  const stopChild = useApp((state) => state.stopChild)
  const asks = useAsksAboutTasks(sessionId)
  const task = useTaskActions(sessionId, subagent.id, actionable, retrying)
  const stopped = useControl()
  const [confirming, setConfirming] = useState(false)
  const [asking, setAsking] = useState(false)
  const stopping = subagent.stopping === true
  const stop: RowAction | null = actionable
    ? { label: stopping ? STOPPING_CHILD : STOP_CHILD, icon: SquareIcon, destructive: true, disabled: stopping || stopped.pending, movesFocus: true, onSelect: () => setConfirming(true), testId: "stop-child" }
    : null
  const ask: RowAction | null = asks && ready ? { label: ASK_ABOUT_TASK, icon: MessageCircleQuestionIcon, movesFocus: true, onSelect: () => setAsking(true) } : null
  const actions = offered(actionable && !subagent.background ? task.background : null, stop, actionable ? task.retryNow : null, actionable ? task.switchModel : null, ask)
  const confirmStop = () =>
    void stopped.run(async () => {
      await stopChild(sessionId, subagent.id, "subagent").catch((cause: unknown) => {
        throw cause instanceof Error ? cause : new Error(STOP_FAILED)
      })
      return null
    })
  return (
    <>
      {actions.length > 0 && <RowMenu label={childMenuLabel(subagent.label || subagent.id)} actions={actions} testId="child-view-menu" />}
      <ConfirmAction open={confirming} onOpenChange={setConfirming} title={`${STOP_CHILD}?`} detail={STOP_KEEPS.subagent} confirm={STOP_CHILD} onConfirm={confirmStop} testId="confirm-stop-child" />
      {task.dialog}
      <Dialog open={asking} onOpenChange={setAsking}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>{ASK_ABOUT_TASK}</DialogTitle>
            <DialogDescription>{ASK_DETAIL}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-2">
            <AskAboutTaskField sessionId={sessionId} taskId={subagent.id} ready={ready} asked={() => setAsking(false)} />
          </DialogBody>
        </DialogContent>
      </Dialog>
      <div className="child-said empty:hidden">
        <SaidLine said={stopped.said} />
        <SaidLine said={task.said} />
      </div>
    </>
  )
}
