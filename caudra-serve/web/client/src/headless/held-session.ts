import { useState } from "react"

import type { Holder, TakeOverWhen } from "@/chat/types"
import { errorMessage } from "@/lib/error-message"
import { useApp } from "@/store"

export const HELD_DETAIL = "Close the session in that process, then open it here to continue."
export const TAKE_OVER_DETAIL =
  "This TUI is not serving the session here. Move it to the server to continue here once its turn ends, or move it now to stop the turn. The TUI closes its tab."
export const TAKE_OVER_NOW_QUESTION = "Stop the turn running in the terminal, with its subagents, and move the session to the server now?"
export const MOVE_TO_SERVER = "Move to server"
export const MOVE_TO_SERVER_NOW = "Move to server now"
export const STOP_AND_MOVE = "Stop and move"
export const KEEP_WAITING = "Keep waiting"
export const OPEN_HERE = "Open here"
export const TAKING_OVER: Record<TakeOverWhen, string> = {
  idle: "Waiting for the terminal to finish its turn and let go…",
  now: "Stopping the terminal's turn…",
}
const HOLDER_NAMES: Record<Holder["kind"], string> = {
  tui: "a TUI",
  headless: "a headless process",
  server: "a server",
  process: "another process",
}

export function heldTitle({ pid, kind }: Holder): string {
  return `Open in ${HOLDER_NAMES[kind]}${pid === null ? "" : ` (pid ${pid})`}`
}

export interface TakeOver {
  /** Move now waits for the person to confirm that it stops the turn. */
  asking: boolean
  /** The move under way, until the server answers. */
  waiting: TakeOverWhen | null
  /** Why the holder kept the session, until the next move. */
  error: string | null
  ask: () => void
  cancel: () => void
  start: (when: TakeOverWhen) => void
}

/** Moves `sessionId` to the server once the holder's turn ends, or now,
 * which asks first; the wait while the holder lets go, and why it kept the
 * session. */
export function useTakeOver(sessionId: string): TakeOver {
  const takeOver = useApp((state) => state.takeOver)
  const [asking, setAsking] = useState(false)
  const [waiting, setWaiting] = useState<TakeOverWhen | null>(null)
  const [error, setError] = useState<string | null>(null)
  const start = (when: TakeOverWhen) => {
    setAsking(false)
    setWaiting(when)
    setError(null)
    takeOver(sessionId, when)
      .catch((refusal: unknown) => setError(errorMessage(refusal)))
      .finally(() => setWaiting(null))
  }
  return { asking, waiting, error, ask: () => setAsking(true), cancel: () => setAsking(false), start }
}
