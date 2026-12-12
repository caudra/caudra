import type { ReactNode } from "react"
import { Link, useNavigate } from "@tanstack/react-router"

import { HUB_MEMORY, type MemoryOwner } from "@/memory/api"

const LINK = "text-primary underline-offset-2 hover:underline"

export const ACTIVITY_VIEW = "activity"
/** The hub Memory page's address: its collections, or with `view` every collection's activity. A query rather than a
 * path, so no collection name can collide with it. */
export interface MemorySearch {
  view?: typeof ACTIVITY_VIEW
}
export const memorySearch = (search: Record<string, unknown>): MemorySearch => (search.view === ACTIVITY_VIEW ? { view: ACTIVITY_VIEW } : {})

declare module "@tanstack/history" {
  interface HistoryState {
    /** What a memory page did before it went to the list of collections, which the list says once. */
    memoryNotice?: string
  }
}

/** A link to a collection's page, or to one of its notes, on the hub's Memory page or a node's. */
export function MemoryLink({ owner, collection, note, children, testId }: { owner: MemoryOwner; collection: string; note?: string; children: ReactNode; testId?: string }) {
  if (owner === HUB_MEMORY) {
    return note === undefined
      ? <Link to="/hub/memory/$collection" params={{ collection }} className={LINK} data-testid={testId}>{children}</Link>
      : <Link to="/hub/memory/$collection/notes/$name" params={{ collection, name: note }} className={LINK} data-testid={testId}>{children}</Link>
  }
  return note === undefined
    ? <Link to="/nodes/$node/memory/$collection" params={{ node: owner, collection }} className={LINK} data-testid={testId}>{children}</Link>
    : <Link to="/nodes/$node/memory/$collection/notes/$name" params={{ node: owner, collection, name: note }} className={LINK} data-testid={testId}>{children}</Link>
}

/** Goes to the list of collections, saying `notice` there, to a collection, or to one of its notes, on the hub's Memory
 * page or a node's. */
export function useMemoryNavigate(owner: MemoryOwner) {
  const navigate = useNavigate()
  return {
    list: (notice?: string) => {
      const state = notice === undefined ? undefined : { memoryNotice: notice }
      void (owner === HUB_MEMORY ? navigate({ to: "/hub/memory", state }) : navigate({ to: "/nodes/$node/memory", params: { node: owner }, state }))
    },
    collection: (collection: string) => void (owner === HUB_MEMORY
      ? navigate({ to: "/hub/memory/$collection", params: { collection } })
      : navigate({ to: "/nodes/$node/memory/$collection", params: { node: owner, collection } })),
    note: (collection: string, name: string, replace = false) => void (owner === HUB_MEMORY
      ? navigate({ to: "/hub/memory/$collection/notes/$name", params: { collection, name }, replace })
      : navigate({ to: "/nodes/$node/memory/$collection/notes/$name", params: { node: owner, collection, name }, replace })),
  }
}
