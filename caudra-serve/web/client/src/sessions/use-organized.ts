import { useEffect } from "react"
import { useShallow } from "zustand/react/shallow"
import { shallow } from "zustand/shallow"

import { sharedBy } from "@/lib/share"
import { useKept } from "@/lib/use-kept"
import type { ListedSession } from "@/sessions/api"
import { activity, byWorkingOrder, needsUser, organize, sessionAttention, shownOrder, type Activity, type Attention, type Organized, type Section } from "@/sessions/organization"
import { useApp, type AppState } from "@/store"

export const NOT_LISTED: ListedSession[] = []

/** Whether a session lists whatever row is picked: it waits on the user or works. */
function active(pill: Attention | null): boolean {
  return needsUser(pill) || pill === "working"
}

const idsOf = (listed: ListedSession[]): ReadonlySet<string> => new Set(listed.map(({ id }) => id))

/** The ids of the sessions that wait on the user or work and that are not among `listed`. */
function activeOutside(state: AppState, listed: ReadonlySet<string>): string[] {
  return Object.keys(state.statuses).filter((id) => !listed.has(id) && active(sessionAttention(state, id)))
}

/** The rows of `outside` that `known` holds and that are not archived. */
function knownRows(known: AppState["known"], outside: string[]): ListedSession[] {
  return outside.flatMap((id) => (Object.hasOwn(known, id) && known[id]!.archivedAt == null ? [known[id]!] : []))
}

/** The sessions that wait on the user or work and that `listed` leaves
 * out, as another project's or another machine's: their rows where a list
 * showed them, which are asked for where none did, and again once the list
 * changes. */
export function useActiveOutside(listed: ListedSession[]): ListedSession[] {
  const ids = idsOf(listed)
  const outside = useApp(useShallow((state) => activeOutside(state, ids)))
  const rows = useApp(useKept((state) => knownRows(state.known, outside)))
  const unknown = useApp((state) => outside.filter((id) => !Object.hasOwn(state.known, id)).join())
  const learn = useApp((state) => state.learnSessions)
  useEffect(() => {
    if (unknown !== "") void learn(unknown.split(","))
  }, [unknown, learn, listed])
  return rows
}

function arrange(listed: ListedSession[], outside: ListedSession[], pill: (id: string) => Attention | null, order: readonly string[]): Organized {
  const organized = organize(listed, pill)
  for (const row of outside) (needsUser(pill(row.id)) ? organized.needs : organized.working).push(row)
  organized.working = byWorkingOrder(organized.working, order)
  return organized
}

/** `next`, reusing each section of `previous` that holds the same rows, and each row wherever in its section it stands. */
function keptSections(previous: Organized | undefined, next: Organized): Organized {
  if (previous === undefined) return next
  const kept = { ...next }
  for (const section of Object.keys(next) as Section[]) kept[section] = sharedBy(previous[section], next[section], ({ id }) => id)
  return shallow(previous, kept) ? previous : kept
}

/** The listed sessions by section: what needs the user first, then the
 * sessions that work and need nobody, the latest to start first, then pins
 * in their order, and last the rest newest first. What needs the user and
 * what works list whatever row or space is picked. When one row changes or
 * moves, each other row and each section without it keeps its identity, so
 * only that row and its sections draw. */
export function useOrganized(): Organized {
  const listed = useApp((state) => state.listed) ?? NOT_LISTED
  const outside = useActiveOutside(listed)
  return useApp(useKept((state) => arrange(listed, outside, (id) => sessionAttention(state, id), state.workingOrder), keptSections))
}

/** The sessions as {@link useOrganized} has them in `state`, for what reads
 * them once, as a key press does, rather than drawing them. */
export function organizedIn(state: AppState): Organized {
  const listed = state.listed ?? NOT_LISTED
  return arrange(listed, knownRows(state.known, activeOutside(state, idsOf(listed))), (id) => sessionAttention(state, id), state.workingOrder)
}

/** What the sessions the sidebar lists do together, but the open one,
 * whose chat shows what it does. */
export function useActivityBesidesOpen(): Activity {
  const ids = shownOrder(useOrganized()).map((row) => row.id)
  return useApp(useShallow((state) => activity(state, ids.filter((id) => id !== state.activeSessionId))))
}
