import { lazy, Suspense, useEffect, useMemo, useRef, useState } from "react"

import { BinaryDiff, PanePending } from "#web/binary/diff"
import type { BinarySource } from "#web/binary/source"
import { BINARY_CHANGED } from "#web/binary/summary"
import { DiffPending } from "#web/diff/pending"
import type { DiffViewProps } from "#web/diff/view"
import { visualKindOf } from "#web/diff/visual/kind"
import { workbenchBinarySource } from "./binary-source"
import { DiffSummary } from "./diff-summary"
import type { CachedDiff, workbenchClient } from "@/workbench/client"
import { errorMessage } from "@/lib/error-message"
import type { BinarySides, DiffQuery, FileDiff } from "@/workbench/schema"
import type { WorktreeFile } from "@/sessions/source"
import { summarized } from "@/workbench/summary"

const DiffView = lazy(() => import("./diff-view"))
const loadHex = () => import("#web/binary/hex")
const BinaryHex = lazy(async () => ({ default: (await loadHex()).BinaryHex }))
const VisualDiff = lazy(async () => ({ default: (await import("#web/diff/visual/visual-diff")).VisualDiff }))
const TextVisualDiff = lazy(async () => ({ default: (await import("#web/diff/visual/visual-diff")).TextVisualDiff }))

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
/** Where a diff is read from, and the file of the worktree it shows, which its summary adds from. */
export type DiffOrigin = { client: Client; query: DiffQuery; file: WorktreeFile }

type DiffBodyProps = { path: string; diff: DiffState; origin?: DiffOrigin; split?: boolean; fit?: boolean; reserve?: string; edit?: DiffEdit; actions?: Pick<DiffViewProps, "hunkActions" | "onHunkKey"> }

/** A file's change as its diff shows it. With `fit`, it is as tall as its
 * lines rather than scrolling on its own, and holds `reserve` until it draws
 * them. With `edit`, its new side is a draft. */
export function DiffBody({ path, diff, origin, split = false, fit = false, reserve, edit, actions }: DiffBodyProps) {
  if (diff.kind === "loading") return <DiffPending reserve={reserve} />
  if (diff.kind === "error") return <p role="alert" className="wb-error">{diff.error}</p>
  const { value } = diff
  if (value.binary) return value.sides && origin ? <WorkbenchBinaryDiff origin={origin} sides={value.sides} /> : <p className="wb-empty">{BINARY_CHANGED}</p>
  if (!edit && value.old === value.new) return <p className="wb-empty">No changes in this file.</p>
  const text = <Suspense fallback={<DiffPending reserve={reserve} />}><DiffView path={path} old={value.old} next={value.new} structure={value.structure} split={split} fit={fit} reserve={reserve} {...edit} {...actions} /></Suspense>
  const kind = visualKindOf(path)
  return kind ? <Suspense fallback={<DiffPending reserve={reserve} />}><TextVisualDiff kind={kind} path={path} old={value.old} next={edit?.next ?? value.new} changes={changesOf(origin, value)} text={text} hex={hexView} /></Suspense> : text
}

/** The summary of a drawing's or a workbook's diff read from `origin`, read again when `refresh`
 * changes, or none for a file of another kind. */
function changesOf(origin: DiffOrigin | undefined, refresh: unknown) {
  return origin && summarized(origin.query.path) ? <DiffSummary client={origin.client} query={origin.query} file={origin.file} refresh={refresh} /> : undefined
}

function WorkbenchBinaryDiff({ origin, sides }: { origin: DiffOrigin; sides: BinarySides }) {
  const { client, query } = origin
  const key = JSON.stringify(query)
  const source = useMemo(() => workbenchBinarySource(client, JSON.parse(key) as DiffQuery, sides), [client, key, sides])
  const kind = visualKindOf(query.path, [sides.old?.kind, sides.new?.kind])
  const hex = source.read ? hexView : undefined
  return kind ? <Suspense fallback={<DiffPending />}><VisualDiff kind={kind} source={source} changes={changesOf(origin, sides)} hex={hex} summary /></Suspense>
    : <BinaryDiff source={source} hex={hex} />
}

/** Loads the hex view ahead of a binary diff `diff` holds, so it draws with its diff. */
export function preloadBinaryDiff(diff: DiffState) {
  if (diff.kind === "ready" && diff.value.binary) void loadHex()
}

function hexView(source: BinarySource) {
  return <Suspense fallback={<PanePending />}><BinaryHex source={source} /></Suspense>
}
