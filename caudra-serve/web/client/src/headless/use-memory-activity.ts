import { useEffect, useRef, useState } from "react"

import { memoryRefusal } from "@/headless/use-memory-collections"
import { refusalKind } from "@/headless/use-node-library"
import { Refused } from "@/lib/api"
import { HUB_MEMORY, type ActivityAction, type ActivityWriter, type MemoryActivityEntry, type MemoryActivityPage, type MemoryClient, type MemoryOwner } from "@/memory/api"
import { useApp } from "@/store"

const ACTIVITY_PAGE = 50
/** Empty pages read in a row before Show more takes over: the server answers one, with a cursor, when it stopped
 * scanning early. */
export const EMPTY_PAGES = 3
const NOT_FOUND = 404

/** The activity as a page shows it: not read yet, not served by the node, unreadable, or read. */
export type ActivityView = { state: "loading" } | { state: "unsupported" } | { state: "failed"; message: string } | { state: "ready" }

/** Which entries to show: of every action and writer, or one of each. */
export interface ActivityFilter {
  action: ActivityAction | null
  by: ActivityWriter | null
}

/** A node without the route answers 404 without a kind. The hub always has it, so there a 404 is a refusal. */
export function activityFailure(owner: MemoryOwner, error: unknown): ActivityView {
  if (owner !== HUB_MEMORY && error instanceof Refused && error.status === NOT_FOUND && refusalKind(error) === undefined) return { state: "unsupported" }
  return { state: "failed", message: memoryRefusal(error) }
}

/** Reads from `before` until a page holds an entry, the end, or `EMPTY_PAGES` empty pages in a row. */
async function readPages(read: (before: string | null) => Promise<MemoryActivityPage>, before: string | null): Promise<MemoryActivityPage> {
  let page = await read(before)
  for (let empty = 1; page.entries.length === 0 && page.next !== null && empty < EMPTY_PAGES; empty++) page = await read(page.next)
  return page
}

/** What happened to `owner`'s notes, newest first, in `collection` or every collection, as `filter` keeps, a page at a
 * time. Read again from the first page whenever `refresh` changes, dropping any page still on its way. */
export function useMemoryActivity(owner: MemoryOwner, collection: string | null, filter: ActivityFilter, refresh?: unknown) {
  const client: MemoryClient = useApp((state) => state.memoryClient)
  const [view, setView] = useState<ActivityView>({ state: "loading" })
  const [entries, setEntries] = useState<MemoryActivityEntry[]>([])
  const [next, setNext] = useState<string | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [moreFailure, setMoreFailure] = useState<string | null>(null)
  const current = useRef(new AbortController())
  const { action, by } = filter

  useEffect(() => {
    const abort = new AbortController()
    current.current = abort
    setNext(null)
    setLoadingMore(false)
    setMoreFailure(null)
    const read = (before: string | null) => client.activity(owner, { collection, action, by, before, limit: ACTIVITY_PAGE }, abort.signal)
    readPages(read, null).then(
      (page) => {
        if (abort.signal.aborted) return
        setEntries(page.entries)
        setNext(page.next)
        setView({ state: "ready" })
      },
      (error: unknown) => { if (!abort.signal.aborted) setView(activityFailure(owner, error)) },
    )
    return () => abort.abort()
  }, [client, owner, collection, action, by, refresh])

  return {
    view,
    entries,
    hasMore: next !== null,
    loadingMore,
    moreFailure,
    showMore: async () => {
      if (next === null || loadingMore) return
      const { signal } = current.current
      setLoadingMore(true)
      setMoreFailure(null)
      try {
        const page = await readPages((before) => client.activity(owner, { collection, action, by, before, limit: ACTIVITY_PAGE }, signal), next)
        if (signal.aborted) return
        setEntries((shown) => [...shown, ...page.entries])
        setNext(page.next)
      } catch (error) {
        if (!signal.aborted) setMoreFailure(memoryRefusal(error))
      } finally {
        if (!signal.aborted) setLoadingMore(false)
      }
    },
  }
}

export type MemoryActivity = ReturnType<typeof useMemoryActivity>
