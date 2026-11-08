import { useCallback, useEffect, useRef, useState } from "react"

import { WorkbenchError, type workbenchClient } from "./client"
import { readDrafts, writeDrafts } from "./drafts"
import { registerEditors } from "./editors"
import { dirty, errorMessage, receiveSnapshot, savedDocument, saveFailure, snapshot, type Document } from "./model"
import type { GitStatus, Tree, WorkbenchEvent } from "./schema"

const RECONNECT_DELAY = 1500
const MAX_RECONNECT_DELAY = 15_000
const WATCH_COALESCE = 100
const MAX_COMPRESSED_DEPTH = 32
const DRAFT_BACKUP_DELAY = 300

export function useWorkbench(client: ReturnType<typeof workbenchClient>, active: boolean) {
  const [children, setChildren] = useState<Record<string, Tree>>({})
  const [expanded, setExpanded] = useState<Set<string>>(new Set())
  const [includeIgnored, setIncludeIgnored] = useState(false)
  const [status, setStatus] = useState<GitStatus | null>(null)
  const [documents, setDocuments] = useState<Record<string, Document>>(() => readDrafts(client.worktreeId, sessionStorage))
  const [backupFailed, setBackupFailed] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [watch, setWatch] = useState("Connecting to file watcher…")
  const [revision, setRevision] = useState(0)
  const docs = useRef(documents)
  const tree = useRef(children)
  const generation = useRef(0)
  const ready = useRef(false)
  const reads = useRef(new Map<string, number>())
  const loads = useRef(new Map<string, Promise<void>>())
  const listing = useRef(0)
  tree.current = children
  const update = useCallback((path: string, change: (document: Document) => Document) => {
    if (!Object.hasOwn(docs.current, path)) return
    const next = { ...docs.current, [path]: change(docs.current[path]) }
    docs.current = next
    setDocuments(next)
  }, [])

  const read = useCallback(async (path: string, reload = false) => {
    const request = (reads.current.get(path) ?? 0) + 1
    reads.current.set(path, request)
    try {
      const next = await client.read(path, { include_ignored: includeIgnored })
      if (reads.current.get(path) !== request || next.status === 304) return
      update(path, document => receiveSnapshot(document, snapshot(next), reload))
    } catch (error) {
      if (reads.current.get(path) !== request) return
      update(path, document => ({ ...document, issue: error instanceof WorkbenchError && error.status === 404 ? "removed" : document.issue, error: errorMessage(error) }))
    }
  }, [client, includeIgnored, update])

  const open = useCallback((path: string) => {
    if (Object.hasOwn(docs.current, path)) return
    docs.current = { ...docs.current, [path]: { path, snapshot: null, draft: "", saving: false, issue: null, error: null } }
    setDocuments(docs.current)
    if (ready.current) void read(path)
  }, [read])

  const close = (path: string) => {
    const next = { ...docs.current }
    delete next[path]
    reads.current.set(path, (reads.current.get(path) ?? 0) + 1)
    docs.current = next
    setDocuments(next)
  }

  const save = useCallback(async (path: string, overwrite = false) => {
    const document = docs.current[path]
    if (!document || document.saving || document.snapshot?.kind !== "text") return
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
      setRevision(value => value + 1)
    } catch (error) {
      update(path, current => saveFailure(current, error))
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
        setChildren(children => ({ ...children, [loaded]: next }))
        if (path === "" || next.truncated || next.entries.length !== 1 || next.entries[0].kind !== "directory" || next.entries[0].symlink) break
        parent = next.entries[0].path
      }
    })().catch(error => {
      if (current !== generation.current) return
      if (path && error instanceof WorkbenchError && error.status === 404) {
        setChildren(children => Object.fromEntries(Object.entries(children).filter(([loaded]) => loaded !== path && !loaded.startsWith(`${path}/`))))
        return
      }
      setError(errorMessage(error))
    }).finally(() => loads.current.delete(key))
    loads.current.set(key, pending)
    return pending
  }, [client, includeIgnored])

  const refresh = useCallback(async (changed?: ReadonlySet<string>) => {
    const request = ++listing.current
    const parents = changed ? new Set([...changed].map(path => path.slice(0, Math.max(0, path.lastIndexOf("/"))))) : null
    const directories = [...new Set(["", ...Object.keys(tree.current)])].filter(path => !parents || parents.has(path) || changed?.has(path))
    setError(null)
    await Promise.all([
      client.status().then(status => { if (request === listing.current) setStatus(status) }).catch(error => { if (request === listing.current) setError(errorMessage(error)) }),
      ...directories.map(path => loadChildren(path)),
    ])
  }, [client, loadChildren])

  useEffect(() => {
    generation.current++
    setChildren({})
    tree.current = {}
    setExpanded(new Set())
  }, [includeIgnored])

  useEffect(() => {
    if (!active) return
    ready.current = false
    let disposed = false
    let socket: WebSocket | undefined
    let retry: ReturnType<typeof setTimeout> | undefined
    let coalesce: ReturnType<typeof setTimeout> | undefined
    let delay = RECONNECT_DELAY
    let sequence: number | undefined
    const paths = new Set<string>()
    let all = false
    const sync = (event?: Extract<WorkbenchEvent, { type: "changes" }>) => {
      all ||= !event || event.resync || event.structural || (sequence !== undefined && event.sequence !== sequence + 1)
      if (event) {
        sequence = event.sequence
        for (const path of event.paths) paths.add(path)
      }
      if (coalesce) return
      coalesce = setTimeout(() => {
        coalesce = undefined
        void refresh(all ? undefined : paths)
        for (const path of Object.keys(docs.current)) if (all || paths.has(path)) void read(path)
        all = false
        paths.clear()
        setRevision(value => value + 1)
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
          if (event.type === "ready") { ready.current = true; delay = RECONNECT_DELAY; sequence = undefined; setWatch(""); sync() }
          if (event.type === "changes") sync(event)
          if (event.type === "error") setWatch(event.error)
        }, includeIgnored)
        if (disposed) { next.close(); return }
        socket = next
        next.addEventListener("close", reconnect)
      } catch (error) {
        if (!disposed) { setError(errorMessage(error)); reconnect() }
      }
    }
    void connect()
    return () => { disposed = true; ready.current = false; clearTimeout(retry); clearTimeout(coalesce); socket?.close() }
  }, [active, client, includeIgnored, read, refresh])

  useEffect(() => {
    const timer = setTimeout(() => setBackupFailed(!writeDrafts(client.worktreeId, docs.current, sessionStorage)), DRAFT_BACKUP_DELAY)
    return () => clearTimeout(timer)
  }, [client.worktreeId, documents])

  useEffect(() => {
    const prevent = (event: BeforeUnloadEvent) => {
      writeDrafts(client.worktreeId, docs.current, sessionStorage)
      if (Object.values(docs.current).some(document => dirty(document) || document.saving)) { event.preventDefault(); event.returnValue = "" }
    }
    window.addEventListener("beforeunload", prevent)
    return () => { window.removeEventListener("beforeunload", prevent); writeDrafts(client.worktreeId, docs.current, sessionStorage) }
  }, [client.worktreeId])

  useEffect(() => registerEditors(client.worktreeId, { documents, read, refresh }), [client.worktreeId, documents, read, refresh])

  return { children, expanded, setExpanded, includeIgnored, setIncludeIgnored, status, documents, error, watch, revision, backupFailed, open, close, read, save, update, loadChildren, refresh }
}

export type Workbench = ReturnType<typeof useWorkbench>
