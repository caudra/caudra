import { useContext, useState } from "react"

import { CardContext } from "@/chat/cards"
import { Button } from "@/components/ui/button"
import { actionFailed } from "@/sessions/session-row"
import { StoreContext } from "@/store"

export function ForkButton({ messageKey }: { messageKey: string }) {
  const store = useContext(StoreContext)
  const { sessionId: id } = useContext(CardContext)
  const [busy, setBusy] = useState(false)
  if (!store || !id) return null
  const messageId = messageKey.startsWith("user:") ? messageKey.slice("user:".length) : null
  return (
    <Button
      size="sm"
      variant="ghost"
      className="mt-1 px-1 text-xs text-muted-foreground"
      disabled={!id || !messageId || busy}
      title={
        messageId ? "Start a new session before this prompt" : "Available once the prompt is saved"
      }
      onClick={() => {
        if (!id || !messageId) return
        setBusy(true)
        void store
          .getState()
          .forkSession(id, messageId)
          .catch(actionFailed)
          .finally(() => setBusy(false))
      }}
    >
      {busy ? "Forking…" : "Fork from here"}
    </Button>
  )
}
