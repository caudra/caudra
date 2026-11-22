import { useRef } from "react"

import { shared } from "./share"

/** `select` as a store selector that answers through `keep`, which is given
 * what it answered last, so an answer equal to that keeps its identity and
 * what renders it sees no change. `keep` defaults to {@link shared}. */
export function useKept<S, T>(select: (state: S) => T, keep: (previous: T | undefined, next: T) => T = shared): (state: S) => T {
  const last = useRef<T>(undefined)
  return (state) => (last.current = keep(last.current, select(state)))
}
