import { UnplugIcon } from "lucide-react"

import { ServerText } from "#web/components/server-text"
import { CONNECTION_NOTES } from "@/connection/diagnosis"
import { useApp } from "@/store"

export function ConnectionBanner() {
  const unreachable = useApp((state) => state.connection === "unreachable")
  const refusal = useApp((state) => state.streamRefusal)
  const failure = useApp((state) => state.connectionFailure)
  if (!unreachable) {
    return null
  }
  return (
    <div role="alert" className="flex flex-wrap items-center gap-x-2 border-b bg-card px-3 py-2 text-xs text-destructive">
      <UnplugIcon aria-hidden className="size-3.5 shrink-0" />
      <span className="font-medium">{refusal ? "The Caudra server refused this page" : "The Caudra server is unreachable"}</span>
      <span className="min-w-0 text-destructive/90">
        {refusal ? <ServerText message={refusal} /> : failure ? CONNECTION_NOTES[failure] : "This page reconnects once the server runs again."}
      </span>
    </div>
  )
}
