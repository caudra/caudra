import { useLayoutEffect, useRef } from "react"

// Radix returns focus only to its own Trigger, so a dialog opened from state records its opener.
// The layout effect reads it before the dialog moves focus inside. If focus already moved elsewhere,
// such as to the composer a dialog action focused, it stays there.
export function useFocusReturn(open: boolean) {
  const opener = useRef<HTMLElement | null>(null)
  useLayoutEffect(() => {
    if (open && document.activeElement instanceof HTMLElement)
      opener.current = document.activeElement
  }, [open])
  return (event: Event) => {
    const target = opener.current
    opener.current = null
    const focused = document.activeElement
    const moved =
      focused && focused !== document.body && !(event.target as Node | null)?.contains(focused)
    if (!target?.isConnected || moved) return
    event.preventDefault()
    target.focus()
  }
}
