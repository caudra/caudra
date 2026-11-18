import { useEffect, useState } from "react"
import { useApp } from "@/store"
import { hostedWorkbench, useHosted, type HostedWorkbench } from "#web/workbench/editors"
import { fileInfo } from "./client"

type Info = Awaited<ReturnType<typeof fileInfo>>
const CACHE_LIMIT = 64
const TIMEOUT_MS = 8000
const cache = new WeakMap<HostedWorkbench["client"], { generation: string; paths: Map<string, Promise<Info>> }>()

export function useFileInfo(key: string, path: string | null) {
  const client = useHosted(() => hostedWorkbench(key)?.client)
  const phase = useApp(state => state.intel[key]?.phase)
  const enabled = useApp(state => state.intelPreferences.enabled)
  const generation = useApp(state => `${state.intel[key]?.epoch}:${state.intel[key]?.status?.state}:${state.intel[key]?.status?.generation}`)
  const identity = `${key}:${path}:${generation}`
  const [answer, setAnswer] = useState<{ identity: string; info: Info } | null>(null)
  useEffect(() => {
    if (!client || !path || !enabled || phase !== "connected") return
    let disposed = false
    let held = cache.get(client)
    if (!held || held.generation !== generation) { held = { generation, paths: new Map() }; cache.set(client, held) }
    let pending = held.paths.get(path)
    if (!pending) {
      if (held.paths.size >= CACHE_LIMIT) held.paths.delete(held.paths.keys().next().value!)
      pending = fileInfo(client, path, AbortSignal.timeout(TIMEOUT_MS))
      held.paths.set(path, pending)
    }
    void pending.then(info => { if (!disposed) setAnswer({ identity, info }) }, () => { held.paths.delete(path) })
    return () => { disposed = true }
  }, [client, identity, enabled, phase])
  return enabled && phase === "connected" && answer?.identity === identity ? answer.info : undefined
}
