import { useCallback, useContext, useEffect, useState } from "react"

import { callSite, sameSite, SHOW_IN_CHAT, type CallSite, type CallTarget } from "@/chat/reveal"
import { StoreContext, useApp } from "@/store"
import { ShowCallInChat, type ChatSheet } from "~/chat/sheets"
import { useSession } from "~/chat/use-session"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

/** The call site the conversation `lane` of `sessionId`, the session's own when null, scrolls to, and how to say it did. */
export function useChatReveal(sessionId: string, lane: string | null): { site: CallSite | undefined; revealed: () => void } {
  const site = useApp((state) => {
    const revealing = state.chatReveal[sessionId]
    return revealing === undefined || "reopen" in revealing || revealing.lane !== lane ? undefined : revealing
  })
  const revealedInChat = useApp((state) => state.revealedInChat)
  const revealed = useCallback(() => revealedInChat(sessionId), [revealedInChat, sessionId])
  return { site, revealed }
}

/** Shows a call in the chat of `sessionId`: closes the sheet over it, or opens the child's conversation that holds
 * the call, and only then tells the store, so the sheets' own opening and closing never forget the call. */
export function useShowCall(sessionId: string, setSheet: (sheet: ChatSheet | null) => void): (site: CallSite) => void {
  const store = useContext(StoreContext)!
  const [shown, show] = useState<CallSite | null>(null)
  useEffect(() => {
    if (shown === null) return
    store.getState().showCallInChat(sessionId, shown, false)
    show(null)
  }, [store, sessionId, shown])
  return useCallback(
    (site: CallSite) => {
      setSheet(site.lane === null ? null : { kind: "child", subagentId: site.lane })
      show(site)
    },
    [setSheet]
  )
}

/** Scrolls the chat to the call that started what a sheet shows, where the session knows where it is. */
export function ShowInChatButton({ sessionId, target, testID }: { sessionId: string; target: CallTarget; testID: string }) {
  const site = useSession(sessionId, (session) => (session === undefined ? null : callSite(session, target)), sameSite)
  const show = useContext(ShowCallInChat)
  if (site === null) return null
  return <IconButton testID={testID} icon={icons.showInChat} label={SHOW_IN_CHAT} onPress={() => show(site)} />
}
