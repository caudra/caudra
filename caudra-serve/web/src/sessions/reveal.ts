import { useRouter } from "@tanstack/react-router"

import type { OpenTarget } from "@/chat/machine/messages"
import type { ChatTarget } from "@/chat/reveal"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { saveLayout } from "#web/lib/layout"
import { useApp } from "@/store"

const TASKS_PANEL = "tasks"

/** Shows `session`'s chat at `target`, and beside it on a wide screen the
 * Tasks panel at the background task a shell target runs as. */
export function useRevealInChat(): (session: OpenTarget, target: ChatTarget) => void {
  const revealInChat = useApp((state) => state.revealInChat)
  const router = useRouter({ warn: false })
  const phone = usePhoneLayout()
  return (session, target) => {
    revealInChat(session, target)
    const task = target.kind === "shell" ? target.shell?.task : undefined
    if (phone || task === undefined || !router) return
    saveLayout(localStorage, session.id, { panel: TASKS_PANEL })
    void router.navigate({ to: "/sessions/$sessionId", params: { sessionId: session.id }, search: { panel: TASKS_PANEL, task } })
  }
}
