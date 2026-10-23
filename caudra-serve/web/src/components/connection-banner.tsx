import { UnplugIcon } from "lucide-react"

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { useShell } from "@/store"

export function ConnectionBanner() {
  const unreachable = useShell((state) => state.connection === "unreachable")
  if (!unreachable) {
    return null
  }
  return (
    <Alert variant="destructive" className="rounded-none border-x-0 border-t-0">
      <UnplugIcon />
      <AlertTitle>The Caudra server is unreachable</AlertTitle>
      <AlertDescription>
        This page reconnects once the server runs again.
      </AlertDescription>
    </Alert>
  )
}
