import { useCallback, useState, type ReactNode } from "react"

import { EFFORT_OPTION, MODEL_OPTION } from "@/acp/wire"
import { failure, optionChoices } from "#web/controls/model"
import { Button } from "#web/components/ui/button"
import { controlsOf, useApp } from "@/store"

export const SWITCHED_TEXT = "Switched. The next request uses it."
export const RETRYING_NOW_TEXT = "Retrying now."
const KEEP = ""
const MS_PER_SECOND = 1000

type Said = { text: string; failed: boolean } | null

/** Runs one control at a time and keeps what it said: its result, or the
 * owner's refusal in its own words. */
export function useControl() {
  const [said, setSaid] = useState<Said>(null)
  const [pending, setPending] = useState(false)
  const run = useCallback(async (action: () => Promise<string | null>) => {
    setPending(true)
    try {
      const text = await action()
      setSaid(text === null ? null : { text, failed: false })
    } catch (error) {
      setSaid({ text: failure(error), failed: true })
    } finally {
      setPending(false)
    }
  }, [])
  return { said, pending, run }
}

export function SaidLine({ said }: { said: Said }) {
  if (said === null) return null
  return (
    <p className={`text-xs ${said.failed ? "text-destructive" : "text-muted-foreground"}`} role={said.failed ? "alert" : "status"}>
      {said.text}
    </p>
  )
}

export function ControlSection({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2 border-t px-4 py-3" aria-label={title}>
      <h3 className="text-sm font-medium">{title}</h3>
      {children}
    </section>
  )
}

export const SELECT_STYLE = "h-11 min-w-0 flex-1 rounded-lg border bg-background px-2 text-base md:text-sm"

/** Changes the model or effort of the conversation, or of task `taskId`,
 * while it runs. */
export function LiveSwitch({ sessionId, taskId, ready }: { sessionId: string; taskId?: string; ready: boolean }) {
  const options = useApp((state) => state.sessions[sessionId]?.configOptions ?? [])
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
          Now {settings.model}
          {settings.thinking !== null && ` · ${settings.thinking}`}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <select className={SELECT_STYLE} aria-label="Switch model" value={model} onChange={(event) => setModel(event.target.value)}>
          <option value={KEEP}>Keep the model</option>
          {models.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.name}
            </option>
          ))}
        </select>
        <select className={SELECT_STYLE} aria-label="Switch effort" value={thinking} onChange={(event) => setThinking(event.target.value)}>
          <option value={KEEP}>Keep the effort</option>
          {efforts.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.name}
            </option>
          ))}
        </select>
      </div>
      <Button
        type="button"
        variant="outline"
        className="min-h-11 self-start"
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
        Switch now
      </Button>
      <SaidLine said={said} />
    </div>
  )
}

/** Ends the wait before a failed request is tried again, for the
 * conversation or for task `taskId`. */
export function RetryNow({ sessionId, taskId, ready }: { sessionId: string; taskId?: string; ready: boolean }) {
  const retry = useApp((state) => (taskId === undefined ? controlsOf(state, sessionId).runtime.retry : null))
  const retryNow = useApp((state) => state.retryNow)
  const { said, pending, run } = useControl()
  return (
    <div className="flex flex-col gap-2">
      {retry !== null && (
        <p className="text-xs text-muted-foreground" data-testid="retry-wait">
          Attempt {retry.attempt} failed: {retry.message}. Trying again in {Math.ceil(retry.delayMs / MS_PER_SECOND)}s.
        </p>
      )}
      <Button
        type="button"
        variant="outline"
        className="min-h-11 self-start"
        disabled={!ready || pending}
        onClick={() =>
          void run(async () => {
            await retryNow(sessionId, taskId)
            return RETRYING_NOW_TEXT
          })
        }
      >
        Retry now
      </Button>
      <SaidLine said={said} />
    </div>
  )
}
