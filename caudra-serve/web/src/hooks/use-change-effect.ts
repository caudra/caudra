import { useEffect, useRef, type DependencyList } from "react"

/** `useEffect` for an effect that only brings something outside React up to date with `deps`,
 * and that needs no cleanup: it runs again once they change, but not when `<Activity>` shows
 * the component again with the same. */
export function useChangeEffect(effect: () => void, deps: DependencyList) {
  const last = useRef<DependencyList | null>(null)
  useEffect(() => {
    const previous = last.current
    if (previous && previous.length === deps.length && previous.every((dep, index) => Object.is(dep, deps[index]))) return
    last.current = deps
    effect()
  }, deps)
}
