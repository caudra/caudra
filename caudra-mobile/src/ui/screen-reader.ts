import { useSyncExternalStore } from "react"
import { AccessibilityInfo } from "react-native"

const listeners = new Set<() => void>()
let reading = false
let watching: { remove: () => void } | null = null

function heard(on: boolean) {
  reading = on
  for (const listener of listeners) listener()
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  if (watching === null) {
    watching = AccessibilityInfo.addEventListener("screenReaderChanged", heard)
    void AccessibilityInfo.isScreenReaderEnabled().then(heard)
  }
  return () => {
    listeners.delete(listener)
    if (listeners.size > 0) return
    watching?.remove()
    watching = null
    reading = false
  }
}

/** Whether TalkBack or VoiceOver runs, read once for every component that asks. */
export function useScreenReader(): boolean {
  return useSyncExternalStore(subscribe, () => reading)
}
