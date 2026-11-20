import { useSyncExternalStore } from "react"

import { maxWidthQuery, PHONE_LAYOUT_PX, SMALL_SCREEN_PX } from "#web/lib/breakpoints"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"

export function mediaQueryHook(query: string) {
  const subscribe = (onChange: () => void) => {
    const list = matchMedia(query)
    list.addEventListener("change", onChange)
    return () => list.removeEventListener("change", onChange)
  }
  const matches = () => matchMedia(query).matches
  return () => useSyncExternalStore(subscribe, matches, matches)
}

export const usePhoneLayout = mediaQueryHook(maxWidthQuery(PHONE_LAYOUT_PX))

export const useSmallScreen = mediaQueryHook(maxWidthQuery(SMALL_SCREEN_PX))

/** Whether a finger points, where pressing and holding takes the place of a right click and a drag. */
export const useCoarsePointer = mediaQueryHook(COARSE_POINTER)

/** Whether buttons take at least 44px, as `index.css` makes them on phones and touch screens. */
export const useTouchTargets = mediaQueryHook("(max-width: 767px), (pointer: coarse)")
