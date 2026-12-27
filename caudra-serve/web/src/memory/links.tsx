import type { ReactNode } from "react"
import { Link, useRouter, useRouterState } from "@tanstack/react-router"

import { usePickedSpace } from "#web/spaces/space-pages"
import { SELF_NODE } from "@/lib/node"
import { THIS_HUB } from "@/library/text"
import { HUB_MEMORY, LOCAL_PREFIX, type MemoryCollection, type MemoryOwner } from "@/memory/api"
import type { SpaceId } from "@/spaces/api"
import { nodeLabel, useApp } from "@/store"

const LINK = "text-primary underline-offset-2 hover:underline"

export const ACTIVITY_VIEW = "activity"
type MemoryTab = MemoryCollection["kind"]
export interface MemorySearch {
  view?: typeof ACTIVITY_VIEW
  tab?: MemoryTab
}
export const memorySearch = ({ view, tab }: Record<string, unknown>): MemorySearch => ({
  ...(view === ACTIVITY_VIEW && { view }),
  ...((tab === "local" || tab === "shared") && { tab }),
})

export function useMemoryTab(owner: MemoryOwner): MemoryTab {
  return useRouterState({ select: (state) => {
    const params = state.matches.at(-1)?.params
    if (params && "collection" in params) return params.collection.startsWith(LOCAL_PREFIX) ? "local" : "shared"
    return memorySearch(state.location.search).tab ?? (owner === HUB_MEMORY ? "shared" : "local")
  } })
}

/** The list of collections, on the hub those of `space`, or of every space for null. */
export function memoryList(owner: string | null, tab: MemoryTab, space: SpaceId | null = null) {
  if (owner === HUB_MEMORY && space !== null) return { to: "/spaces/$space/memory", params: { space }, search: { tab } } as const
  return owner === HUB_MEMORY
    ? { to: "/hub/memory", search: { tab } } as const
    : { to: "/nodes/$node/memory", params: { node: owner }, search: { tab } } as const
}

export function useMemoryMachine(owner: MemoryOwner) {
  return useApp((state) => owner === HUB_MEMORY || owner === SELF_NODE ? THIS_HUB : nodeLabel(state, owner))
}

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
  const router = useRouter()
  const from = router.state.location.pathname
  const space = usePickedSpace()
  const navigate: typeof router.navigate = (options) => router.state.location.pathname === from ? router.navigate(options) : Promise.resolve()
  return {
    list: (tab: MemoryTab, notice?: string) => {
      const state = notice === undefined ? undefined : { memoryNotice: notice }
      void navigate({ ...memoryList(owner, tab, space), state })
    },
    collection: (collection: string) => void (owner === HUB_MEMORY
      ? navigate({ to: "/hub/memory/$collection", params: { collection } })
      : navigate({ to: "/nodes/$node/memory/$collection", params: { node: owner, collection } })),
    note: (collection: string, name: string, replace = false) => void (owner === HUB_MEMORY
      ? navigate({ to: "/hub/memory/$collection/notes/$name", params: { collection, name }, replace })
      : navigate({ to: "/nodes/$node/memory/$collection/notes/$name", params: { node: owner, collection, name }, replace })),
  }
}
