import { useEffect } from "react"
import { useShallow } from "zustand/react/shallow"

import type { ListedSession } from "@/sessions/api"
import { needsUser, organize, sessionAttention, type Organized } from "@/sessions/organization"
import { useApp } from "@/store"

const APP_TITLE = "Caudra"
const NOT_LISTED: ListedSession[] = []

/** The sessions that wait on the user and that `listed` leaves out, as
 * another project's: their rows where a list showed them, which is asked
 * for where none did. */
function useNeedingOutside(listed: ListedSession[]): ListedSession[] {
  const outside = useApp(
    useShallow((state) =>
      Object.keys(state.statuses).filter(
        (id) => needsUser(sessionAttention(state, id)) && !listed.some((row) => row.id === id)
      )
    )
  )
  const known = useApp((state) => state.known)
  const learn = useApp((state) => state.learnSessions)
  const unknown = outside.filter((id) => !Object.hasOwn(known, id)).join()
  useEffect(() => {
    if (unknown !== "") void learn(unknown.split(","))
  }, [unknown, learn])
  return outside.flatMap((id) => (Object.hasOwn(known, id) && known[id]!.archivedAt == null ? [known[id]!] : []))
}

/** The listed sessions by section: what needs the user first, whatever row
 * is picked, then pins in their order, the rest newest first, and last the
 * sessions that work and need nobody. */
export function useOrganized(): Organized {
  const listed = useApp((state) => state.listed) ?? NOT_LISTED
  const pills = useApp(
    useShallow((state) => Object.fromEntries(listed.map((row) => [row.id, sessionAttention(state, row.id)])))
  )
  const outside = useNeedingOutside(listed)
  const organized = organize(listed, (id) => pills[id] ?? null)
  organized.needs.push(...outside)
  return organized
}

export function titled(needing: number): string {
  return needing > 0 ? `(${needing}) ${APP_TITLE}` : APP_TITLE
}

/** Counts the sessions that need the user in the browser tab's title. */
export function useTitleCount(needing: number) {
  useEffect(() => {
    document.title = titled(needing)
  }, [needing])
}
