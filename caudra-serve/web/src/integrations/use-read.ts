import { useEffect, useState } from "react"
import { usePageVisible } from "#web/hooks/use-page-visible"

const REFRESH_MS = 60_000

export function useIntegrationRead<T>(load: () => Promise<T>, enabled = true, poll = false) {
  const visible = usePageVisible()
  const [attempt, setAttempt] = useState(0)
  const [result, setResult] = useState<{ load: typeof load; data: T | null; error: unknown }>({ load, data: null, error: null })
  useEffect(() => {
    if (!enabled || !visible) return
    let cancelled = false
    let pending = false
    const read = async () => {
      if (pending) return
      pending = true
      try {
        const data = await load()
        if (!cancelled) setResult({ load, data, error: null })
      } catch (error) {
        if (!cancelled) setResult(previous => ({ load, data: previous.load === load ? previous.data : null, error }))
      } finally { pending = false }
    }
    void read()
    if (!poll) return () => { cancelled = true }
    const focus = () => { void read() }
    window.addEventListener("focus", focus)
    const timer = setInterval(focus, REFRESH_MS)
    return () => { cancelled = true; window.removeEventListener("focus", focus); clearInterval(timer) }
  }, [load, enabled, visible, poll, attempt])
  return { data: result.load === load ? result.data : null, error: result.load === load ? result.error : null, refresh: () => setAttempt(value => value + 1) }
}
