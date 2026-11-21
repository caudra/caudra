import { useEffect } from "react"
import type { z } from "zod"

import type { peerCommissionSchema } from "@/acp/structured"
import type { CommissionState } from "@/inbox/api"
import { assigneeOn, latestNote, watchable } from "@/inbox/model"
import { useApp } from "@/store"
import { placeOf } from "@/watch/machine"

export type PeerCommission = z.infer<typeof peerCommissionSchema>

/** What a card says of a commission: who works on it and where, its state,
 * the latest word on it, and whether a live view has a session to show. */
export interface ShownCommission {
  assignee: string
  state: CommissionState
  note: string | null
  watchable: boolean
}

const NO_NOTES: readonly { body: string }[] = []

/** Commission `id` as a card shows it, asked of the hub while the card shows.
 * The hub's copy stands in for the one a tool `saw` with its `notes` once it
 * arrives, and nothing shows where neither is known. */
export function useCommission(id: string, saw?: PeerCommission, notes = NO_NOTES): ShownCommission | null {
  const view = useApp((state) => state.commissionViews[id])
  const listing = useApp((state) => state.nodeListing)
  const showCommission = useApp((state) => state.showCommission)
  useEffect(() => showCommission(id), [id, showCommission])
  if (view) return { assignee: assigneeOn(view, placeOf(view, listing).machine), state: view.state, note: latestNote(view), watchable: watchable(view) }
  if (saw) return { assignee: saw.assignee, state: saw.state, note: latestNote({ ...saw, notes }), watchable: watchable(saw) }
  return null
}
