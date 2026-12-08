import { toast } from "sonner"

import type { Context } from "@/composer/draft"
import { useApp } from "@/store"
import { OPEN_A_SESSION } from "#web/integrations/change-requests/add-to-chat"
import { useOpenSession, usePanel } from "#web/router"

export const OPEN_CHAT = "Open chat"

export function addedToChat(label: string): string {
  return `Added ${label} to the chat`
}

/** Adds a context from an app's pages to the composer of the session the workspace behind them shows, and says
 * whether it did. While no session is open, `unavailable` says why and `add` says it too. Every Add to chat on the
 * app pages goes through here. */
export function useAddAppContext(): { add: (context: Context) => boolean; unavailable: string | null } {
  const { sessionId } = usePanel()
  const addContext = useApp((state) => state.addContext)
  const openSession = useOpenSession()
  const add = (context: Context) => {
    if (sessionId === null) {
      toast.error(OPEN_A_SESSION)
      return false
    }
    if (!addContext(sessionId, context)) return false
    toast.success(addedToChat(context.label), { action: { label: OPEN_CHAT, onClick: () => openSession(sessionId) } })
    return true
  }
  return { add, unavailable: sessionId === null ? OPEN_A_SESSION : null }
}
