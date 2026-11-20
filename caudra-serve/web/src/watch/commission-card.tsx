import { lazy, Suspense, useEffect } from "react"
import type { z } from "zod"

import { Details } from "#web/chat/tools/bodies/kit"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import type { peerCommissionSchema } from "@/acp/structured"
import { assigneeOn, latestNote, STATE_LABELS, UNTRUSTED } from "@/inbox/model"
import { useApp } from "@/store"
import { placeOf } from "@/watch/machine"
import { WATCH } from "@/watch/presentation"

const InlineWork = lazy(() => import("./inline-work"))

export const LIVE_WORK = "Live work"

type PeerCommission = z.infer<typeof peerCommissionSchema>

/** Commission `id` as a chat shows it: who works on it and where, its state,
 * the latest word on it, and the ways into its live work. The hub's copy,
 * read again while the card shows, stands in for the one a tool `saw`. */
export function CommissionCard({ id, saw, notes = [] }: { id: string; saw?: PeerCommission; notes?: readonly { body: string }[] }) {
  const view = useApp((state) => state.commissionViews[id])
  const listing = useApp((state) => state.nodeListing)
  const showCommission = useApp((state) => state.showCommission)
  const watchCommission = useApp((state) => state.watchCommission)
  useEffect(() => showCommission(id), [showCommission, id])
  const state = view?.state ?? saw?.state
  const assignee = view ? assigneeOn(view, placeOf(view, listing).machine) : saw?.assignee
  const note = view ? latestNote(view) : saw ? latestNote({ ...saw, notes }) : null
  const live = view?.live ?? saw?.live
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
      {live && (
        <>
          <Button size="sm" variant="outline" className="self-start" onClick={() => watchCommission(id)} data-testid="watch-commission">
            {WATCH}
          </Button>
          <Details title={LIVE_WORK}>
            <Suspense>
              <InlineWork id={id} />
            </Suspense>
          </Details>
        </>
      )}
    </section>
  )
}
