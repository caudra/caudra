import { useLayoutEffect, useRef, type FocusEvent } from "react"

import { focusDropped } from "#web/composer/use-announcer"

/** Moves the focus to the tab around when the element that has it goes away, or outside of tabs to the element whose
 * `onFocus` the answer is. While that element has a dialog open, this waits until the dialog closes. */
export function useKeptFocus(dialogOpen = false): (event: FocusEvent<HTMLElement>) => void {
  const held = useRef<{ element: HTMLElement; around: HTMLElement } | null>(null)
  useLayoutEffect(() => {
    if (dialogOpen || held.current === null || held.current.element.isConnected || !focusDropped()) return
    held.current.around.focus({ preventScroll: true })
    held.current = null
  })
  return ({ currentTarget, target }) => {
    // React also tells of the focus in a dialog that a row opened.
    if (currentTarget.contains(target)) held.current = { element: target, around: currentTarget.closest<HTMLElement>('[role="tabpanel"], [tabindex="-1"]') ?? currentTarget }
  }
}
