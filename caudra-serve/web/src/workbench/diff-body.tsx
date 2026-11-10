import { lazy, Suspense, useEffect, useState } from "react"

import type { workbenchClient } from "./client"
import { errorMessage } from "./model"
import type { DiffQuery, FileDiff } from "./schema"

const DiffView = lazy(() => import("./diff-view"))

export type DiffState = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; value: FileDiff }

/** The diff `query` names, read again when `refresh` changes; null reads nothing. */
export function useFileDiff(client: ReturnType<typeof workbenchClient>, query: DiffQuery | null, refresh?: string): DiffState {
  const [diff, setDiff] = useState<DiffState>({ kind: "loading" })
  const key = query && JSON.stringify(query)
  useEffect(() => {
    if (key === null) return
    let disposed = false
    setDiff({ kind: "loading" })
    client.diff(JSON.parse(key) as DiffQuery).then(value => { if (!disposed) setDiff({ kind: "ready", value }) }, error => { if (!disposed) setDiff({ kind: "error", error: errorMessage(error) }) })
    return () => { disposed = true }
  }, [client, key, refresh])
  return diff
}

/** A file's change as its diff shows it. With `fit`, it is as tall as its
 * lines rather than scrolling on its own. */
export function DiffBody({ path, diff, split = false, fit = false }: { path: string; diff: DiffState; split?: boolean; fit?: boolean }) {
  return diff.kind === "loading" ? <p className="wb-empty">Loading diff…</p>
    : diff.kind === "error" ? <p role="alert" className="wb-error">{diff.error}</p>
    : diff.value.binary ? <p className="wb-empty">Binary file changed. A text diff is not available.</p>
    : diff.value.old === diff.value.new ? <p className="wb-empty">No changes in this file.</p>
    : <Suspense fallback={<p className="wb-empty">Loading diff…</p>}><DiffView path={path} old={diff.value.old} next={diff.value.new} split={split} fit={fit} /></Suspense>
}
