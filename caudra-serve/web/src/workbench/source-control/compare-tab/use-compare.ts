import { useEffect, useState } from "react"

import { errorMessage } from "@/lib/error-message"
import type { CompareQuery, Comparison, Mergeability } from "@/workbench/schema"
import type { Client, Loaded } from "../commit-detail"

/** How long a mergeability the server is still working out waits before it asks once more. */
export const RECHECK_MS = 3000
/** How long the working tree stays unchanged before a compare that reads it reads it again. */
export const WORKING_REREAD_MS = 400

const LOADING = { kind: "loading" } as const

/** What a mergeability check shows: the answer, or that it is still being
 * worked out after asking again. */
export type MergeCheck = Loaded<Mergeability | { state: "still_checking" }>

/** The comparison `query` names, read again whenever `reread` changes, which
 * resolves its refs again. An earlier answer stays until the next arrives. */
export function useComparison(client: Client, query: CompareQuery, reread: string): Loaded<Comparison> {
  const key = JSON.stringify(query)
  const [read, setRead] = useState<{ key: string; loaded: Loaded<Comparison> }>({ key, loaded: LOADING })
  useEffect(() => {
    let disposed = false
    client.compare(JSON.parse(key) as CompareQuery).then(
      value => { if (!disposed) setRead({ key, loaded: { kind: "ready", value } }) },
      (error: unknown) => { if (!disposed) setRead({ key, loaded: { kind: "error", error: errorMessage(error) } }) },
    )
    return () => { disposed = true }
  }, [client, key, reread])
  return read.key === key ? read.loaded : LOADING
}

/** How merging commit `head` into commit `base` goes, asked again whenever
 * `reread` changes. While the server still works it out, it asks once more
 * after {@link RECHECK_MS}. */
export function useMergeability(client: Client, base: string, head: string, reread: number): MergeCheck {
  const key = `${base}...${head}`
  const [check, setCheck] = useState<{ key: string; loaded: MergeCheck }>({ key, loaded: LOADING })
  useEffect(() => {
    let disposed = false
    let timer: ReturnType<typeof setTimeout> | undefined
    const done = (loaded: MergeCheck) => { if (!disposed) setCheck({ key, loaded }) }
    const ask = (again: boolean) => client.mergeability(base, head).then(value => {
      if (disposed) return
      if (value.state !== "checking") done({ kind: "ready", value })
      else if (!again) done({ kind: "ready", value: { state: "still_checking" } })
      else {
        done({ kind: "ready", value })
        timer = setTimeout(() => { void ask(false) }, RECHECK_MS)
      }
    }, (error: unknown) => done({ kind: "error", error: errorMessage(error) }))
    void ask(true)
    return () => { disposed = true; clearTimeout(timer) }
  }, [client, base, head, key, reread])
  return check.key === key ? check.loaded : LOADING
}
