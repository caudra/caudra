import { SquareTerminalIcon } from "lucide-react"

import type { ChatSession, Holder } from "@/chat/types"
import { Alert, AlertAction, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import { useApp } from "@/store"

export const HELD_DETAIL =
  "It shows what it stored, and takes no prompt here. Quit it there, then open it here to continue."
/** Windows names no process for a held session. */
export const HELD_UNNAMED_DETAIL =
  "Another program, such as a terminal, holds it open. It shows what it stored, and takes no prompt here. Quit it there, then open it here to continue."

export function heldTitle({ pid }: Holder): string {
  return pid === null ? "Open in a terminal" : `Open in a terminal (pid ${pid})`
}

/** Says a session shows read-only because another process holds it, and
 * opens it again once that process let go. */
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
      <AlertDescription>{holder.pid === null ? HELD_UNNAMED_DETAIL : HELD_DETAIL}</AlertDescription>
      <AlertAction>
        <Button size="sm" variant="outline" onClick={retry} data-testid="open-here">
          Open here
        </Button>
      </AlertAction>
    </Alert>
  )
}
