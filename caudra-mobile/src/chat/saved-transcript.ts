import { useEffect, useState } from "react"

import { useApp } from "@/store"

/** Shows the transcript the app saved of `sessionId` while nothing shows it yet,
 * and gives when it was saved for as long as it shows, null otherwise. */
export function useSavedTranscript(sessionId: string): number | null {
  const openSavedCopy = useApp((state) => state.openSavedCopy)
  const [opened, setOpened] = useState(false)
  useEffect(() => setOpened(openSavedCopy(sessionId)), [openSavedCopy, sessionId])
  return useApp((state) => (opened && state.sessions[sessionId]?.readiness === "loading" ? (state.savedCopy?.savedAt ?? null) : null))
}
