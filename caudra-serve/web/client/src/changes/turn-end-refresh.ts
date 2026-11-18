import { useEffect, useRef } from "react"

import { CHANGES_FEATURE } from "@/acp/changes"
import { promptMessageId } from "@/chat/timeline"
import { sessionFeatures, useApp } from "@/store"

/** Reads again what the turn the prompt `promptKey` started changed, once it ends. */
export function useTurnEndRefresh(sessionId: string, promptKey: string | null, running: boolean) {
  const supported = useApp((state) => sessionFeatures(state, sessionId).includes(CHANGES_FEATURE))
  const refreshTurnChanges = useApp((state) => state.refreshTurnChanges)
  const ran = useRef(running)
  const messageId = promptKey === null ? null : promptMessageId(promptKey)
  useEffect(() => {
    if (supported && messageId && ran.current && !running)
      void refreshTurnChanges(sessionId, messageId)
    ran.current = running
  }, [supported, running, sessionId, messageId, refreshTurnChanges])
}
