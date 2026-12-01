import { useEffect } from "react"
import { useApp } from "@/store"

export function useIntegrations() {
  const data = useApp(state => state.integrations)
  const error = useApp(state => state.integrationsError)
  const refresh = useApp(state => state.refreshIntegrations)
  useEffect(() => { void refresh() }, [refresh])
  return { data, error, refresh }
}

/** Rechecks every connection once as the page opens. A remount while those rechecks run starts none again. */
export function useRecheckOnOpen() {
  const recheck = useApp(state => state.recheckConnections)
  useEffect(() => { void recheck() }, [recheck])
  return useApp(state => state.connectionChecks)
}
