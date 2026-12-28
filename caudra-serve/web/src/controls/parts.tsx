import { ArrowRightLeftIcon, RotateCwIcon, type LucideIcon } from "lucide-react"
import { useState, type ReactNode } from "react"

import { EFFORT_OPTION, MODEL_OPTION } from "@/acp/wire"
import type { ChatSession } from "@/chat/types"
import { optionChoices, RETRY_NOW_LABEL, RETRYING_NOW_TEXT, retryWaitText, SWITCH_NOW, SWITCHED_TEXT } from "@/controls/model"
import { useControl, type Said } from "@/headless/use-control"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { controlsOf, useApp } from "@/store"

const KEEP = ""
const NO_OPTIONS: ChatSession["configOptions"] = []

export function SaidLine({ said }: { said: Said }) {
  if (said === null) return null
  return (
    <p className={`text-xs ${said.failed ? "text-destructive" : "text-muted-foreground"}`} role={said.failed ? "alert" : "status"}>
      {said.text}
    </p>
  )
}

export function ControlSection({ icon: Icon, title, action, children }: { icon?: LucideIcon; title: string; action?: ReactNode; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2.5 border-t px-4 py-3" aria-label={title}>
      <div className="flex min-h-7 items-center justify-between gap-2">
        <h3 className="flex items-center gap-2 text-sm font-medium">
          {Icon && <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />}
          {title}
        </h3>
        {action}
      </div>
      {children}
    </section>
  )
}

export const SELECT_STYLE = "h-9 max-md:h-11 pointer-coarse:h-11 min-w-0 flex-1 rounded-lg border bg-background px-2 text-base md:text-sm"

/** Changes the model or effort of the conversation, or of task `taskId`,
 * while it runs. */
export function LiveSwitch({ sessionId, taskId, ready }: { sessionId: string; taskId?: string; ready: boolean }) {
  const options = useApp((state) => state.sessions[sessionId]?.configOptions ?? NO_OPTIONS)
  const settings = useApp((state) => (taskId === undefined ? controlsOf(state, sessionId).runtime.settings : null))
  const liveSwitch = useApp((state) => state.liveSwitch)
  const [model, setModel] = useState(KEEP)
  const [thinking, setThinking] = useState(KEEP)
  const { said, pending, run } = useControl()
  const models = optionChoices(options, MODEL_OPTION)
  const efforts = optionChoices(options, EFFORT_OPTION)
  return (
    <div className="flex flex-col gap-2">
      {settings !== null && (
        <p className="text-xs text-muted-foreground">
          Now <span className="font-medium text-foreground">{settings.model}</span>
          {settings.thinking !== null && ` · ${settings.thinking}`}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <select className={`${SELECT_STYLE} basis-36`} aria-label="Switch model" value={model} onChange={(event) => setModel(event.target.value)}>
          <option value={KEEP}>Keep the model</option>
          {models.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.name}
            </option>
          ))}
        </select>
        <select className={`${SELECT_STYLE} basis-36`} aria-label="Switch effort" value={thinking} onChange={(event) => setThinking(event.target.value)}>
          <option value={KEEP}>Keep the effort</option>
          {efforts.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.name}
            </option>
          ))}
        </select>
        <Button
          type="button"
          variant="outline"
          size="lg"
          disabled={!ready || pending || (model === KEEP && thinking === KEEP)}
          onClick={() =>
            void run(async () => {
              await liveSwitch(sessionId, {
                ...(taskId === undefined ? {} : { taskId }),
                ...(model === KEEP ? {} : { model }),
                ...(thinking === KEEP ? {} : { thinking }),
              })
              return SWITCHED_TEXT
            })
          }
        >
          <ArrowRightLeftIcon aria-hidden />
          {SWITCH_NOW}
        </Button>
      </div>
      <SaidLine said={said} />
    </div>
  )
}

/** Ends the wait before a failed request is tried again, for the
 * conversation or for task `taskId`. The conversation's wait shows as a
 * notice that holds the button. */
export function RetryNow({ sessionId, taskId, ready }: { sessionId: string; taskId?: string; ready: boolean }) {
  const retry = useApp((state) => (taskId === undefined ? controlsOf(state, sessionId).runtime.retry : null))
  const retryNow = useApp((state) => state.retryNow)
  const { said, pending, run } = useControl()
  const button = (
    <Button
      type="button"
      variant="outline"
      size={retry === null ? "lg" : "sm"}
      className={retry === null ? "self-start" : "bg-background"}
      disabled={!ready || pending}
      onClick={() =>
        void run(async () => {
          await retryNow(sessionId, taskId)
          return RETRYING_NOW_TEXT
        })
      }
    >
      <RotateCwIcon aria-hidden />
      {RETRY_NOW_LABEL}
    </Button>
  )
  return (
    <div className="flex flex-col gap-2">
      {retry === null ? button : (
        <Notice tone="warning" action={button} data-testid="retry-wait">
          {retryWaitText(retry)}
        </Notice>
      )}
      <SaidLine said={said} />
    </div>
  )
}
