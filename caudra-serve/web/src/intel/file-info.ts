import { useEffect, useState } from "react"
import { useApp } from "@/store"
import { useHostedWorkbench, type HostedWorkbench } from "@/workbench/editors"
import { fileInfo } from "./client"

type Info = Awaited<ReturnType<typeof fileInfo>>
const CACHE_LIMIT = 64
const TIMEOUT_MS = 8000
const cache = new WeakMap<HostedWorkbench["client"], { generation: string; paths: Map<string, Promise<Info>> }>()

export function useFileInfo(key: string, path: string | null) {
  const hosted = useHostedWorkbench(key)
  const state = useApp(state => state.intel[key])
  const enabled = useApp(state => state.intelPreferences.enabled)
  const generation = `${state?.epoch}:${state?.status?.state}:${state?.status?.generation}`
  const identity = `${key}:${path}:${generation}`
  const [answer, setAnswer] = useState<{ identity: string; info: Info } | null>(null)
  useEffect(() => {
    if (!hosted || !path || !enabled || state?.phase !== "connected") return
    let disposed = false
    let held = cache.get(hosted.client)
    if (!held || held.generation !== generation) { held = { generation, paths: new Map() }; cache.set(hosted.client, held) }
    let pending = held.paths.get(path)
    if (!pending) {
      if (held.paths.size >= CACHE_LIMIT) held.paths.delete(held.paths.keys().next().value!)
      pending = fileInfo(hosted.client, path, AbortSignal.timeout(TIMEOUT_MS))
      held.paths.set(path, pending)
    }
    void pending.then(info => { if (!disposed) setAnswer({ identity, info }) }, () => { held.paths.delete(path) })
    return () => { disposed = true }
  }, [hosted?.client, identity, enabled, state?.phase])
  return enabled && state?.phase === "connected" && answer?.identity === identity ? answer.info : undefined
}
