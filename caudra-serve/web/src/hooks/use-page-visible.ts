import { useSyncExternalStore } from "react"

function subscribe(onChange: () => void) {
  document.addEventListener("visibilitychange", onChange)
  return () => document.removeEventListener("visibilitychange", onChange)
}

const visible = () => !document.hidden

/** Whether the page is visible: false while its browser tab is in the background or minimized. */
export function usePageVisible(): boolean {
  return useSyncExternalStore(subscribe, visible, visible)
}
