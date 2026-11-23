import { LocateFixedIcon } from "lucide-react"

import { callSite, sameSite, SHOW_IN_CHAT, type CallTarget } from "@/chat/reveal"
import { useParent } from "#web/chat/children/source"
import type { SideViewMode } from "#web/components/surfaces/side-view"
import { Button } from "#web/components/ui/button"
import { useApp } from "@/store"

/** Scrolls the chat to the call that started what a side view shows, where
 * the session knows where it is. A view beside the conversation stays open,
 * one over it or a sheet closes first, and a call in a child's conversation
 * opens that conversation in the view. */
export function ShowInChat({ sessionId, target, mode, testId }: { sessionId: string; target: CallTarget; mode: SideViewMode; testId: string }) {
  const site = useParent((session) => (session === undefined ? null : callSite(session, target)), sameSite)
  const showCallInChat = useApp((state) => state.showCallInChat)
  if (site === null) return null
  return (
    <Button
      type="button"
      variant="ghost"
      size="icon-sm"
      className="pointer-coarse:size-11"
      aria-label={SHOW_IN_CHAT}
      title={SHOW_IN_CHAT}
      data-testid={testId}
      onClick={() => showCallInChat(sessionId, site, mode === "split")}
    >
      <LocateFixedIcon aria-hidden />
    </Button>
  )
}
