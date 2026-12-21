import { useShallow } from "zustand/react/shallow"

import { PROMPT_RETRY_FEATURE } from "@/acp/meta"
import { WAITS_FOR_CONNECTION, WAITS_FOR_TURN, waitingIn, type OutboxEntry } from "@/chat/outbox"
import { sessionTarget } from "@/nodes/routing"
import { linkEndedText, sendsLater, sessionFeatures, useApp } from "@/store"

export const EDIT_HELD = "Edit"
export const CANCEL_HELD = "Cancel"
export const RESEND_HELD = "Resend"
export const MAY_HAVE_BEEN_SENT = "May have been sent before the connection dropped. Resend it only if it did not arrive."

export interface HeldPrompts {
  entries: OutboxEntry[]
  /** Why they wait: no connection yet, or the session's run. */
  status: string
  /** Whether `entry` waits for the person, since it may have reached a session that could run it twice. */
  unsure: (entry: OutboxEntry) => boolean
  /** Why the last change to them did not happen, while it stands. */
  error: string | null
  edit: (messageId: string) => void
  cancel: (messageId: string) => void
  resend: (messageId: string) => void
}

/** The prompts of `sessionId` waiting to go out, oldest first, and what takes them back. */
export function useHeldPrompts(sessionId: string): HeldPrompts {
  const entries = useApp(useShallow((state) => waitingIn(state.outbox, sessionId)))
  const status = useApp((state) => {
    const ended = linkEndedText(state, sessionTarget(state, sessionId))
    if (ended) return ended
    const session = state.sessions[sessionId]
    if (session?.readiness === "held") return "Another process holds this session."
    if (session?.readiness === "failed" && session.failure) return session.failure
    return session?.readiness === "ready" && !sendsLater(state, sessionId) ? WAITS_FOR_TURN : WAITS_FOR_CONNECTION
  })
  const retries = useApp((state) => sessionFeatures(state, sessionId).includes(PROMPT_RETRY_FEATURE))
  const error = useApp((state) => state.outboxError)
  const edit = useApp((state) => state.editHeld)
  const cancel = useApp((state) => state.cancelHeld)
  const resend = useApp((state) => state.resendHeld)
  return { entries, status, unsure: (entry) => entry.uncertain === true && !retries, error, edit, cancel, resend }
}
