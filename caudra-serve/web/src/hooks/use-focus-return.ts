import { useLayoutEffect, useRef } from "react"

import { wouldOpenKeyboard } from "#web/lib/soft-keyboard"

/** Follow open menus back to their trigger. A menu's label can be a heading inside it. */
export function invoker(): HTMLElement | null {
  let element = document.activeElement instanceof HTMLElement ? document.activeElement : null
  while (element) {
    const menu = element.closest('[role="menu"]')
    if (!menu) break
    element = menu.id ? document.querySelector<HTMLElement>(`[aria-controls="${CSS.escape(menu.id)}"]`) : null
  }
  return element
}

// Radix returns focus only to its own Trigger, so a dialog opened from state records its opener.
// The layout effect reads it before the dialog moves focus inside. If focus already moved elsewhere,
// such as to the composer a dialog action focused, it stays there. A text field whose keyboard is
// down stays unfocused, since only a finger on it raises the keyboard.
export function useFocusReturn(open: boolean) {
  const opener = useRef<HTMLElement | null>(null)
  useLayoutEffect(() => {
    if (open) opener.current = invoker()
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
