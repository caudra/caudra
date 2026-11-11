import { usePhoneLayout } from "@/hooks/use-mobile"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import type { RequestRef } from "../schema"

export function useOpenChangeRequest() {
  const open = useApp(state => state.openCenterTab)
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  return (ref: RequestRef) => {
    open({ kind: "change-request", ...ref }, { focus: true })
    if (phone) setPanel("chat")
  }
}
