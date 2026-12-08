import { toast } from "sonner"

import type { Context } from "@/composer/draft"
import { useApp } from "@/store"
import { OPEN_A_SESSION } from "#web/integrations/change-requests/add-to-chat"
import { useOpenSession, usePanel } from "#web/router"

export const OPEN_CHAT = "Open chat"

export function addedToChat(label: string): string {
  return `Added ${label} to the chat`
}

/** Adds a context from an app's pages to the composer of the session the workspace behind them shows. `add` is null
 * while no session is open, and `unavailable` then says why. Every Add to chat on the app pages goes through here. */
export function useAddAppContext(): { add: ((context: Context) => void) | null; unavailable: string | null } {
  const { sessionId } = usePanel()
  const addContext = useApp((state) => state.addContext)
  const openSession = useOpenSession()
  if (sessionId === null) return { add: null, unavailable: OPEN_A_SESSION }
  const add = (context: Context) => {
    if (!addContext(sessionId, context)) return
    toast.success(addedToChat(context.label), { action: { label: OPEN_CHAT, onClick: () => openSession(sessionId) } })
  }
  return { add, unavailable: null }
}
