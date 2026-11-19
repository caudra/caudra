import { usePhoneLayout } from "#web/hooks/use-mobile"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import type { RequestRef } from "@/integrations/schema"
import { normalizeHost } from "@/integrations/connection"

export function useOpenChangeRequest() {
  const open = useApp(state => state.openCenterTab)
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  return (ref: RequestRef) => {
    open({ kind: "change-request", ...ref }, { focus: true })
    if (phone) setPanel("chat")
  }
}

export function useOpenPullRequests() {
  const open = useApp(state => state.openCenterTab)
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  return (scope?: { host: string; repo: string }) => {
    open({ kind: "pull-requests", ...(scope ? { host: normalizeHost(scope.host), repo: scope.repo } : {}) }, { focus: true })
    if (phone) setPanel("chat")
  }
}
