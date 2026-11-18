import { useShallow } from "zustand/react/shallow"

import { WAITS_FOR_CONNECTION, WAITS_FOR_TURN, waitingIn, type OutboxEntry } from "@/chat/outbox"
import { sendsLater, useApp } from "@/store"

export const EDIT_HELD = "Edit"
export const CANCEL_HELD = "Cancel"

export interface HeldPrompts {
  entries: OutboxEntry[]
  /** Why they wait: no connection yet, or the session's run. */
  status: string
  edit: (messageId: string) => void
  cancel: (messageId: string) => void
}

/** The prompts of `sessionId` waiting to go out, oldest first, and what takes them back. */
export function useHeldPrompts(sessionId: string): HeldPrompts {
  const entries = useApp(useShallow((state) => waitingIn(state.outbox, sessionId)))
  const status = useApp((state) => (state.sessions[sessionId]?.readiness === "ready" && !sendsLater(state, sessionId) ? WAITS_FOR_TURN : WAITS_FOR_CONNECTION))
  const edit = useApp((state) => state.editHeld)
  const cancel = useApp((state) => state.cancelHeld)
  return { entries, status, edit, cancel }
}
