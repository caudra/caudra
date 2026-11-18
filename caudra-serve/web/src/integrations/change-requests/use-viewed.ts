import { useEffect, useRef, useState } from "react"
import { toast } from "sonner"
import { useApp } from "@/store"
import type { RequestRef, ViewedFile } from "@/integrations/schema"
import { settleViewed, VIEWED_BATCH_MS, viewedRange, viewedValue, type ViewedEdit } from "./extras-model"

export const VIEWED_FAILED = "Could not update viewed files"

export function useViewed(request: RequestRef, server: ViewedFile[]) {
  const client = useApp(state => state.integrationsClient)
  const [edits, setEdits] = useState<Record<string, ViewedEdit>>({})
  const queue = useRef<Record<string, ViewedEdit>>({})
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const active = useRef(false)
  const version = useRef(0)
  const last = useRef<string | null>(null)
  const [saved, setSaved] = useState<{ server: ViewedFile[]; values: Record<string, boolean> }>({ server, values: {} })
  const values = saved.server === server ? saved.values : {}
  const state = (path: string) => viewedValue(path in values ? values[path] ? "viewed" : "unviewed" : server.find(file => file.path === path)?.state, edits[path])
  const latestServer = useRef(server)
  latestServer.current = server
  const flush = async () => {
    timer.current = null
    if (active.current || !Object.keys(queue.current).length) return
    active.current = true
    const batch = queue.current
    queue.current = {}
    for (const viewed of [true, false]) {
      const group = Object.fromEntries(Object.entries(batch).filter(([, edit]) => edit.viewed === viewed))
      const paths = Object.keys(group)
      if (!paths.length) continue
      try {
        for (let start = 0; start < paths.length; start += 1000) await client.setViewed(request, paths.slice(start, start + 1000), viewed)
        setSaved(previous => ({ server: latestServer.current, values: { ...(previous.server === latestServer.current ? previous.values : {}), ...Object.fromEntries(paths.map(path => [path, viewed])) } }))
      } catch { toast.error(VIEWED_FAILED) }
      setEdits(previous => settleViewed(previous, group))
    }
    active.current = false
    if (Object.keys(queue.current).length && timer.current === null) timer.current = setTimeout(() => { void flush() }, VIEWED_BATCH_MS)
  }
  const flushRef = useRef(flush)
  flushRef.current = flush
  useEffect(() => () => { if (timer.current !== null) clearTimeout(timer.current); void flushRef.current() }, [])
  const toggle = (paths: string[], path: string, shift: boolean) => {
    const viewed = state(path) !== "viewed"
    const range = viewedRange(paths, last.current, path, shift)
    last.current = path
    const edit = { version: ++version.current, viewed }
    const changes = Object.fromEntries(range.map(path => [path, edit]))
    Object.assign(queue.current, changes)
    setEdits(previous => ({ ...previous, ...changes }))
    if (timer.current === null) timer.current = setTimeout(() => { void flushRef.current() }, VIEWED_BATCH_MS)
  }
  return { state, toggle }
}
