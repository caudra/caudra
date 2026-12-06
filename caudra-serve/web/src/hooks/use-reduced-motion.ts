import { useSyncExternalStore } from "react"

const REDUCED_MOTION = "(prefers-reduced-motion: reduce)"

function subscribe(onChange: () => void) {
  const query = matchMedia(REDUCED_MOTION)
  query.addEventListener("change", onChange)
  return () => query.removeEventListener("change", onChange)
}

const reduced = () => matchMedia(REDUCED_MOTION).matches

/** Whether the reader asked for reduced motion, which animations that CSS cannot turn off follow. */
export function useReducedMotion(): boolean {
  return useSyncExternalStore(subscribe, reduced, reduced)
}
