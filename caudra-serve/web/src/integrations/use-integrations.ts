import { useEffect } from "react"
import { useApp } from "@/store"

export function useIntegrations() {
  const data = useApp(state => state.integrations)
  const error = useApp(state => state.integrationsError)
  const refresh = useApp(state => state.refreshIntegrations)
  useEffect(() => { void refresh() }, [refresh])
  return { data, error, refresh }
}
