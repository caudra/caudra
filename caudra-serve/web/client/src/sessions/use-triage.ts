import { useShallow } from "zustand/react/shallow"

import { sessionAttention, shownOrder, type Organized } from "@/sessions/organization"
import { triage, waitingSince, type Triage } from "@/sessions/triage"
import { useApp } from "@/store"

/** The rows of `organized` by triage filter, from the live status of each
 * and the looks the server keeps. */
export function useTriage(organized: Organized): Triage {
  const rows = [...shownOrder(organized), ...organized.archived]
  const pills = useApp(useShallow((state) => Object.fromEntries(rows.map((row) => [row.id, sessionAttention(state, row.id)]))))
  const looked = useApp((state) => state.looked)
  const heard = useApp((state) => state.heardWaiting)
  return triage(organized, (id) => pills[id] ?? null, looked, (row) => waitingSince(row, heard[row.id]))
}
