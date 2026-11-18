import { useEffect, useId, useState } from "react"
import { useApp } from "@/store"
import { intelRuntime } from "./runtime"
import type { DocumentSymbol } from "@/intel/schema"

const QUERY_DELAY_MS = 180

export function useSymbols(key: string, path: string | null) {
  const state = useApp(state => state.intel[key])
  const enabled = useApp(state => state.intelPreferences.enabled)
  const channel = useId()
  const identity = `${key}:${path}:${state?.epoch}:${state?.overlays[path ?? ""]}:${state?.status?.generation}:${enabled}:${state?.phase}`
  const [answer, setAnswer] = useState<{ identity: string; symbols: DocumentSymbol[]; truncated: boolean } | null>(null)
  const [finished, setFinished] = useState("")
  useEffect(() => {
    if (!path || !enabled || state?.phase !== "connected") return
    const cancel = new AbortController()
    const timer = setTimeout(() => {
      void intelRuntime(key)?.query("document-symbols", { path }, { signal: cancel.signal, channel }).then(reply => {
        if (cancel.signal.aborted) return
        setFinished(identity)
        if (reply?.kind === "documentSymbols") setAnswer({ identity, symbols: reply.result, truncated: reply.truncated })
      })
    }, QUERY_DELAY_MS)
    return () => { clearTimeout(timer); cancel.abort() }
  }, [identity, channel])
  return { symbols: answer?.identity === identity ? answer.symbols : [], truncated: answer?.identity === identity && answer.truncated, loading: Boolean(path && enabled && state?.phase === "connected" && finished !== identity) }
}
