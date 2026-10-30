import { SquareTerminalIcon } from "lucide-react"
import { useState } from "react"

import type { ChatSession, Holder, TakeOverWhen } from "@/chat/types"
import { Alert, AlertAction, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"

export const HELD_DETAIL =
  "It shows what the terminal does as it happens, and takes no prompt here. Quit it there, then open it here to continue."
/** For a holder that recorded no process ID, such as an older Caudra. */
export const HELD_UNNAMED_DETAIL =
  "Another program, such as a terminal, holds it open. It shows what that program does as it happens, and takes no prompt here. Quit it there, then open it here to continue."
export const TAKE_OVER_DETAIL =
  "It shows what the terminal does as it happens, and takes no prompt here. Take it over to continue here: the terminal closes its tab once the current turn ends."
export const TAKE_OVER_NOW_QUESTION = "Stop the turn running in the terminal and take the session over now?"
export const TAKING_OVER: Record<TakeOverWhen, string> = {
  idle: "Waiting for the terminal to finish its turn and let go…",
  now: "Stopping the terminal's turn…",
}
export const RELEASED_TITLE = "No longer open in a terminal"
export const RELEASED_DETAIL = "The terminal let go of it. Open it here to continue."

export function heldTitle({ pid }: Holder): string {
  return pid === null ? "Open in a terminal" : `Open in a terminal (pid ${pid})`
}

function detail(holder: Holder): string {
  if (holder.takeOver) {
    return TAKE_OVER_DETAIL
  }
  return holder.pid === null ? HELD_UNNAMED_DETAIL : HELD_DETAIL
}

/** Says a session shows read-only because another process holds it, and
 * opens it again once that process let go, or asks a terminal holding it to
 * let go. */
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
      <AlertTitle>{session.released ? RELEASED_TITLE : heldTitle(holder)}</AlertTitle>
      <AlertDescription>
        {session.released ? RELEASED_DETAIL : detail(holder)}
        {!session.released && holder.takeOver && <TakeOver sessionId={session.id} />}
      </AlertDescription>
      <AlertAction>
        <Button size="sm" variant="outline" onClick={retry} data-testid="open-here">
          Open here
        </Button>
      </AlertAction>
    </Alert>
  )
}

/** Take over once the terminal's turn ends, or now, which asks first; the
 * wait while the terminal lets go, and why it kept the session. */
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
            Stop and take over
          </Button>
          <Button size="sm" variant="outline" onClick={() => setAsking(false)} data-testid="cancel-take-over-now">
            Keep waiting
          </Button>
        </div>
      ) : (
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" disabled={waiting !== null} onClick={() => start("idle")} data-testid="take-over">
            Take over
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={waiting !== null}
            onClick={() => setAsking(true)}
            data-testid="take-over-now"
          >
            Take over now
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
