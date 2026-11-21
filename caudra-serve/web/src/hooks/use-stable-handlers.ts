import { useLayoutEffect, useRef, useState } from "react"

type Handlers = Record<string, (...args: never[]) => unknown>

/** `handlers` as one object that keeps its identity across renders, each calling the handler of
 * the last render. A memoized list can hand it to every row, so a row renders again only when
 * its own data changes. Call the handlers from events, effects and open menus, never while the
 * component that made them renders. */
export function useStableHandlers<T extends Handlers>(handlers: T): T {
  const latest = useRef(handlers)
  useLayoutEffect(() => { latest.current = handlers })
  const [stable] = useState(() => Object.fromEntries(Object.keys(handlers).map(name =>
    [name, (...args: never[]) => latest.current[name](...args)])) as T)
  return stable
}
