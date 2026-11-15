import { useEffect, useMemo } from "react"
import { useApp } from "@/store"
import { emptyIntelHost } from "@/store/intel"
import type { workbenchClient } from "@/workbench/client"
import type { Document } from "@/workbench/model"
import { intelClient } from "./client"
import { IntelRuntime } from "./runtime"

export function useIntelHost(key: string, client: ReturnType<typeof workbenchClient>, documents: Record<string, Document>, online: boolean) {
  const enabled = useApp(state => state.intelPreferences.enabled)
  const publish = useApp(state => state.setIntelHost)
  const runtime = useMemo(() => new IntelRuntime(intelClient(client), state => publish(key, state)), [client, key, publish])
  useEffect(() => {
    if (enabled && online) runtime.start(key)
    else publish(key, { ...emptyIntelHost(), phase: enabled ? "disconnected" : "disabled" })
    return () => { runtime.stop(key); publish(key, null) }
  }, [runtime, key, enabled, online, publish])
  useEffect(() => runtime.syncDocuments(documents), [runtime, documents])
}
