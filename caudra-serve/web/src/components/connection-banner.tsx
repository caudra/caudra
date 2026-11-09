import { UnplugIcon } from "lucide-react"

import { ServerText } from "@/components/server-text"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { useApp } from "@/store"

export function ConnectionBanner() {
  const unreachable = useApp((state) => state.connection === "unreachable")
  const refusal = useApp((state) => state.streamRefusal)
  if (!unreachable) {
    return null
  }
  return (
    <Alert variant="destructive" className="rounded-none border-x-0 border-t-0">
      <UnplugIcon />
      <AlertTitle>{refusal ? "The Caudra server refused this page" : "The Caudra server is unreachable"}</AlertTitle>
      <AlertDescription>
        {refusal ? <ServerText message={refusal} /> : "This page reconnects once the server runs again."}
      </AlertDescription>
    </Alert>
  )
}
