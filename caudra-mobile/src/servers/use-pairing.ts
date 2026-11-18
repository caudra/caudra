import { useState } from "react"
import { router } from "expo-router"

import { errorMessage } from "@/lib/error-message"
import { HOME_ROUTE } from "~/navigation/routes"
import { useServers } from "~/servers/provider"

/** Signs in with a sign-in link, from a pasted link or a scanned QR code alike, then shows the server's sessions. */
export function usePairing() {
  const { pair } = useServers()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  async function submit(link: string) {
    setBusy(true)
    setError(null)
    try {
      await pair(link)
      router.dismissTo(HOME_ROUTE)
    } catch (failure) {
      setError(errorMessage(failure))
    } finally {
      setBusy(false)
    }
  }

  return { busy, error, submit }
}
