import { useCallback, useEffect, useRef, useState } from "react"

import { Refused } from "@/lib/api"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import { KEY_FOR_OLD_ORIGIN, READ_PROVIDERS, WRITE_PROVIDERS, refusal, type FormBody, type Providers, type ProviderSchema } from "@/providers/api"
import { P, providerRefusal } from "@/providers/text"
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
  const [keysElsewhere, setKeysElsewhere] = useState(false)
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

  const change = async <Reply extends { revision: string }>(send: (revision: string) => Promise<Reply>): Promise<Reply | null> => {
    if (!data?.writable || busy || pending.current || stale || revision.current === null) return null
    pending.current = true
    setBusy(true)
    setError(null)
    setKeysElsewhere(false)
    try {
      const reply = await send(revision.current)
      revision.current = reply.revision
      setData({ ...data, revision: reply.revision })
      return reply
    } catch (e) {
      const details = refusal.safeParse(e instanceof Refused ? e.details : null)
      const stale = e instanceof Refused && e.status === 412
      setStale(stale)
      setKeysElsewhere(details.data?.kind === KEY_FOR_OLD_ORIGIN && details.data.keys_elsewhere === true)
      const holders = details.data?.nodes?.map((id) => nodes.find((n) => n.id === id)?.label ?? id)
      const message = details.data && providerRefusal(details.data.kind, details.data.code)
      setError(stale ? P.stale : [message ?? errorMessage(e), holders?.join(", ")].filter(Boolean).join(" "))
      return null
    } finally { pending.current = false; setBusy(false) }
  }
  const changed = async (send: (revision: string) => Promise<{ revision: string }>) => (await change(send)) !== null
  return { data, busy, unsupported, stale, error, keysElsewhere, clearError: () => { if (!stale) { setError(null); setKeysElsewhere(false) } }, reload: load,
    save: (slug: string, body: FormBody) => changed((rev) => client.save(node, slug, rev, body)),
    saveToml: (slug: string, toml: string, keepCredentials: boolean) => changed((rev) => client.toml(node, slug, rev, toml, keepCredentials)),
    remove: (slug: string, providerAccounts: boolean) => changed((rev) => client.remove(node, slug, rev, providerAccounts)),
    /** Renames `from` to `to`, answering the node's warnings, null when it refused. */
    rename: async (from: string, to: string) => (await change((rev) => client.rename(node, from, rev, to)))?.warnings ?? null,
  }
}
export type ProviderManager = ReturnType<typeof useProviders>
