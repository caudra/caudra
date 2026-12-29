import { useRequestedCommissions } from "@/headless/use-requested-commissions"
import { REMOTE_COMMISSIONS } from "@/watch/presentation"
import { Sticky } from "#web/components/surfaces/sticky"
import { CommissionCard } from "./commission-card"

/** The commissions session `sessionId` asked other agents for, read from the
 * hub, each with the way into its live view. Shows nothing for a session that
 * asked for none. */
export function RemoteCommissions({ sessionId }: { sessionId: string }) {
  const ids = useRequestedCommissions(sessionId)
  if (ids.length === 0) return null
  return (
    <section className="flex min-w-0 flex-col gap-2" aria-label={REMOTE_COMMISSIONS} data-testid="remote-commissions">
      <Sticky className="-mx-3 -my-1 px-3 py-1"><h3 className="text-sm font-medium">{REMOTE_COMMISSIONS}</h3></Sticky>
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
