import { ArrowRightLeftIcon, RotateCwIcon } from "lucide-react"

import { LIVE_SWITCH_FEATURE, RETRY_NOW_FEATURE } from "@/acp/controls"
import { NO_PREFILL, shownWait, type Prefill } from "@/chat/prefill"
import { RETRY_NOW_LABEL } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { sessionOn } from "@/nodes/routing"
import { RETRY_NOTE, SEND_AGAIN, SEND_AGAIN_NOTE, SWITCH_MODEL } from "@/status/wait-words"
import { modelsOf, sessionFeatures, sessionNode, useApp } from "@/store"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { ModelChoice } from "#web/composer/pickers"
import { SaidLine } from "#web/controls/parts"
import { useWaitOffer } from "#web/status/request-wait"

interface WaitActionsProps {
  sessionId: string
  /** The subagent whose request waits, or the conversation's own. */
  taskId?: string
  /** The model that runs, which the picker marks. */
  model: string
  prefill?: Prefill
  ready: boolean
}

/** What a reader can do about a slow request or the wait before a failed one is tried again:
 * send it now, or hand it to another model. */
export function WaitActions({ sessionId, taskId, model, prefill = NO_PREFILL, ready }: WaitActionsProps) {
  const offer = useWaitOffer(shownWait(prefill))
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const target = sessionOn(useApp((state) => sessionNode(state, sessionId)), sessionId)
  const catalog = useApp((state) => modelsOf(state, target))
  const retryNow = useApp((state) => state.retryNow)
  const liveSwitch = useApp((state) => state.liveSwitch)
  const { said, pending, run } = useControl()
  const models = features.includes(LIVE_SWITCH_FEATURE) ? catalog : null
  const resends = features.includes(RETRY_NOW_FEATURE)
  if (offer === null || !(models || resends)) return null
  const act = (action: () => Promise<void>) => void run(async () => {
    await action()
    return null
  })
  const button = { type: "button", variant: "outline", size: "sm", className: "bg-background", disabled: !ready || pending } as const
  return (
    <Notice
      tone={offer === "retry" ? "warning" : "info"}
      data-testid="wait-actions"
      action={
        <>
          {resends && (
            <Button {...button} onClick={() => act(() => retryNow(sessionId, taskId))}>
              <RotateCwIcon aria-hidden />
              {offer === "retry" ? RETRY_NOW_LABEL : SEND_AGAIN}
            </Button>
          )}
          {models && (
            <ModelChoice
              target={target}
              catalog={models}
              value={model}
              disabled={!ready || pending}
              choose={(id) => act(() => liveSwitch(sessionId, { ...(taskId === undefined ? {} : { taskId }), model: id }))}
              trigger={
                <Button {...button}>
                  <ArrowRightLeftIcon aria-hidden />
                  {SWITCH_MODEL}
                </Button>
              }
            />
          )}
        </>
      }
    >
      {offer === "retry" ? RETRY_NOTE : SEND_AGAIN_NOTE}
      <SaidLine said={said} />
    </Notice>
  )
}
