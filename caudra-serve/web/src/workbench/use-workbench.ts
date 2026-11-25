import { useCallback, useEffect, useMemo, useRef, useState } from "react"

import { WorkbenchError, type workbenchClient } from "@/workbench/client"
import { readDrafts, writeDrafts } from "./drafts"
import { errorMessage } from "@/lib/error-message"
import { within } from "@/lib/paths"
import { Listings } from "./listings"
import { shared } from "@/lib/share"
import type { Socket } from "@/transport/socket"
import { dirty, receiveSnapshot, savedDocument, saveFailure, snapshot, type Document, type Snapshot } from "@/workbench/model"
import type { GitStatus, WorkbenchEvent } from "@/workbench/schema"

const RECONNECT_DELAY = 1500
const MAX_RECONNECT_DELAY = 15_000
export const WATCH_COALESCE = 100
const MAX_COMPRESSED_DEPTH = 32
const DRAFT_BACKUP_DELAY = 300
/** The statuses of a worktree the server does not serve: unknown, or a
 * folder a terminal opened once terminals were turned off. */
const UNSERVED: ReadonlySet<number> = new Set([403, 404])
const TOO_LARGE = 413
const NOT_STREAMED = 415

/** What the watch last told: the paths that changed, whether the
 * repository's own state moved, and whether anything may have changed.
 * `moved` is the sequence of the last batch that said the repository moved. */
export type Batch = { sequence: number; moved: number; paths: ReadonlySet<string>; git: boolean; all: boolean }

const FIRST_BATCH: Batch = { sequence: 0, moved: 0, paths: new Set(), git: true, all: true }

/** What a tab shows of `path` once its read was refused with `error`: past what a read holds, a
 * PDF, audio or video file its viewer streams, and otherwise the refusal. */
async function streamed(client: ReturnType<typeof workbenchClient>, path: string, includeIgnored: boolean, error: unknown): Promise<Snapshot> {
  if (!(error instanceof WorkbenchError && error.status === TOO_LARGE)) throw error
  try {
    return { kind: "stream", ...await client.probe(path, includeIgnored) }
  } catch (refusal) {
    throw refusal instanceof WorkbenchError && refusal.status === NOT_STREAMED ? error : refusal
  }
}

/** The tree, status and open files of the worktree `key` names, with drafts
 * kept in this tab's session storage under that key. While `active`, a watch
 * keeps them current: it pushes the git status and says which paths changed,
 * and only those are read again. Outside a `repository` there is no status
 * to read. */
export function useWorkbench(key: string, client: ReturnType<typeof workbenchClient>, active: boolean, repository = true) {
  const [listings] = useState(() => new Listings())
  const [expanded, setExpanded] = useState<Set<string>>(new Set())
  const [includeIgnored, setIncludeIgnored] = useState(false)
  const [status, setStatus] = useState<GitStatus | null>(null)
  const keepStatus = useCallback((next: GitStatus) => setStatus(previous => shared(previous, next)), [])
  const [documents, setDocuments] = useState<Record<string, Document>>(() => readDrafts(key, sessionStorage))
  const [backupFailed, setBackupFailed] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [unserved, setUnserved] = useState(false)
  const [watch, setWatch] = useState("Connecting to file watcher…")
  const [batch, setBatch] = useState(FIRST_BATCH)
  const docs = useRef(documents)
  const revision = useRef(0)
  const generation = useRef(0)
  const ready = useRef(false)
  const reads = useRef(new Map<string, number>())
  const loads = useRef(new Map<string, Promise<void>>())
  const listing = useRef(0)
  /** Whether the page shows the worktree, so its open files are read
   * without waiting for the watch, which a large tree keeps from starting. */
  const watched = useRef(active)
  watched.current = active
  const update = useCallback((path: string, change: (document: Document) => Document) => {
    if (!Object.hasOwn(docs.current, path)) return
    const previous = docs.current[path]
    const changed = change(previous)
    const next = { ...docs.current, [path]: { ...changed, revision: previous.draft === changed.draft ? previous.revision : ++revision.current } }
    docs.current = next
    setDocuments(next)
  }, [])

  const read = useCallback(async (path: string, reload = false) => {
    const request = (reads.current.get(path) ?? 0) + 1
    reads.current.set(path, request)
    const held = docs.current[path]
    const etag = !reload && held?.snapshot?.hash && !held.issue && !held.error ? `"${held.snapshot.hash}"` : undefined
    try {
      const next = await client.read(path, { include_ignored: includeIgnored, etag })
        .then(reply => reply.status === 304 ? null : snapshot(reply), (error: unknown) => streamed(client, path, includeIgnored, error))
      if (reads.current.get(path) !== request || next === null) return
      update(path, document => receiveSnapshot(document, next, reload))
    } catch (error) {
      if (reads.current.get(path) !== request) return
      update(path, document => ({ ...document, issue: error instanceof WorkbenchError && error.status === 404 ? "removed" : document.issue, error: errorMessage(error) }))
    }
  }, [client, includeIgnored, update])

  const open = useCallback((path: string) => {
    if (Object.hasOwn(docs.current, path)) return
    docs.current = { ...docs.current, [path]: { path, snapshot: null, draft: "", revision: ++revision.current, saving: false, issue: null, error: null } }
    setDocuments(docs.current)
    if (watched.current) void read(path)
  }, [read])

  const close = useCallback((path: string) => {
    const next = { ...docs.current }
    delete next[path]
    reads.current.set(path, (reads.current.get(path) ?? 0) + 1)
    docs.current = next
    setDocuments(next)
  }, [])

  /** Writes the draft of `path`, and answers whether it did. */
  const save = useCallback(async (path: string, overwrite = false): Promise<boolean> => {
    const document = docs.current[path]
    if (!document || document.saving || document.snapshot?.kind !== "text") return false
    const contents = document.draft
    update(path, current => ({ ...current, saving: true, error: null }))
    try {
      let hash = document.snapshot.hash
      if (overwrite) {
        const latest = await client.read(path, { include_ignored: includeIgnored })
        if (latest.status !== 304 && snapshot(latest).kind !== "text") throw new Error("The file is no longer UTF-8 text. Reload it before saving.")
        hash = latest.hash
      }
      const result = await client.write(path, contents, hash, includeIgnored)
      update(path, current => savedDocument(current, contents, result.hash))
      void read(path)
      return true
    } catch (error) {
      update(path, current => saveFailure(current, error))
      return false
    }
  }, [client, includeIgnored, read, update])

  const loadChildren = useCallback((path: string) => {
    const key = `${generation.current}:${path}`
    const existing = loads.current.get(key)
    if (existing) return existing
    const current = generation.current
    const pending = (async () => {
      let parent = path
      for (let depth = 0; depth < MAX_COMPRESSED_DEPTH; depth++) {
        const next = await client.tree(parent, includeIgnored)
        if (current !== generation.current) return
        const loaded = parent
        listings.set(folders => {
          const kept = shared(folders[loaded], next)
          return kept === folders[loaded] ? folders : { ...folders, [loaded]: kept }
        })
        if (path === "" || next.truncated || next.entries.length !== 1 || next.entries[0].kind !== "directory" || next.entries[0].symlink) break
        parent = next.entries[0].path
      }
    })().catch(error => {
      if (current !== generation.current) return
      if (path && error instanceof WorkbenchError && error.status === 404) {
        listings.set(folders => Object.fromEntries(Object.entries(folders).filter(([loaded]) => !within(path, loaded))))
        return
      }
      setError(errorMessage(error))
    }).finally(() => loads.current.delete(key))
    loads.current.set(key, pending)
    return pending
  }, [client, includeIgnored, listings])

  const refresh = useCallback(async (changed?: ReadonlySet<string>) => {
    const request = ++listing.current
    const parents = changed ? new Set([...changed].map(path => path.slice(0, Math.max(0, path.lastIndexOf("/"))))) : null
    const directories = [...new Set(["", ...Object.keys(listings.get())])].filter(path => !parents || parents.has(path) || changed?.has(path))
    if (request === listing.current) setError(null)
    await Promise.all(directories.map(path => loadChildren(path)))
  }, [listings, loadChildren])

  /** Catches up after this page changed the `changed` paths, or anything when
   * unset. The watch reports the change itself, so this reads the tree, the
   * status and the open files again only while it is down. */
  const settle = useCallback(async (changed?: ReadonlySet<string>) => {
    if (ready.current) return
    await Promise.all([
      refresh(changed),
      repository && client.status().then(keepStatus, (error: unknown) => setError(errorMessage(error))),
      ...Object.keys(docs.current).filter(path => !changed || changed.has(path)).map(path => read(path)),
    ])
  }, [client, keepStatus, read, refresh, repository])

  useEffect(() => {
    generation.current++
    listings.set(() => ({}))
    setExpanded(new Set())
  }, [includeIgnored, listings])

  useEffect(() => {
    if (!active) return
    ready.current = false
    for (const [path, document] of Object.entries(docs.current)) if (!document.snapshot) void read(path)
    let disposed = false
    let socket: Socket | undefined
    let retry: ReturnType<typeof setTimeout> | undefined
    let coalesce: ReturnType<typeof setTimeout> | undefined
    let delay = RECONNECT_DELAY
    let sequence: number | undefined
    const paths = new Set<string>()
    let all = false
    let git = false
    const sync = (event?: Extract<WorkbenchEvent, { type: "changes" }>) => {
      all ||= !event || event.resync || (sequence !== undefined && event.sequence !== sequence + 1)
      git ||= !event || event.git
      if (event) {
        sequence = event.sequence
        for (const path of event.paths) paths.add(path)
      }
      if (coalesce) return
      coalesce = setTimeout(() => {
        coalesce = undefined
        const told = { paths: new Set(paths), git, all }
        all = false
        git = false
        paths.clear()
        if (told.all || told.paths.size > 0) void refresh(told.all ? undefined : told.paths)
        for (const path of Object.keys(docs.current)) if (told.all || told.paths.has(path)) void read(path)
        setBatch(previous => ({ ...told, sequence: previous.sequence + 1, moved: told.git || told.all ? previous.sequence + 1 : previous.moved }))
      }, WATCH_COALESCE)
    }
    const reconnect = () => {
      if (disposed) return
      ready.current = false
      setWatch("File watcher disconnected. Reconnecting…")
      retry = setTimeout(() => { void connect() }, delay)
      delay = Math.min(delay * 2, MAX_RECONNECT_DELAY)
    }
    const connect = async () => {
      try {
        const next = await client.connect("watch", event => {
          if (disposed) return
          if (event.type === "ready") { ready.current = true; delay = RECONNECT_DELAY; sequence = undefined; setWatch(""); setUnserved(false); sync() }
          if (event.type === "changes") sync(event)
          if (event.type === "git") keepStatus(event.status)
          if (event.type === "error") setWatch(event.error)
        }, window.location.origin, includeIgnored)
        if (disposed) { next.close(); return }
        socket = next
        next.addEventListener("close", reconnect)
      } catch (error) {
        if (disposed) return
        setError(errorMessage(error))
        setUnserved(error instanceof WorkbenchError && UNSERVED.has(error.status))
        reconnect()
      }
    }
    void connect()
    return () => { disposed = true; ready.current = false; clearTimeout(retry); clearTimeout(coalesce); socket?.close() }
  }, [active, client, includeIgnored, keepStatus, read, refresh])

  useEffect(() => {
    const timer = setTimeout(() => setBackupFailed(!writeDrafts(key, docs.current, sessionStorage)), DRAFT_BACKUP_DELAY)
    return () => clearTimeout(timer)
  }, [key, documents])

  useEffect(() => {
    const prevent = (event: BeforeUnloadEvent) => {
      writeDrafts(key, docs.current, sessionStorage)
      if (Object.values(docs.current).some(document => dirty(document) || document.saving)) { event.preventDefault(); event.returnValue = "" }
    }
    window.addEventListener("beforeunload", prevent)
    return () => { window.removeEventListener("beforeunload", prevent); writeDrafts(key, docs.current, sessionStorage) }
  }, [key])

  return useMemo(
    () => ({ listings, expanded, setExpanded, includeIgnored, setIncludeIgnored, status, documents, error, unserved, watch, batch, backupFailed, open, close, read, save, update, loadChildren, refresh, settle }),
    [listings, expanded, includeIgnored, status, documents, error, unserved, watch, batch, backupFailed, open, close, read, save, update, loadChildren, refresh, settle],
  )
}

export type Workbench = ReturnType<typeof useWorkbench>
