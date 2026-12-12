import { useCallback, useEffect, useState } from "react"

import { refusalKind, refusedStale } from "@/headless/use-node-library"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import { HUB_MEMORY, MEMORY_READ_OPERATION, MEMORY_WRITE_OPERATION, type CollectionDraft, type MemoryCollection, type MemoryOwner } from "@/memory/api"
import { startReview } from "@/memory/placement"
import { createdChoosing, createdReviewing, createdUnreviewed, NO_CHECKOUT, projectName, refusalWords, STALE_CATALOG } from "@/memory/text"
import { useApp } from "@/store"

const NOT_FOUND = 404

/** Some of a machine's memory as a page shows it: not read yet, not served by the node, unreadable, or read, with
 * whether the page may change it. */
export type Loaded<T> =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; read: T; canWrite: boolean }

/** How a change from a form ended: done, or refused with why and, for an invalid field, which. */
export type MemoryOutcome = { done: true } | { done: false; message: string; field?: string; stale: boolean }

/** What the user reads of a refusal: `stale` for a 412, plainer words for some kinds, else what the server said. */
export function memoryRefusal(error: unknown, stale = STALE_CATALOG): string {
  if (refusedStale(error)) return stale
  return refusalWords(refusalKind(error)) ?? errorMessage(error)
}

/** Whether `error` says that node `owner` runs a Caudra without the route: a 404 without a kind. The hub always has
 * every route, so there a 404 is a refusal. */
export const routeMissing = (owner: MemoryOwner, error: unknown) => owner !== HUB_MEMORY && error instanceof Refused && error.status === NOT_FOUND && refusalKind(error) === undefined

/** The field a `422` refusal names. */
export function refusedField(error: unknown): string | undefined {
  const field = error instanceof Refused ? (error.details as { field?: unknown } | undefined)?.field : undefined
  return typeof field === "string" ? field : undefined
}

export function refusedOutcome(error: unknown, stale?: string): Extract<MemoryOutcome, { done: false }> {
  const field = refusedField(error)
  return { done: false, message: memoryRefusal(error, stale), stale: refusedStale(error), ...(field === undefined ? {} : { field }) }
}

/** The local collections by the project's name, each project's by its directory. */
export function localGroups(collections: readonly MemoryCollection[]): { project: string; collections: MemoryCollection[] }[] {
  const groups = new Map<string, MemoryCollection[]>()
  for (const collection of collections) {
    if (collection.kind !== "local") continue
    const name = projectName(collection.project ?? collection.id)
    groups.set(name, [...(groups.get(name) ?? []), collection])
  }
  return [...groups].sort(([left], [right]) => left.localeCompare(right)).map(([project, listed]) => ({ project, collections: listed }))
}

/** Reads `owner`'s memory, with whether the page may change it: the hub's always, a node's as its operations say. */
export function useMemoryRead<T>(owner: MemoryOwner, read: (signal?: AbortSignal) => Promise<T>) {
  const capabilities = useApp((state) => state.settingsClient)
  const [generation, setGeneration] = useState(0)
  const [view, setView] = useState<Loaded<T>>({ state: "loading" })

  useEffect(() => {
    const cancel = new AbortController()
    const load = async (): Promise<Loaded<T>> => {
      try {
        const operations = owner === HUB_MEMORY ? [MEMORY_READ_OPERATION, MEMORY_WRITE_OPERATION] : await capabilities.operations(owner, cancel.signal)
        if (!operations.includes(MEMORY_READ_OPERATION)) return { state: "unsupported" }
        return { state: "ready", read: await read(cancel.signal), canWrite: operations.includes(MEMORY_WRITE_OPERATION) }
      } catch (error) {
        return { state: "failed", message: memoryRefusal(error) }
      }
    }
    void load().then((loaded) => { if (!cancel.signal.aborted) setView(loaded) })
    return () => cancel.abort()
  }, [capabilities, owner, read, generation])

  const reload = useCallback(() => setGeneration((current) => current + 1), [])
  return { view, reload }
}

/** Every collection of `owner`'s memory, shared and local, read again after each change. `initialNotice` says what
 * another page did before it came here. */
export function useMemoryCollections(owner: MemoryOwner, initialNotice: string | null = null) {
  const client = useApp((state) => state.memoryClient)
  const read = useCallback((signal?: AbortSignal) => client.collections(owner, signal), [client, owner])
  const { view, reload } = useMemoryRead(owner, read)
  const [notice, setNotice] = useState(initialNotice)
  const collections = view.state === "ready" ? view.read.collections : []

  return {
    client,
    owner,
    view,
    canWrite: view.state === "ready" && view.canWrite,
    collections,
    shared: collections.filter((collection) => collection.kind === "shared"),
    local: localGroups(collections),
    notice,
    reload,
    /** Says `message` on the page and reads the collections again, after a dialog changed them. */
    changed: (message: string) => {
      setNotice(message)
      reload()
    },
    /** Creates a shared collection on the hub and starts its note placement review, saying on the page how that went. */
    create: async (draft: CollectionDraft): Promise<MemoryOutcome> => {
      let collection: MemoryCollection
      try {
        collection = await client.create(draft)
      } catch (error) {
        return refusedOutcome(error)
      }
      try {
        const started = await startReview(client, HUB_MEMORY, collection.id, collection.revision, null)
        setNotice(started.kind === "none" ? createdUnreviewed(collection.id, NO_CHECKOUT) : started.kind === "choose" ? createdChoosing(collection.id) : createdReviewing(collection.id))
      } catch (error) {
        setNotice(createdUnreviewed(collection.id, memoryRefusal(error)))
      }
      reload()
      return { done: true }
    },
  }
}

export type MemoryCollections = ReturnType<typeof useMemoryCollections>
