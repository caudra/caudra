import { XIcon } from "lucide-react"
import { useContext, useState } from "react"

import { CenterContext } from "@/center/context"
import { CardContext } from "@/chat/cards"
import { Button } from "@/components/ui/button"
import { actionFailed } from "@/sessions/session-row"
import { FORK_FEATURE } from "@/acp/composer"
import { controlsOf, machineReachable, sessionNode, StoreContext, useApp, withheld } from "@/store"

export function ForkButton({ messageKey }: { messageKey: string }) {
  const store = useContext(StoreContext)
  const { sessionId: id } = useContext(CardContext)
  if (!store || !id) return null
  return <Fork id={id} messageKey={messageKey} />
}

function Fork({ id, messageKey }: { id: string; messageKey: string }) {
  const forkSession = useApp((state) => state.forkSession)
  const flat = useContext(CenterContext)?.flat ?? false
  const reachable = useApp((state) => machineReachable(state, sessionNode(state, id), id))
  const hidden = useApp((state) => withheld(state, id, FORK_FEATURE))
  const [busy, setBusy] = useState(false)
  const messageId = messageKey.startsWith("user:") ? messageKey.slice("user:".length) : null
  if (hidden) return null
  return (
    <Button
      size="sm"
      variant="ghost"
      className="mt-1 px-1 text-xs text-muted-foreground"
      disabled={!messageId || busy || !reachable}
      title={
        messageId ? "Start a new session before this prompt" : "Available once the prompt is saved"
      }
      onClick={() => {
        if (!messageId) return
        setBusy(true)
        void forkSession(id, messageId, flat ? "tab" : undefined)
          .catch(actionFailed)
          .finally(() => setBusy(false))
      }}
    >
      {busy ? "Forking…" : "Fork from here"}
    </Button>
  )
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
