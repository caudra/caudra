import { useCallback, useEffect, useState } from "react"

import { HUB_KIND, KIND_OF_HUB, LIBRARY_KINDS, type HubLibraryEntry, type HubLibraryReply, type LibraryKind } from "@/library/api"
import { deleted, imported, STALE_LIBRARY } from "@/library/text"
import { libraryRefusal, type LibraryOutcome } from "@/headless/use-node-library"
import type { NodeId } from "@/lib/node"
import { useApp } from "@/store"

/** The hub library's entries by kind, each kind's by name. */
export function entriesByKind(reply: HubLibraryReply | null): Record<LibraryKind, HubLibraryEntry[]> {
  const entries = [...(reply?.entries ?? [])].sort((left, right) => left.name.localeCompare(right.name))
  return Object.fromEntries(LIBRARY_KINDS.map((kind) => [kind, entries.filter((entry) => KIND_OF_HUB[entry.kind] === kind)])) as Record<LibraryKind, HubLibraryEntry[]>
}

/** The skills, system prompts and commands the hub keeps, with who holds each, read again after each change. */
export function useHubLibrary() {
  const client = useApp((state) => state.libraryClient)
  const [reply, setReply] = useState<HubLibraryReply | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)

  const load = useCallback(async (signal?: AbortSignal) => {
    try {
      const read = await client.hub(signal)
      if (signal?.aborted) return
      setReply(read)
    } catch (error) {
      if (!signal?.aborted) setFailure(libraryRefusal(error))
    }
  }, [client])

  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal)
    return () => cancel.abort()
  }, [load])

  const reload = useCallback(() => load(), [load])

  /** Says `message` on the page and reads the library again, after a dialog changed it. */
  const changed = (message: string) => {
    setFailure(null)
    setNotice(message)
    void reload()
  }

  return {
    reply,
    groups: entriesByKind(reply),
    failure,
    notice,
    reload,
    changed,
    remove: async (entry: HubLibraryEntry) => {
      setNotice(null)
      setFailure(null)
      try {
        await client.hubRemove(entry.id, entry.revision)
        setNotice(deleted(entry.name))
      } catch (error) {
        setFailure(libraryRefusal(error, STALE_LIBRARY))
      } finally {
        await reload()
      }
    },
    importEntry: async (node: NodeId, kind: LibraryKind, name: string, rename?: string): Promise<LibraryOutcome> => {
      try {
        const entry = await client.importEntry(node, HUB_KIND[kind], name, rename)
        changed(imported(entry.name))
        return { done: true }
      } catch (error) {
        return { done: false, message: libraryRefusal(error) }
      }
    },
  }
}

export type HubLibrary = ReturnType<typeof useHubLibrary>
