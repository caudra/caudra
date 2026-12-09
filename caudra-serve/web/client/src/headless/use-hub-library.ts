import { useCallback, useEffect, useRef, useState } from "react"

import { KIND_OF_HUB, LIBRARY_KINDS, type HubLibraryEntry, type HubLibraryReply, type LibraryKind, type SameNameOnNode } from "@/library/api"
import { allNodesSwitched, deleted, STALE_LIBRARY, STALE_SWITCH } from "@/library/text"
import { libraryRefusal, refusedStale } from "@/headless/use-node-library"
import { useApp } from "@/store"

/** The hub library's entries by kind, each kind's by name. */
export function entriesByKind(reply: HubLibraryReply | null): Record<LibraryKind, HubLibraryEntry[]> {
  const entries = [...(reply?.entries ?? [])].sort((left, right) => left.name.localeCompare(right.name))
  return Object.fromEntries(LIBRARY_KINDS.map((kind) => [kind, entries.filter((entry) => KIND_OF_HUB[entry.kind] === kind)])) as Record<LibraryKind, HubLibraryEntry[]>
}

/** The skills, system prompts and commands the hub keeps, its own files among them, with who holds each, read again
 * after each change. */
export function useHubLibrary() {
  const client = useApp((state) => state.libraryClient)
  const [reply, setReply] = useState<HubLibraryReply | null>(null)
  const [failure, setFailure] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [sameNames, setSameNames] = useState<SameNameOnNode[]>([])
  const [switching, setSwitching] = useState(false)
  const generation = useRef(0)

  const load = useCallback(async (signal?: AbortSignal) => {
    const request = ++generation.current
    try {
      const read = await client.hub(signal)
      if (signal?.aborted || request !== generation.current) return
      setReply(read)
    } catch (error) {
      if (!signal?.aborted && request === generation.current) setFailure(libraryRefusal(error))
    }
  }, [client])

  useEffect(() => {
    const cancel = new AbortController()
    void load(cancel.signal)
    return () => cancel.abort()
  }, [load])

  const reload = useCallback(() => load(), [load])

  const applyRevision = (revision: string, entry?: HubLibraryEntry) => {
    generation.current++ // A read started before this reply must not restore the old revision.
    setReply((current) => current && ({ revision, entries: entry ? current.entries.map((old) => old.id === entry.id ? entry : old) : current.entries }))
  }

  /** Says `message` on the page and reads the library again, after a dialog changed it. */
  const changed = (message: string) => {
    setFailure(null)
    setSameNames([])
    setNotice(message)
    void reload()
  }

  return {
    client,
    reply,
    groups: entriesByKind(reply),
    failure,
    notice,
    /** The entries a change gave to holders that keep their own of the same kind and name. */
    sameNames,
    sawSameNames: setSameNames,
    switching,
    applyRevision,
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
    /** Switches whether every node the hub manages holds `entry`, against the library revision the page read. */
    setAllNodes: async (entry: HubLibraryEntry, on: boolean) => {
      if (reply === null || switching) return
      setNotice(null)
      setFailure(null)
      setSameNames([])
      setSwitching(true)
      try {
        const switched = await client.hubAllNodes(entry.id, on, reply.revision)
        applyRevision(switched.library_revision, switched)
        setNotice(allNodesSwitched(entry.name, on))
        setSameNames(switched.same_name_on_node ?? [])
      } catch (error) {
        setFailure(refusedStale(error) ? STALE_SWITCH : libraryRefusal(error))
        await reload()
      } finally {
        setSwitching(false)
      }
    },
  }
}

export type HubLibrary = ReturnType<typeof useHubLibrary>
