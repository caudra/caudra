import { useEffect } from "react"
import type { z } from "zod"

import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import type { peerCommissionSchema } from "@/acp/structured"
import { assigneeOn, latestNote, STATE_LABELS, UNTRUSTED } from "@/inbox/model"
import { useApp } from "@/store"
import { placeOf } from "@/watch/machine"

type PeerCommission = z.infer<typeof peerCommissionSchema>

/** Commission `id` as a chat shows it: who works on it and where, its state,
 * the latest word on it, and the way into its live view. The hub's copy,
 * once read, stands in for the one a tool `saw`. */
export function CommissionCard({ id, saw, notes = [] }: { id: string; saw?: PeerCommission; notes?: readonly { body: string }[] }) {
  const view = useApp((state) => state.commissionViews[id])
  const listing = useApp((state) => state.nodeListing)
  const readCommission = useApp((state) => state.readCommission)
  const watchCommission = useApp((state) => state.watchCommission)
  const unread = view === undefined
  useEffect(() => {
    if (unread) readCommission(id).catch(() => undefined)
  }, [unread, readCommission, id])
  const state = view?.state ?? saw?.state
  const assignee = view ? assigneeOn(view, placeOf(view, listing).machine) : saw?.assignee
  const note = view ? latestNote(view) : saw ? latestNote({ ...saw, notes }) : null
  return (
    <section className="flex flex-col gap-1 rounded border p-2" data-testid="commission-card" data-state={state}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="font-medium break-all" data-testid="commission-assignee">
          {assignee}
        </span>
        {state && <Badge variant="secondary">{STATE_LABELS[state]}</Badge>}
      </div>
      <p className="font-mono text-xs text-muted-foreground">
        {id} · {UNTRUSTED}
      </p>
      {note && (
        <p className="line-clamp-3 break-words whitespace-pre-wrap" data-testid="commission-latest">
          {note}
        </p>
      )}
      {(view?.live ?? saw?.live) && (
        <Button size="sm" variant="outline" className="self-start" onClick={() => watchCommission(id)} data-testid="watch-commission">
          Watch
        </Button>
      )}
    </section>
  )
}
