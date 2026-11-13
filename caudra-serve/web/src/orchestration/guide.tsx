import { useReducer, useRef, useState, type ReactNode } from "react"

import { SEND_KEYS, SEND_SHORTCUTS, sendActionOf } from "@/composer/send-keys"
import { Button } from "@/components/ui/button"
import { Textarea } from "@/components/ui/textarea"
import { useApp } from "@/store"
import { errorMessage } from "@/workbench/model"
import { GUIDANCE_SENT, GUIDE_FIELD, REPLACE, REPLACE_CURRENT, SEND_GUIDANCE, guidanceReason, guideTransition, type GuideTarget } from "./model"

export function Guide({
  sessionId,
  task,
  disabled,
  refresh,
  compact = false,
  actions
}: {
  sessionId: string
  task: GuideTarget
  disabled: boolean
  refresh?: () => void
  /** A composer under a conversation: a short field, and no explanation unless guidance is refused. */
  compact?: boolean
  /** Controls beside Send guidance and Replace. */
  actions?: ReactNode
}) {
  const guide = useApp((state) => state.guideTask)
  const [text, setText] = useState("")
  const [state, dispatch] = useReducer(guideTransition, { kind: "editing" })
  const submitting = useRef(false)
  const reason = guidanceReason(task)
  const unavailable = disabled || !!reason
  const busy = state.kind === "sending"
  async function send(interrupt: boolean) {
    if (submitting.current || unavailable) return
    submitting.current = true
    try {
      const result = await guide(sessionId, task.task_id, text, interrupt)
      dispatch({ type: "sent", guidance: result.guidance })
      setText("")
      refresh?.()
    } catch (error) {
      dispatch({ type: "failed", error: errorMessage(error) })
      refresh?.()
    } finally {
      submitting.current = false
    }
  }
  function submit(interrupt: boolean) {
    const event = { type: "submit" as const, text, interrupt }
    const next = guideTransition(state, event)
    dispatch(event)
    if (next.kind === "sending") void send(interrupt)
  }
  return (
    <section className={compact ? "flex flex-col gap-2" : "flex flex-col gap-2 border-t pt-3"} aria-label={GUIDE_FIELD}>
      <label htmlFor={`guidance-${task.task_id}`} className={compact ? "sr-only" : "text-sm font-medium"}>
        {GUIDE_FIELD}
      </label>
      <Textarea
        id={`guidance-${task.task_id}`}
        value={text}
        disabled={unavailable || busy || state.kind === "confirming"}
        className={compact ? "min-h-11 text-base md:text-sm" : "min-h-24 text-base"}
        placeholder="What should this subagent do next?"
        onChange={(event) => {
          setText(event.target.value)
          dispatch({ type: "edit" })
        }}
        onKeyDown={(event) => {
          const action = event.nativeEvent.isComposing ? null : sendActionOf(event)
          if (action === null) return
          event.preventDefault()
          submit(action === "replace")
        }}
      />
      {(reason || !compact) && (
        <p className="text-xs text-muted-foreground">
          {reason ??
            "Send guidance queues your message for the next step. Replace stops the current turn and starts a new one with your message."}
        </p>
      )}
      {state.kind === "confirming" ? (
        <div
          className="flex flex-col gap-2 rounded-md border border-destructive/50 p-3"
          role="group"
          aria-label="Confirm replacement"
        >
          <p className="text-sm">
            Stop this subagent's current turn and replace it? This cannot undo work already done.
          </p>
          <div className="flex flex-wrap gap-2">
            <Button
              className="min-h-11"
              variant="destructive"
              autoFocus
              disabled={unavailable}
              onClick={() => {
                dispatch({ type: "confirm" })
                void send(true)
              }}
            >
              {REPLACE_CURRENT}
            </Button>
            <Button
              className="min-h-11"
              variant="outline"
              onClick={() => dispatch({ type: "cancel" })}
            >
              Keep current turn
            </Button>
          </div>
        </div>
      ) : (
        <div className="flex flex-wrap gap-2">
          <Button
            className="min-h-11"
            disabled={unavailable || busy || !text.trim()}
            onClick={() => submit(false)}
          >
            {busy ? "Sending…" : SEND_GUIDANCE}
          </Button>
          <Button
            className="min-h-11"
            variant="outline"
            disabled={unavailable || busy || !text.trim()}
            title={SEND_KEYS.replace}
            aria-keyshortcuts={SEND_SHORTCUTS.replace}
            onClick={() => submit(true)}
          >
            {REPLACE}
          </Button>
          {actions}
        </div>
      )}
      {state.kind === "editing" && state.error && (
        <p role="alert" className="text-sm text-destructive">
          {state.error}
        </p>
      )}
      {state.kind === "sent" && (
        <p role="status" className="text-sm">
          {state.guidance === "queued"
            ? GUIDANCE_SENT
            : "Replacement accepted."}
        </p>
      )}
    </section>
  )
}
