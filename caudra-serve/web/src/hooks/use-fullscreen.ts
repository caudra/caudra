import { useSyncExternalStore } from "react"
import { toast } from "sonner"

export const FULL_SCREEN = "Full screen"
export const EXIT_FULL_SCREEN = "Exit full screen"
const FULL_SCREEN_FAILED = "The browser kept the page out of full screen"

function subscribe(onChange: () => void) {
  document.addEventListener("fullscreenchange", onChange)
  return () => document.removeEventListener("fullscreenchange", onChange)
}

const filling = () => (document.fullscreenEnabled ? document.fullscreenElement !== null : null)

/** Whether the page fills the screen, or null where the browser cannot make it. */
export function useFullscreen(): boolean | null {
  return useSyncExternalStore(subscribe, filling, filling)
}

export function toggleFullscreen() {
  const change = document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen()
  change.catch((error: unknown) => toast.error(error instanceof Error ? error.message : FULL_SCREEN_FAILED))
}
