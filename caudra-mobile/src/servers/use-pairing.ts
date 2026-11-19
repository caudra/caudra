import { useEffect, useRef, useState } from "react"
import { router } from "expo-router"

import { errorMessage } from "@/lib/error-message"
import { HOME_ROUTE } from "~/navigation/routes"
import { useServers } from "~/servers/provider"

const PAIR_TIMEOUT_MS = 20_000
const TIMEOUT = "Sign-in timed out. Check the network and scan a fresh code."

/** Signs in with a sign-in link, from a pasted link or a scanned QR code alike, then shows the server's sessions. */
export function usePairing() {
  const { pair } = useServers()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const attempt = useRef<AbortController | null>(null)
  useEffect(() => () => { attempt.current?.abort(); attempt.current = null }, [])

  function cancel() {
    attempt.current?.abort()
    attempt.current = null
    setBusy(false)
  }

  async function submit(link: string) {
    if (attempt.current) return
    const controller = new AbortController()
    attempt.current = controller
    const deadline = setTimeout(() => {
      if (attempt.current !== controller) return
      cancel()
      setError(TIMEOUT)
    }, PAIR_TIMEOUT_MS)
    setBusy(true)
    setError(null)
    try {
      await pair(link, controller.signal)
      if (!controller.signal.aborted) router.dismissTo(HOME_ROUTE)
    } catch (failure) {
      if (!controller.signal.aborted) setError(errorMessage(failure))
    } finally {
      clearTimeout(deadline)
      if (attempt.current === controller) {
        attempt.current = null
        setBusy(false)
      }
    }
  }

  return { busy, error, submit, cancel }
}
