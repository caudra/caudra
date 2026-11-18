import { SquareTerminalIcon } from "lucide-react"
import { useState } from "react"

import type { ChatSession, Holder, TakeOverWhen } from "@/chat/types"
import { Alert, AlertAction, AlertDescription, AlertTitle } from "#web/components/ui/alert"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"

export const HELD_DETAIL = "Close the session in that process, then open it here to continue."
export const TAKE_OVER_DETAIL =
  "This TUI is not serving the session here. Move it to the server to continue here once its turn ends, or move it now to stop the turn. The TUI closes its tab."
export const TAKE_OVER_NOW_QUESTION = "Stop the turn running in the terminal and move the session to the server now?"
export const MOVE_TO_SERVER = "Move to server"
export const MOVE_TO_SERVER_NOW = "Move to server now"
export const STOP_AND_MOVE = "Stop and move"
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

export function HeldBanner({ session, holder }: { session: ChatSession; holder: Holder }) {
  const open = useApp((state) => state.open)
  const retry = () => {
    if (session.cwd !== null) {
      open({ id: session.id, cwd: session.cwd, title: session.title })
    }
  }
  return (
    <Alert data-testid="held-banner">
      <SquareTerminalIcon />
      <AlertTitle>{heldTitle(holder)}</AlertTitle>
      <AlertDescription>
        {holder.takeOver ? TAKE_OVER_DETAIL : HELD_DETAIL}
        {holder.takeOver && <TakeOver sessionId={session.id} />}
      </AlertDescription>
      <AlertAction>
        <Button size="sm" variant="outline" onClick={retry} data-testid="open-here">
          Open here
        </Button>
      </AlertAction>
    </Alert>
  )
}

/** Move to the server once the terminal's turn ends, or now, which asks
 * first; the wait while the terminal lets go, and why it kept the session. */
function TakeOver({ sessionId }: { sessionId: string }) {
  const takeOver = useApp((state) => state.takeOver)
  const [asking, setAsking] = useState(false)
  const [waiting, setWaiting] = useState<TakeOverWhen | null>(null)
  const [error, setError] = useState<string | null>(null)
  const start = (when: TakeOverWhen) => {
    setAsking(false)
    setWaiting(when)
    setError(null)
    takeOver(sessionId, when)
      .catch((refusal: unknown) => setError(refusal instanceof Error ? refusal.message : String(refusal)))
      .finally(() => setWaiting(null))
  }
  return (
    <div className="mt-2 flex flex-col gap-2">
      {asking ? (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-foreground">{TAKE_OVER_NOW_QUESTION}</span>
          <Button size="sm" variant="destructive" onClick={() => start("now")} data-testid="confirm-take-over-now">
            {STOP_AND_MOVE}
          </Button>
          <Button size="sm" variant="outline" onClick={() => setAsking(false)} data-testid="cancel-take-over-now">
            Keep waiting
          </Button>
        </div>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" disabled={waiting !== null} onClick={() => start("idle")} data-testid="take-over">
            {MOVE_TO_SERVER}
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={waiting !== null}
            onClick={() => setAsking(true)}
            data-testid="take-over-now"
          >
            {MOVE_TO_SERVER_NOW}
          </Button>
        </div>
      )}
      {waiting !== null && (
        <p role="status" data-testid="take-over-progress">
          {TAKING_OVER[waiting]}
        </p>
      )}
      {error !== null && (
        <p className="text-destructive" data-testid="take-over-error">
          {error}
        </p>
      )}
    </div>
  )
}
