import { useEffect, useState } from "react"

import { SIDES, type BinarySource } from "#web/binary/source"
import { errorMessage } from "@/lib/error-message"
import type { Sides, VisualKind } from "./kind"

export const LOADING_SIDES = "Loading…"
export const COMPARING = "Comparing…"
const NOTE = "px-3 py-6 text-center text-xs"

type Loaded<Side> = { source: BinarySource; sides: Sides<Side> } | { source: BinarySource; error: string }
type Compared<Side, Changes, Options> = { sides: Sides<Side>; options: Options; changes: Changes } | { sides: Sides<Side>; options: Options; error: string }

/** The Visual diff of `kind`: both sides read and compared, then drawn by the kind's view. A side the
 * kind refuses, or a comparison that fails, shows why in its place. */
export function visualPane<Side, Changes, Options>(kind: VisualKind<Side, Changes, Options>) {
  return function VisualPane({ source }: { source: BinarySource }) {
    const [loaded, setLoaded] = useState<Loaded<Side> | null>(null)
    const [options, setOptions] = useState(kind.options)
    const [compared, setCompared] = useState<Compared<Side, Changes, Options> | null>(null)

    useEffect(() => {
      const controller = new AbortController()
      const { signal } = controller
      const taken: Side[] = []
      Promise.all(SIDES.map(async side => {
        if (!source.side(side)) return null
        const read = await kind.load(source, side, signal)
        if (signal.aborted) kind.release?.(read)
        else taken.push(read)
        return read
      })).then(
        ([old, next]) => { if (!signal.aborted) setLoaded({ source, sides: { old, new: next } }) },
        error => { if (!signal.aborted) setLoaded({ source, error: errorMessage(error) }) },
      )
      return () => {
        controller.abort()
        for (const side of taken) kind.release?.(side)
      }
    }, [source])

    const sides = loaded?.source === source && "sides" in loaded ? loaded.sides : null
    useEffect(() => {
      if (!sides) return
      const controller = new AbortController()
      kind.compare(sides, options, controller.signal).then(
        changes => { if (!controller.signal.aborted) setCompared({ sides, options, changes }) },
        error => { if (!controller.signal.aborted) setCompared({ sides, options, error: errorMessage(error) }) },
      )
      return () => controller.abort()
    }, [sides, options])

    if (loaded?.source === source && "error" in loaded) return <p role="alert" className={`${NOTE} text-destructive`}>{loaded.error}</p>
    if (!sides) return <p role="status" className={`${NOTE} text-muted-foreground`}>{LOADING_SIDES}</p>
    const shown = compared?.sides === sides ? compared : null
    if (shown && "error" in shown) return <p role="alert" className={`${NOTE} text-destructive`}>{shown.error}</p>
    if (!shown) return <p role="status" className={`${NOTE} text-muted-foreground`}>{COMPARING}</p>
    return <kind.View source={source} sides={sides} changes={shown.changes} options={options} setOptions={setOptions} />
  }
}
