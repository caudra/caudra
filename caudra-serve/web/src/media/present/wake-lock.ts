import { useEffect } from "react"

const IGNORE = () => {}

/** Keeps the screen awake while mounted, where the browser lets a page: the browser drops the lock
 * when the page is hidden, so it is asked for again once the page shows. */
export function useWakeLock() {
  useEffect(() => {
    if (!("wakeLock" in navigator)) return
    let lock: WakeLockSentinel | null = null
    let held = true
    const request = () => {
      if (document.visibilityState !== "visible") return
      navigator.wakeLock.request("screen").then((sentinel) => {
        if (held) lock = sentinel
        else void sentinel.release().catch(IGNORE)
      }, IGNORE)
    }
    request()
    document.addEventListener("visibilitychange", request)
    return () => {
      held = false
      document.removeEventListener("visibilitychange", request)
      void lock?.release().catch(IGNORE)
    }
  }, [])
}
