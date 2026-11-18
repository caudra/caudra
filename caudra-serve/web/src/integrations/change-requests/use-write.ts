import { useRef, useState } from "react"
import { IntegrationError } from "@/integrations/schema"

export type WriteAction = { busy: boolean; error?: unknown; run: (operation: () => Promise<unknown>) => Promise<boolean> }

export function useWrite(refresh: () => void) {
  const pending = useRef(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<unknown>(null)
  const run = async (operation: () => Promise<unknown>) => {
    if (pending.current) return false
    pending.current = true
    setBusy(true)
    setError(null)
    try {
      await operation()
      refresh()
      return true
    } catch (error) {
      setError(error)
      if (error instanceof IntegrationError && error.reason === "conflict") refresh()
      return false
    } finally { pending.current = false; setBusy(false) }
  }
  return { busy, error, run }
}
