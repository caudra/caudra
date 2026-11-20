import { useCallback, useRef, useState } from "react"

import { failure } from "@/controls/model"

export type Said = { text: string; failed: boolean } | null

/** Runs one control at a time and keeps what it said: its result, or the
 * owner's refusal in its own words. */
export function useControl() {
  const [said, setSaid] = useState<Said>(null)
  const [pending, setPending] = useState(false)
  const running = useRef(false)
  const run = useCallback(async (action: () => Promise<string | null>) => {
    if (running.current) return
    running.current = true
    setPending(true)
    try {
      const text = await action()
      setSaid(text === null ? null : { text, failed: false })
    } catch (error) {
      setSaid({ text: failure(error), failed: true })
    } finally {
      running.current = false
      setPending(false)
    }
  }, [])
  return { said, pending, run }
}
