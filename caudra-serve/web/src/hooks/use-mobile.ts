import { useSyncExternalStore } from "react"

import { maxWidthQuery, PHONE_LAYOUT_PX, SMALL_SCREEN_PX } from "@/lib/breakpoints"

function mediaQueryHook(query: string) {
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
