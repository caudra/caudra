import { useCallback, useEffect, useState } from "react"

import { HUB_KIND, LIBRARY_READ_OPERATION, LIBRARY_WRITE_OPERATION, type LibraryEntry, type LibraryKind, type LibraryReply } from "@/library/api"
import { deleted, imported, refusalWords, STALE_LIBRARY } from "@/library/text"
import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

const STALE_STATUS = 412

/** A node's library as the page shows it: not read yet, not served by the node, unreadable, or read, with whether the
 * node lets this page change it. */
export type LibraryView =
  | { state: "loading" }
  | { state: "unsupported" }
  | { state: "failed"; message: string }
  | { state: "ready"; reply: LibraryReply; canWrite: boolean }

/** How a change from a dialog ended: done, or refused with why. */
export type LibraryOutcome = { done: true } | { done: false; message: string }

export const refusedStale = (error: unknown) => error instanceof Refused && error.status === STALE_STATUS
export const refusalKind = (error: unknown) => {
  const kind = error instanceof Refused ? (error.details as { kind?: unknown } | undefined)?.kind : undefined
  return typeof kind === "string" ? kind : undefined
}

/** What the user reads of a refusal: `stale` for a 412, plainer words for some kinds, else what the server said, such
 * as the loader's own message for an entry it would not load. */
export function libraryRefusal(error: unknown, stale = STALE_LIBRARY): string {
  if (refusedStale(error)) return stale
  return refusalWords(refusalKind(error)) ?? errorMessage(error)
}

/** Whether `entry` holds every word of `query` in its name or description. */
export function entryMatches(entry: Pick<LibraryEntry, "name" | "description">, query: string): boolean {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean)
  const text = `${entry.name} ${entry.description ?? ""}`.toLowerCase()
  return words.every((word) => text.includes(word))
}

/** Whether `node` lets this page read its library, false until it answers or when it cannot be asked. */
export function useLibraryReadable(node: NodeId | null): boolean {
  const capabilities = useApp((state) => state.settingsClient)
  const [readable, setReadable] = useState<{ node: NodeId; readable: boolean } | null>(null)
  useEffect(() => {
    if (node === null) return
    const cancel = new AbortController()
    capabilities.operations(node, cancel.signal).then(
      (operations) => { if (!cancel.signal.aborted) setReadable({ node, readable: operations.includes(LIBRARY_READ_OPERATION) }) },
      () => undefined,
    )
    return () => cancel.abort()
  }, [capabilities, node])
  return readable?.node === node && readable.readable
}

/** The skills, system prompts and commands of `node`, read again after each change. A delete goes against the revision
 * the page read, so it never removes what changed since. */
export function useNodeLibrary(node: NodeId) {
  const client = useApp((state) => state.libraryClient)
  const capabilities = useApp((state) => state.settingsClient)
  const [view, setView] = useState<LibraryView>({ state: "loading" })
  const [notice, setNotice] = useState<string | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [generation, setGeneration] = useState(0)

  const load = useCallback(async (signal?: AbortSignal): Promise<LibraryView> => {
    try {
      const operations = await capabilities.operations(node, signal)
      if (!operations.includes(LIBRARY_READ_OPERATION)) return { state: "unsupported" }
      return { state: "ready", reply: await client.read(node, signal), canWrite: operations.includes(LIBRARY_WRITE_OPERATION) }
    } catch (error) {
      return { state: "failed", message: libraryRefusal(error) }
    }
  }, [capabilities, client, node])

  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal).then((read) => { if (!cancel.signal.aborted) setView(read) })
    return () => cancel.abort()
  }, [load, generation])

  const reread = useCallback(() => setGeneration((current) => current + 1), [])

  /** Says `message` on the page and reads the library again, after a dialog changed it. */
  const changed = (message: string) => {
    setFailure(null)
    setNotice(message)
    reread()
  }

  return {
    view,
    canWrite: view.state === "ready" && view.canWrite,
    notice,
    failure,
    reread,
    changed,
    remove: async (kind: LibraryKind, entry: LibraryEntry) => {
      setNotice(null)
      setFailure(null)
      try {
        await client.remove(node, kind, entry.name, entry.revision)
        setNotice(deleted(entry.name))
      } catch (error) {
        setFailure(libraryRefusal(error))
      } finally {
        reread()
      }
    },
    /** Copies the node's own `name` into the hub library, as `rename` when given. */
    addToHub: async (kind: LibraryKind, name: string, rename?: string): Promise<LibraryOutcome> => {
      try {
        const entry = await client.importEntry(node, HUB_KIND[kind], name, { rename, allNodes: true })
        setFailure(null)
        setNotice(imported(entry.name))
        return { done: true }
      } catch (error) {
        return { done: false, message: libraryRefusal(error) }
      }
    },
  }
}

export type NodeLibrary = ReturnType<typeof useNodeLibrary>
