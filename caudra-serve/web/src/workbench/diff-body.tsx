import { lazy, Suspense, useEffect, useRef, useState } from "react"

import { DiffPending } from "@/diff/pending"
import type { DiffViewProps } from "@/diff/view"
import type { CachedDiff, workbenchClient } from "./client"
import { errorMessage } from "./model"
import type { DiffQuery, FileDiff } from "./schema"

const DiffView = lazy(() => import("./diff-view"))

export type DiffState = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; value: FileDiff }

/** The diff `query` names, read again when `refresh` changes, which keeps showing the last
 * reply until the next and skips a reply the server says is unchanged; null reads nothing. */
export function useFileDiff(client: ReturnType<typeof workbenchClient>, query: DiffQuery | null, refresh?: string): DiffState {
  const [diff, setDiff] = useState<DiffState>({ kind: "loading" })
  const cached = useRef<{ key: string; diff: CachedDiff } | null>(null)
  const key = query && JSON.stringify(query)
  useEffect(() => {
    if (key === null) return
    let disposed = false
    const previous = cached.current?.key === key ? cached.current.diff : undefined
    if (!previous) setDiff({ kind: "loading" })
    client.diff(JSON.parse(key) as DiffQuery, previous).then(next => {
      if (disposed) return
      cached.current = { key, diff: next }
      if (next !== previous) setDiff({ kind: "ready", value: next.value })
    }, error => { if (!disposed) setDiff({ kind: "error", error: errorMessage(error) }) })
    return () => { disposed = true }
  }, [client, key, refresh])
  return diff
}

/** The new side as an editor holds it, which the view edits in place. */
export type DiffEdit = Required<Pick<DiffViewProps, "next" | "structure" | "onChange" | "save" | "updating">>

type DiffBodyProps = { path: string; diff: DiffState; split?: boolean; fit?: boolean; edit?: DiffEdit; actions?: Pick<DiffViewProps, "hunkActions" | "onHunkKey"> }

/** A file's change as its diff shows it. With `fit`, it is as tall as its
 * lines rather than scrolling on its own. With `edit`, its new side is a draft. */
export function DiffBody({ path, diff, split = false, fit = false, edit, actions }: DiffBodyProps) {
  return diff.kind === "loading" ? <DiffPending />
    : diff.kind === "error" ? <p role="alert" className="wb-error">{diff.error}</p>
    : diff.value.binary ? <p className="wb-empty">Binary file changed. A text diff is not available.</p>
    : !edit && diff.value.old === diff.value.new ? <p className="wb-empty">No changes in this file.</p>
    : <Suspense fallback={<DiffPending />}><DiffView path={path} old={diff.value.old} next={diff.value.new} structure={diff.value.structure} split={split} fit={fit} {...edit} {...actions} /></Suspense>
}
