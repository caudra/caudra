import { useEffect, useState } from "react"

import { itemsOf } from "@/chat/reducer"
import { usePicked, useSessionTranscript } from "@/chat/transcript"
import { useApp } from "@/store"
import { requestedIn, sameRequested } from "@/watch/requested"

/** The hub's list plus commissions a session requested since it was read. */
export function useRequestedCommissions(sessionId: string): string[] {
  const transcript = useSessionTranscript(sessionId)
  const requested = usePicked(transcript, (shown) => requestedIn(itemsOf(shown)), sameRequested)
  const readCommissionsOf = useApp((state) => state.readCommissionsOf)
  const [listed, setListed] = useState<string[]>([])
  useEffect(() => {
    if (requested.requester === null) return
    let current = true
    readCommissionsOf(requested.requester).then(
      (ids) => current && setListed(ids),
      () => undefined
    )
    return () => { current = false }
  }, [readCommissionsOf, requested])
  return [...new Set([...listed, ...requested.ids])]
}
