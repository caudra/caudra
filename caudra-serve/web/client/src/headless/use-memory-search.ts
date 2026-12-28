import { useEffect, useState, useSyncExternalStore } from "react"

import { memoryRefusal, routeMissing } from "@/headless/use-memory-collections"
import { MAX_SEARCH_QUERY, type MemoryClient, type MemoryOwner, type MemorySearchReply, type SearchQuery } from "@/memory/api"
import { useApp } from "@/store"

/** How long typing pauses before a search goes out. */
export const SEARCH_DEBOUNCE_MS = 150
/** The most notes one collection's search returns, the most the server allows. */
export const COLLECTION_SEARCH_LIMIT = 200

/** A search as a page shows it: nothing typed, not served by the node, on its way with the reply before it, answered,
 * or refused. Each names the query it is for. */
export type MemorySearch =
  | { state: "idle" }
  | { state: "unsupported" }
  | { state: "loading"; query: string; reply: MemorySearchReply | null }
  | { state: "ready"; query: string; reply: MemorySearchReply }
  | { state: "failed"; query: string; message: string }

/** The nodes each client found without the search route, so every search of the node hides at once, on this page and
 * on pages opened later. */
const unsupported = new WeakMap<MemoryClient, Set<MemoryOwner>>()
const listeners = new Set<() => void>()
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
function markUnsupported(client: MemoryClient, owner: MemoryOwner) {
  unsupported.set(client, (unsupported.get(client) ?? new Set()).add(owner))
  for (const listener of listeners) listener()
}

/** The trimmed query a search sends, cut to the longest the server takes. */
export const searchQuery = (typed: string) => typed.trim().slice(0, MAX_SEARCH_QUERY)

/** The reply a page shows: the answer, or while the next one is on its way the one before it. */
export const shownReply = (search: MemorySearch) => (search.state === "ready" || search.state === "loading" ? search.reply : null)

/** Whether `search` answered `typed` itself, so its rows may open. */
export const answered = (search: MemorySearch, typed: string) => search.state === "ready" && search.query === searchQuery(typed)

/** Searches `owner`'s memory for `typed` once typing pauses, every collection and note or with `collection` only its
 * notes, and with `space` only what that space has. Each new query cancels the request before it, so only the latest
 * answer shows. */
export function useMemorySearch(owner: MemoryOwner, typed: string, { collection, space, limit }: Omit<SearchQuery, "q">): MemorySearch {
  const client = useApp((state) => state.memoryClient)
  const query = searchQuery(typed)
  const [search, setSearch] = useState<MemorySearch>({ state: "idle" })
  const missing = useSyncExternalStore(subscribe, () => unsupported.get(client)?.has(owner) === true)

  useEffect(() => {
    if (missing) return
    if (query === "") {
      setSearch({ state: "idle" })
      return
    }
    const abort = new AbortController()
    setSearch((before) => ({ state: "loading", query, reply: shownReply(before) }))
    const timer = setTimeout(() => {
      client.search(owner, { q: query, collection, space, limit }, abort.signal).then(
        (reply) => { if (!abort.signal.aborted) setSearch({ state: "ready", query, reply }) },
        (error: unknown) => {
          if (abort.signal.aborted) return
          if (routeMissing(owner, error)) markUnsupported(client, owner)
          else setSearch({ state: "failed", query, message: memoryRefusal(error) })
        },
      )
    }, SEARCH_DEBOUNCE_MS)
    return () => {
      clearTimeout(timer)
      abort.abort()
    }
  }, [client, owner, query, collection, space, limit, missing])

  return missing ? { state: "unsupported" } : search
}
