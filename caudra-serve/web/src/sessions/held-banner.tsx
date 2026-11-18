import { SquareTerminalIcon } from "lucide-react"

import type { ChatSession, Holder } from "@/chat/types"
import { Alert, AlertAction, AlertDescription, AlertTitle } from "#web/components/ui/alert"
import { Button } from "#web/components/ui/button"
import {
  HELD_DETAIL,
  heldTitle,
  KEEP_WAITING,
  MOVE_TO_SERVER,
  MOVE_TO_SERVER_NOW,
  OPEN_HERE,
  STOP_AND_MOVE,
  TAKE_OVER_DETAIL,
  TAKE_OVER_NOW_QUESTION,
  TAKING_OVER,
  useTakeOver,
} from "@/headless/held-session"
import { useApp } from "@/store"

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
          {OPEN_HERE}
        </Button>
      </AlertAction>
    </Alert>
  )
}

function TakeOver({ sessionId }: { sessionId: string }) {
  const { asking, waiting, error, ask, cancel, start } = useTakeOver(sessionId)
  return (
    <div className="mt-2 flex flex-col gap-2">
      {asking ? (
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-foreground">{TAKE_OVER_NOW_QUESTION}</span>
          <Button size="sm" variant="destructive" onClick={() => start("now")} data-testid="confirm-take-over-now">
            {STOP_AND_MOVE}
          </Button>
          <Button size="sm" variant="outline" onClick={cancel} data-testid="cancel-take-over-now">
            {KEEP_WAITING}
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
            onClick={ask}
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
