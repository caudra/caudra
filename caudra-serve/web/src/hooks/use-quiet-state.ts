import { useCallback, useLayoutEffect, useRef, useState } from "react"

/** `useState` whose setter skips a value equal to the latest it holds. React draws a component
 * once more for an equal value set soon after it drew, so state a socket or an effect sets often
 * to what it already is costs a draw each time. */
export function useQuietState<T>(initial: T | (() => T)): [T, (next: T) => void] {
  const [value, setValue] = useState(initial)
  const latest = useRef(value)
  useLayoutEffect(() => {
    latest.current = value
  })
  const set = useCallback((next: T) => {
    if (Object.is(latest.current, next)) return
    latest.current = next
    setValue(() => next)
  }, [])
  return [value, set]
}
