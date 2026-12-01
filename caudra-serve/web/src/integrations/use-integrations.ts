import { useEffect, useRef, useState } from "react"
import type { Connection } from "@/integrations/schema"
import { useApp } from "@/store"

export function useIntegrations() {
  const data = useApp(state => state.integrations)
  const error = useApp(state => state.integrationsError)
  const refresh = useApp(state => state.refreshIntegrations)
  useEffect(() => { void refresh() }, [refresh])
  return { data, error, refresh }
}

/** Rechecks every connection in `connections` once, when it first arrives, all at once, then reads the list again
 * once they all answered. Returns the connections still being checked. */
export function useRecheckOnOpen(connections: readonly Connection[] | undefined): ReadonlySet<string> {
  const client = useApp(state => state.integrationsClient)
  const refresh = useApp(state => state.refreshIntegrations)
  const [checking, setChecking] = useState<ReadonlySet<string>>(new Set())
  const started = useRef(false)
  useEffect(() => {
    if (started.current || connections === undefined) return
    started.current = true
    const ids = connections.map(connection => connection.id)
    if (ids.length === 0) return
    setChecking(new Set(ids))
    void Promise.allSettled(ids.map(id => client.probe(id))).then(() => refresh()).finally(() => setChecking(new Set()))
  }, [connections, client, refresh])
  return checking
}
