import { useEffect, useMemo, useRef, useState } from "react"
import { useHostedWorkbench } from "#web/workbench/editors"

const PREVIEW_BYTES = 256 * 1024
const PREVIEW_FILES = 64
const PREVIEW_WORKERS = 4
const LINE_BREAK = /\r?\n/

type Held = { stamp: unknown; lines: string[] }

/**
 * The lines of each wanted path: an open editor's draft, else the first `PREVIEW_BYTES` read from disk for
 * up to `PREVIEW_FILES` files. A path is read again when its stamp in `wanted` changes.
 */
export function useSourceLines(key: string, wanted: ReadonlyMap<string, unknown>): Readonly<Record<string, string[]>> {
  const hosted = useHostedWorkbench(key)
  const client = hosted?.client
  const documents = hosted?.workbench.documents
  const cache = useRef<{ client: typeof client; held: Map<string, Held> }>({ client, held: new Map() })
  const [version, setVersion] = useState(0)
  useEffect(() => {
    if (!client) return
    if (cache.current.client !== client) cache.current = { client, held: new Map() }
    const { held } = cache.current
    for (const path of held.keys()) if (!wanted.has(path)) held.delete(path)
    const queue = [...wanted].filter(([path, stamp]) => held.get(path)?.stamp !== stamp && !(documents && Object.hasOwn(documents, path))).slice(0, PREVIEW_FILES)
    const cancel = new AbortController()
    let next = 0
    const work = async () => {
      while (next < queue.length && !cancel.signal.aborted) {
        const [path, stamp] = queue[next++]
        try {
          const read = await client.read(path, { range: `bytes=0-${PREVIEW_BYTES - 1}`, signal: cancel.signal })
          if (cancel.signal.aborted || read.status === 304 || read.binary) continue
          held.set(path, { stamp, lines: new TextDecoder().decode(read.bytes).split(LINE_BREAK) })
          setVersion(previous => previous + 1)
        } catch { /* Lines are optional: a location without them still opens. */ }
      }
    }
    for (let worker = 0; worker < PREVIEW_WORKERS; worker++) void work()
    return () => cancel.abort()
  }, [client, wanted])
  return useMemo(() => Object.fromEntries([...wanted].flatMap(([path, stamp]) => {
    if (documents && Object.hasOwn(documents, path)) return [[path, documents[path].draft.split(LINE_BREAK)]]
    const held = cache.current.held.get(path)
    return held && held.stamp === stamp ? [[path, held.lines]] : []
  })), [wanted, documents, version])
}
