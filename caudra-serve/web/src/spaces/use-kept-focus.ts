import { useLayoutEffect, useRef, type FocusEvent } from "react"

import { focusDropped } from "#web/composer/use-announcer"

/** Keeps the focus in a tab when the row that has it goes away, by giving it to the tab. The answer is the `onFocus` of
 * what holds the rows. */
export function useKeptFocus(): (event: FocusEvent<HTMLElement>) => void {
  const held = useRef<{ element: HTMLElement; tab: HTMLElement | null } | null>(null)
  useLayoutEffect(() => {
    if (held.current === null || held.current.element.isConnected || !focusDropped()) return
    held.current.tab?.focus({ preventScroll: true })
    held.current = null
  })
  return ({ currentTarget, target }) => {
    // React also tells of the focus in a dialog that a row opened.
    if (currentTarget.contains(target)) held.current = { element: target, tab: currentTarget.closest<HTMLElement>('[role="tabpanel"]') }
  }
}
