import { useContext, useState } from "react"

import { CardContext } from "@/chat/cards"
import { Button } from "@/components/ui/button"
import { actionFailed } from "@/sessions/session-row"
import { FORK_FEATURE } from "@/acp/composer"
import { machineReachable, sessionNode, StoreContext, useApp, withheld } from "@/store"

export function ForkButton({ messageKey }: { messageKey: string }) {
  const store = useContext(StoreContext)
  const { sessionId: id } = useContext(CardContext)
  if (!store || !id) return null
  return <Fork id={id} messageKey={messageKey} />
}

function Fork({ id, messageKey }: { id: string; messageKey: string }) {
  const forkSession = useApp((state) => state.forkSession)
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
        void forkSession(id, messageId)
          .catch(actionFailed)
          .finally(() => setBusy(false))
      }}
    >
      {busy ? "Forking…" : "Fork from here"}
    </Button>
  )
}
