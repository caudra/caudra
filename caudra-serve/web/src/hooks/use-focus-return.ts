import { useLayoutEffect, useRef } from "react"

import { wouldOpenKeyboard } from "#web/lib/soft-keyboard"

/** The button that opened the menu `element` is an item of. The item goes when its menu closes. */
function menuTrigger(element: HTMLElement): HTMLElement | null {
  const id = element.closest('[role="menu"]')?.getAttribute("aria-labelledby")
  return id ? document.getElementById(id) : null
}

// Radix returns focus only to its own Trigger, so a dialog opened from state records its opener.
// The layout effect reads it before the dialog moves focus inside. If focus already moved elsewhere,
// such as to the composer a dialog action focused, it stays there. A text field whose keyboard is
// down stays unfocused, since only a finger on it raises the keyboard.
export function useFocusReturn(open: boolean) {
  const opener = useRef<HTMLElement | null>(null)
  useLayoutEffect(() => {
    if (open && document.activeElement instanceof HTMLElement)
      opener.current = menuTrigger(document.activeElement) ?? document.activeElement
  }, [open])
  return (event: Event) => {
    const target = opener.current
    opener.current = null
    const focused = document.activeElement
    const moved =
      focused && focused !== document.body && !(event.target as Node | null)?.contains(focused)
    if (!target?.isConnected || moved || wouldOpenKeyboard(target)) return
    event.preventDefault()
    target.focus()
  }
}
