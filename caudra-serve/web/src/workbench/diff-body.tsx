import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"

import type { BinarySource } from "#web/binary/source"
import { BINARY_CHANGED } from "#web/binary/summary"
import { DiffPending } from "#web/diff/pending"
import type { DiffViewProps } from "#web/diff/view"
import { workbenchBinarySource } from "./binary-source"
import type { CachedDiff, workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import type { BinarySides, DiffQuery, FileDiff } from "@/workbench/schema"

const DiffView = lazy(() => import("./diff-view"))
const BinaryDiff = lazy(async () => ({ default: (await import("#web/binary/diff")).BinaryDiff }))
const BinaryHex = lazy(async () => ({ default: (await import("#web/binary/hex")).BinaryHex }))

type Client = ReturnType<typeof workbenchClient>
export type DiffState = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; value: FileDiff }

/** The diff `query` names, read again when `refresh` changes, which keeps showing the last
 * reply until the next and skips a reply the server says is unchanged; null reads nothing.
 * `<Activity>` showing it again reads nothing new. */
export function useFileDiff(client: Client, query: DiffQuery | null, refresh?: string): DiffState {
  const [diff, setDiff] = useState<DiffState>({ kind: "loading" })
  const cached = useRef<{ key: string; diff: CachedDiff } | null>(null)
  const shown = useRef<{ client: Client; key: string; refresh?: string } | null>(null)
  const key = query && JSON.stringify(query)
  useEffect(() => {
    if (key === null) return
    const read = shown.current
    if (read?.client === client && read.key === key && read.refresh === refresh) return
    shown.current = null
    let disposed = false
    const previous = cached.current?.key === key ? cached.current.diff : undefined
    if (!previous) setDiff({ kind: "loading" })
    client.diff(JSON.parse(key) as DiffQuery, previous).then(next => {
      if (disposed) return
      cached.current = { key, diff: next }
      shown.current = { client, key, refresh }
      if (next !== previous) setDiff({ kind: "ready", value: next.value })
    }, error => { if (!disposed) setDiff({ kind: "error", error: errorMessage(error) }) })
    return () => { disposed = true }
  }, [client, key, refresh])
  return diff
}

/** The new side as an editor holds it, which the view edits in place. */
export type DiffEdit = Required<Pick<DiffViewProps, "next" | "structure" | "onChange" | "save" | "updating">>

/** Where a diff was read from, which a binary file's previews read its sides from too. */
export type DiffOrigin = { client: Client; query: DiffQuery }

type DiffBodyProps = { path: string; diff: DiffState; origin?: DiffOrigin; split?: boolean; fit?: boolean; reserve?: string; edit?: DiffEdit; actions?: Pick<DiffViewProps, "hunkActions" | "onHunkKey"> }

/** A file's change as its diff shows it. With `fit`, it is as tall as its
 * lines rather than scrolling on its own, and holds `reserve` until it draws
 * them. With `edit`, its new side is a draft. */
export function DiffBody({ path, diff, origin, split = false, fit = false, reserve, edit, actions }: DiffBodyProps) {
  return diff.kind === "loading" ? <DiffPending reserve={reserve} />
    : diff.kind === "error" ? <p role="alert" className="wb-error">{diff.error}</p>
    : diff.value.binary ? diff.value.sides && origin ? <WorkbenchBinaryDiff origin={origin} sides={diff.value.sides} /> : <p className="wb-empty">{BINARY_CHANGED}</p>
    : !edit && diff.value.old === diff.value.new ? <p className="wb-empty">No changes in this file.</p>
    : <Suspense fallback={<DiffPending reserve={reserve} />}><DiffView path={path} old={diff.value.old} next={diff.value.new} structure={diff.value.structure} split={split} fit={fit} reserve={reserve} {...edit} {...actions} /></Suspense>
}

function WorkbenchBinaryDiff({ origin: { client, query }, sides }: { origin: DiffOrigin; sides: BinarySides }) {
  const key = JSON.stringify(query)
  const source = useMemo(() => workbenchBinarySource(client, JSON.parse(key) as DiffQuery, sides), [client, key, sides])
  return <Suspense fallback={<DiffPending />}><BinaryDiff source={source} hex={source.read ? hexView : undefined} /></Suspense>
}

function hexView(source: BinarySource) {
  return <Suspense fallback={<DiffPending />}><BinaryHex source={source} /></Suspense>
}
