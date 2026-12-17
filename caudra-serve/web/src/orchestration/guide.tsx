import { ReplaceIcon, XIcon } from "lucide-react"
import { useLayoutEffect, useReducer, useRef, useState } from "react"

import { sendActionOf } from "@/composer/send-keys"
import { GUIDANCE_RETURNED_TEXT, RETURNED_SEPARATOR } from "@/composer/task-lanes"
import { GuideSendButton } from "#web/composer/send-button"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { controlsOf, returnedOf, useApp } from "@/store"
import { errorMessage } from "@/lib/error-message"
import { GuidanceTray } from "./guidance-tray"
import { CONFIRM_REPLACE, GUIDANCE_SENT, GUIDE_FIELD, GUIDE_PLACEHOLDER, KEEP_TURN, REPLACE_CURRENT, REPLACEMENT_ACCEPTED, guideTransition } from "@/orchestration/model"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"

const CONFIRM_REPLACEMENT = "Confirm replacement"

/** The composer docked under a subagent's conversation: guidance for its next
 * step, Replace… behind a confirm step, the guidance it still holds, and
 * guidance it gave back. While `reason` says why it cannot guide, the field
 * stays and that one line replaces the rest. */
export function Guide({ sessionId, taskId, reason, draft }: { sessionId: string; taskId: string; reason: string | null; draft?: { text: string } }) {
  const guide = useApp((state) => state.guideTask)
  const returned = useApp((state) => returnedOf(state, sessionId, taskId))
  const ended = useApp((state) => controlsOf(state, sessionId).endedTasks[taskId] === true)
  const takeReturnedGuidance = useApp((state) => state.takeReturnedGuidance)
  const [text, setText] = useState(draft?.text ?? "")
  useLayoutEffect(() => {
    if (draft) draft.text = text
  }, [text, draft])
  const [restored, setRestored] = useState(false)
  const [state, dispatch] = useReducer(guideTransition, { kind: "editing" })
  const submitting = useRef(false)
  const field = useRef<HTMLTextAreaElement>(null)
  const unavailable = reason !== null
  const busy = state.kind === "sending"
  const confirming = state.kind === "confirming"
  useLayoutEffect(() => {
    if (!returned?.length || ended || unavailable) return
    const back = takeReturnedGuidance(sessionId, taskId)
    if (back === null) return
    setText((current) => (current.trim() ? `${current}${RETURNED_SEPARATOR}${back}` : back))
    setRestored(true)
  }, [returned, ended, unavailable, takeReturnedGuidance, sessionId, taskId])
  async function send(interrupt: boolean) {
    if (submitting.current || unavailable) return
    submitting.current = true
    try {
      const result = await guide(sessionId, taskId, text, interrupt)
      dispatch({ type: "sent", guidance: result.guidance })
      setText("")
      setRestored(false)
    } catch (error) {
      dispatch({ type: "failed", error: errorMessage(error) })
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
    <section className="composer" aria-label={GUIDE_FIELD} data-testid="child-composer" data-keyboard-surface>
      <GuidanceTray sessionId={sessionId} taskId={taskId} ready={!unavailable} returnFocus={() => moveKeyboardTo(field.current)} />
      {confirming && (
        <div className="mx-2 mt-2 flex flex-col gap-2 rounded-md border border-destructive/50 p-3" role="group" aria-label={CONFIRM_REPLACEMENT}>
          <p className="text-sm">{CONFIRM_REPLACE}</p>
          <div className="flex flex-wrap gap-2">
            <Button
              className="min-h-11 md:min-h-8"
              variant="destructive"
              autoFocus
              disabled={unavailable}
              onClick={() => {
                dispatch({ type: "confirm" })
                void send(true)
              }}
            >
              <ReplaceIcon />
              {REPLACE_CURRENT}
            </Button>
            <Button className="min-h-11 md:min-h-8" variant="outline" onClick={() => dispatch({ type: "cancel" })}>
              <XIcon />
              {KEEP_TURN}
            </Button>
          </div>
        </div>
      )}
      <form
        className="composer-form"
        onSubmit={(event) => {
          event.preventDefault()
          submit(false)
        }}
      >
        <div className="composer-editor">
          <div className="composer-field">
            <Textarea
              ref={field}
              value={text}
              rows={1}
              aria-label={GUIDE_FIELD}
              disabled={unavailable || busy || confirming}
              className="composer-input child-composer-input border-0 bg-transparent p-1 shadow-none focus-visible:ring-0"
              placeholder={GUIDE_PLACEHOLDER}
              enterKeyHint="send"
              onChange={(event) => {
                setText(event.target.value)
                setRestored(false)
                dispatch({ type: "edit" })
              }}
              onKeyDown={(event) => {
                const action = event.nativeEvent.isComposing ? null : sendActionOf(event)
                if (action === null) return
                event.preventDefault()
                submit(action === "replace")
              }}
            />
          </div>
          <div className="composer-primary @max-[30rem]:[&_button[type=submit]>span]:sr-only">
            <GuideSendButton disabled={unavailable || busy || confirming || !text.trim()} sending={busy} replace={() => submit(true)} />
          </div>
        </div>
        <div className="mt-1 text-xs [overflow-wrap:anywhere] empty:hidden">
          {reason !== null ? (
            <p className="text-muted-foreground" data-testid="child-composer-reason">
              {reason}
            </p>
          ) : state.kind === "editing" && state.error ? (
            <p role="alert" className="text-destructive">
              {state.error}
            </p>
          ) : restored ? (
            <p role="status" data-testid="guidance-returned">
              {GUIDANCE_RETURNED_TEXT}
            </p>
          ) : (
            state.kind === "sent" && <p role="status">{state.guidance === "queued" ? GUIDANCE_SENT : REPLACEMENT_ACCEPTED}</p>
          )}
        </div>
      </form>
    </section>
  )
}
