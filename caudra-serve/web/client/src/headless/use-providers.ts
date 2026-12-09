import { useCallback, useEffect, useRef, useState } from "react"

import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { READ_PROVIDERS, WRITE_PROVIDERS, refusal, type FormBody, type Providers, type ProviderSchema } from "@/providers/api"
import { P } from "@/providers/text"
import { listedNodes, useApp } from "@/store"

export function useProviders(node: NodeId) {
  const client = useApp((s) => s.providersClient)
  const capabilities = useApp((s) => s.settingsClient)
  const nodes = useApp(listedNodes)
  const [data, setData] = useState<(Providers & { schema: ProviderSchema; writable: boolean }) | null>(null)
  const [unsupported, setUnsupported] = useState(false)
  const [busy, setBusy] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [stale, setStale] = useState(false)
  const revision = useRef<string | null>(null)
  const pending = useRef(false)
  const load = useCallback(async (signal?: AbortSignal) => {
    setBusy(true)
    try {
      const ops = await capabilities.operations(node, signal)
      if (!ops.includes(READ_PROVIDERS)) {
        if (!signal?.aborted) { setUnsupported(true); setData(null); revision.current = null }
        return null
      }
      const [list, schema] = await Promise.all([client.list(node, signal), client.schema(node, signal)])
      if (signal?.aborted) return null
      revision.current = list.revision
      setUnsupported(false)
      setStale(false)
      setError(null)
      setData({ ...list, schema, writable: ops.includes(WRITE_PROVIDERS) })
      return list
    } catch (e) {
      if (!signal?.aborted) setError(errorMessage(e))
      return null
    } finally { if (!signal?.aborted) setBusy(false) }
  }, [node, client, capabilities])
  useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const change = async (send: (revision: string) => Promise<{ revision: string }>) => {
    if (!data?.writable || busy || pending.current || stale || revision.current === null) return false
    pending.current = true
    setBusy(true)
    setError(null)
    try {
      const reply = await send(revision.current)
      revision.current = reply.revision
      setData({ ...data, revision: reply.revision })
      return true
    } catch (e) {
      const details = refusal.safeParse(e instanceof Refused ? e.details : null)
      const stale = e instanceof Refused && e.status === 412
      setStale(stale)
      const holders = details.data?.nodes?.map((id) => nodes.find((n) => n.id === id)?.label ?? id)
      setError(stale ? P.stale : [errorMessage(e), holders?.join(", ")].filter(Boolean).join(" "))
      return false
    } finally { pending.current = false; setBusy(false) }
  }
  return { data, busy, unsupported, stale, error, clearError: () => { if (!stale) setError(null) }, reload: load,
    save: (slug: string, body: FormBody) => change((rev) => client.save(node, slug, rev, body)),
    saveToml: (slug: string, toml: string) => change((rev) => client.toml(node, slug, rev, toml)),
    remove: (slug: string, credentials: boolean) => change((rev) => client.remove(node, slug, rev, credentials)),
  }
}
export type ProviderManager = ReturnType<typeof useProviders>
