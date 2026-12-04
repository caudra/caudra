import { useEffect } from "react"

/** Moves focus to `element` once it shows, and back to where focus was once it goes. */
export function useFocusInside(element: HTMLElement | null) {
  useEffect(() => {
    if (!element) return
    const was = document.activeElement
    element.focus({ preventScroll: true })
    return () => {
      if (was instanceof HTMLElement && was.isConnected) was.focus({ preventScroll: true })
    }
  }, [element])
}
