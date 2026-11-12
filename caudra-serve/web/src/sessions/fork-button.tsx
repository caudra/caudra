import { XIcon } from "lucide-react"
import { useContext, useState } from "react"

import { CenterContext } from "@/center/context"
import { Button } from "@/components/ui/button"
import { actionFailed } from "@/sessions/session-row"
import { FORK_FEATURE } from "@/acp/composer"
import { controlsOf, machineReachable, sessionNode, useApp, withheld } from "@/store"

export const FORK_LABEL = "Fork from here"
const FORKING = "Forking…"
const USER_KEY = "user:"

/** Starting a new session from before the prompt `messageKey`: only from a
 * saved prompt's id, never from the id this page gave a prompt it sent. */
export function useFork(sessionId: string, messageKey: string) {
  const forkSession = useApp((state) => state.forkSession)
  const flat = useContext(CenterContext)?.flat ?? false
  const reachable = useApp((state) => machineReachable(state, sessionNode(state, sessionId), sessionId))
  const hidden = useApp((state) => withheld(state, sessionId, FORK_FEATURE))
  const [busy, setBusy] = useState(false)
  const messageId = messageKey.startsWith(USER_KEY) ? messageKey.slice(USER_KEY.length) : null
  return {
    shown: !hidden,
    ready: messageId !== null && !busy && reachable,
    label: busy ? FORKING : FORK_LABEL,
    title: messageId ? "Start a new session before this prompt" : "Available once the prompt is saved",
    fork: () => {
      if (!messageId) return
      setBusy(true)
      void forkSession(sessionId, messageId, flat ? "tab" : undefined)
        .catch(actionFailed)
        .finally(() => setBusy(false))
    },
  }
}

/** What the owner warned of when it forked this session, until dismissed. */
export function ForkWarning({ sessionId }: { sessionId: string }) {
  const warning = useApp((state) => controlsOf(state, sessionId).forkWarning)
  const patchControls = useApp((state) => state.patchControls)
  if (warning === null) return null
  return (
    <div className="flex items-start gap-2 px-3 pt-2 text-xs" role="status" data-testid="fork-warning">
      <p className="min-w-0 flex-1 text-muted-foreground">{warning}</p>
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className="size-11 shrink-0"
        aria-label="Dismiss fork warning"
        onClick={() => patchControls(sessionId, { forkWarning: null })}
      >
        <XIcon />
      </Button>
    </div>
  )
}
