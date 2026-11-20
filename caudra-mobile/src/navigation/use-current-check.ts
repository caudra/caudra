import { useCallback, useEffect, useRef } from "react"

/**
 * Starts a check, before an await, that answers after it whether the screen is still the one it
 * began on: shown the whole time, still mounted, and with the same `scope`.
 */
export function useCurrentCheck(shown: boolean, scope?: unknown): () => () => boolean {
  const generation = useRef(0)
  const visible = useRef(shown)
  useEffect(() => {
    visible.current = shown
    return () => {
      visible.current = false
      generation.current++
    }
  }, [shown, scope])
  return useCallback(() => {
    const began = generation.current
    return () => visible.current && generation.current === began
  }, [])
}
