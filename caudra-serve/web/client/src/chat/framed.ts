import { useLayoutEffect, useMemo, useRef, useSyncExternalStore, type RefObject } from "react"

/** A store a reader subscribes to and reads whole. */
export interface Source<S> {
  subscribe: (heard: () => void) => () => void
  get: () => S
}

type Reading<S, T> = { pick: (state: S | undefined) => T; same: (a: T, b: T) => boolean }

/** What `pick` reads of `source`, read again at most once a frame however often
 * it changes, so a stream that changes many times a frame draws its reader once.
 * The value stays the same until `same` says it changed. A change of `key`
 * says `pick` reads something else, which it reads at once.
 *
 * A value read in a frame renders before that frame's layout, never during its
 * resize observers, where a reader that grew after the timeline placed the rows
 * below it would leave them a frame behind. */
export function useFramed<S, T>(source: Source<S> | null, pick: (state: S | undefined) => T, key: string, same: (a: T, b: T) => boolean = Object.is): T {
  const latest = useRef<Reading<S, T>>({ pick, same })
  useLayoutEffect(() => {
    latest.current = { pick, same }
  })
  const framed = useMemo(() => framedValue(source, pick(source?.get()), latest), [source, key])
  return useSyncExternalStore(framed.subscribe, framed.get, framed.get)
}

/** `first`, then what `latest` picks of `source` once a frame while subscribed. */
function framedValue<S, T>(source: Source<S> | null, first: T, latest: RefObject<Reading<S, T>>) {
  let value = first
  return {
    get: () => value,
    subscribe(changed: () => void) {
      if (source === null) return () => undefined
      let frame: number | null = null
      const read = () => {
        frame = null
        const next = latest.current.pick(source.get())
        if (latest.current.same(value, next)) return
        value = next
        changed()
      }
      const heard = () => {
        frame ??= requestAnimationFrame(read)
      }
      const stop = source.subscribe(heard)
      heard()
      return () => {
        stop()
        if (frame !== null) cancelAnimationFrame(frame)
      }
    },
  }
}
