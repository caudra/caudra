import { useContext, useLayoutEffect, useState } from "react"

import { FollowOutput } from "#web/chat/follow-output"

/** While `holding`, the element the returned ref is given never gets shorter
 * than the tallest it has been, so a running call's output cannot pull what
 * is below it up under the reader. It lets go once, when `holding` ends, from
 * its top down, and when `attempt` changes, since a run that starts over owes
 * nothing to the height of the last one. Every change in its height after the
 * first paint reaches the timeline through `FollowOutput`. */
export function useHeldHeight(holding: boolean, attempt?: number): (element: HTMLElement | null) => void {
  const [element, setElement] = useState<HTMLElement | null>(null)
  const follow = useContext(FollowOutput)
  useLayoutEffect(() => {
    if (element === null || !holding) return
    let tallest = 0
    const observer = new ResizeObserver(() => {
      const height = element.getBoundingClientRect().height
      if (height > tallest) {
        tallest = height
        element.style.minHeight = `${height}px`
      }
      follow()
    })
    observer.observe(element)
    return () => {
      observer.disconnect()
      element.style.minHeight = ""
      follow()
    }
  }, [element, holding, follow, attempt])
  return setElement
}
