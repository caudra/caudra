import { useEffect, useLayoutEffect, useRef, useState } from "react"

/** A store a reader subscribes to and reads whole. */
export interface Source<S> {
  subscribe: (heard: () => void) => () => void
  get: () => S
}

/** What `pick` reads of `source`, read again at most once a frame however often
 * it changes, so a stream that changes many times a frame draws its reader once.
 * The value stays the same until `same` says it changed. A change of `key`
 * says `pick` reads something else, which it reads at once. */
export function useFramed<S, T>(source: Source<S> | null, pick: (state: S | undefined) => T, key: string, same: (a: T, b: T) => boolean = Object.is): T {
  const [held, setHeld] = useState(() => ({ key, value: pick(source?.get()) }))
  const latest = useRef({ pick, same })
  useLayoutEffect(() => {
    latest.current = { pick, same }
  })
  if (held.key !== key) setHeld({ key, value: pick(source?.get()) })
  useEffect(() => {
    if (source === null) return
    let frame: number | null = null
    const read = () => {
      frame = null
      const next = latest.current.pick(source.get())
      setHeld((shown) => (latest.current.same(shown.value, next) ? shown : { key: shown.key, value: next }))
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
  }, [source])
  return held.key === key ? held.value : pick(source?.get())
}
