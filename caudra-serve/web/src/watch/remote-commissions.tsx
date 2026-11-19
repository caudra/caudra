import { useEffect, useState } from "react"

import { itemsOf } from "@/chat/reducer"
import { usePicked, useSessionTranscript } from "@/chat/transcript"
import { useApp } from "@/store"
import { requestedIn, sameRequested } from "@/watch/requested"
import { CommissionCard } from "./commission-card"

export const REMOTE_COMMISSIONS = "Remote commissions"

/** The commissions session `sessionId` asked other agents for, read from the
 * hub, each with the way into its live view. Shows nothing for a session that
 * asked for none. */
export function RemoteCommissions({ sessionId }: { sessionId: string }) {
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
    return () => {
      current = false
    }
  }, [readCommissionsOf, requested])
  const ids = [...new Set([...listed, ...requested.ids])]
  if (ids.length === 0) return null
  return (
    <section className="flex min-w-0 flex-col gap-2" aria-label={REMOTE_COMMISSIONS} data-testid="remote-commissions">
      <h3 className="text-sm font-medium">{REMOTE_COMMISSIONS}</h3>
      <ul className="flex flex-col gap-2 text-sm">
        {ids.map((id) => (
          <li key={id}>
            <CommissionCard id={id} />
          </li>
        ))}
      </ul>
    </section>
  )
}
