import { lazy, Suspense, useEffect, useState } from "react"
import { ChevronLeftIcon, ChevronRightIcon } from "lucide-react"

import type { DiffTarget, TabId, WorktreeTab } from "@/center/model"
import { Button } from "@/components/ui/button"
import { useSmallScreen } from "@/hooks/use-mobile"
import { useApp } from "@/store"
import type { HostedWorkbench } from "./editors"
import { HostedTab } from "./hosted-tab"
import { changedFiles, errorMessage, SHORT_HASH } from "./model"
import { useOpenInTab } from "./open"
import type { FileDiff } from "./schema"
import { changePaths, changeTitle } from "./source-control/model"

const CodeEditor = lazy(() => import("./code-editor"))
const DiffView = lazy(() => import("./diff-view"))
type DiffState = { kind: "loading" } | { kind: "error"; error: string } | { kind: "ready"; value: FileDiff }
type DiffTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "diff" }> }

/** A changed file's diff in a tab, against the index when staged. A commit's
 * diff steps through that commit's files, a range's through the range's, and
 * a file at a commit, which shows read-only as the commit left it, through
 * that commit's. */
export default function DiffTab(props: DiffTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <Diff {...props} hosted={hosted} />}</HostedTab>
}

function Diff({ id, tab, hosted: { workbench, client } }: DiffTabProps & { hosted: HostedWorkbench }) {
  const { path, target, revision, base, from } = tab
  const staged = target === "staged"
  const atRevision = target === "revision"
  const range = target === "range"
  const history = target === "commit" || atRevision || range
  const smallScreen = useSmallScreen()
  const replace = useApp(state => state.replaceCenterTab)
  const open = useOpenInTab()
  const [split, setSplit] = useState(false)
  const [diff, setDiff] = useState<DiffState>({ kind: "loading" })
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const { status, batch } = workbench
  const [commitFiles, setCommitFiles] = useState<{ path: string; from?: string }[]>([])
  const files = history ? commitFiles.map(file => ({ ...file, target })) : changedFiles(status)
  const index = files.findIndex(file => file.path === path && file.target === target)
  const entry = (staged ? status?.staged : [...status?.conflicts ?? [], ...status?.unstaged ?? [], ...status?.untracked ?? []])?.find(file => file.path === path)?.status
  const [moved, setMoved] = useState(batch.sequence)
  if (moved !== batch.sequence && (batch.all || batch.git || batch.paths.has(path))) setMoved(batch.sequence)
  const show = (file: { path: string; from?: string; target: DiffTarget }) => replace(id, { ...tab, ...file })
  useEffect(() => {
    if (!history || !revision) return
    let disposed = false
    void (range ? client.range(base ?? "", revision) : client.commitDetail(revision)).then(detail => { if (!disposed) setCommitFiles(detail.files.map(file => ({ path: file.path, from: file.from }))) }, () => undefined)
    return () => { disposed = true }
  }, [client, history, range, base, revision])
  useEffect(() => {
    let disposed = false
    setDiff({ kind: "loading" })
    void client.diff(range ? { path, from, target: "range", base: base ?? "", revision: revision ?? "" } : history ? { path, from, target: "commit", revision: revision ?? "" } : { path, from, target }).then(value => { if (!disposed) setDiff({ kind: "ready", value }) }).catch(error => { if (!disposed) setDiff({ kind: "error", error: errorMessage(error) }) })
    return () => { disposed = true }
  }, [client, path, from, target, range, history, base, revision, moved, entry])
  const stage = async () => {
    setBusy(true)
    setError(null)
    try {
      await (staged ? client.unstage(changePaths(tab)) : client.stage(changePaths(tab)))
      show({ path, target: staged ? "working" : "staged" })
    } catch (error) { setError(errorMessage(error)) }
    finally { await workbench.settle(); setBusy(false) }
  }
  return <>
    <div className="flex min-h-11 shrink-0 flex-wrap items-center border-b px-1">
      <span className="min-w-0 flex-1 truncate px-2 text-xs" title={changeTitle(tab)}><span className="font-mono">{changeTitle(tab)}</span> · {atRevision ? `At ${revision?.slice(0, SHORT_HASH)}, read-only` : range ? `Changes ${base?.slice(0, SHORT_HASH)}..${revision?.slice(0, SHORT_HASH)}` : history ? `Commit ${revision?.slice(0, SHORT_HASH)}` : staged ? "Staged" : "Working tree"}</span>
      {!history && <button className="wb-action" disabled={busy} onClick={() => { void stage() }}>{staged ? "Unstage" : "Stage"}</button>}
      <button className="wb-action" onClick={() => open.file(tab, path)}>Open file</button>
      {!smallScreen && !atRevision && <button className="wb-action" aria-pressed={split} onClick={() => setSplit(!split)}>{split ? "Unified" : "Split"}</button>}
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Previous changed file" disabled={index <= 0} onClick={() => show(files[index - 1]!)}><ChevronLeftIcon /></Button>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Next changed file" disabled={index < 0 || index >= files.length - 1} onClick={() => show(files[index + 1]!)}><ChevronRightIcon /></Button>
    </div>
    {error && <p role="alert" className="wb-error">{error}</p>}
    {diff.kind === "loading" ? <p className="wb-empty">Loading diff…</p>
      : diff.kind === "error" ? <p role="alert" className="wb-error">{diff.error}</p>
      : diff.value.binary ? <p className="wb-empty">{atRevision ? "Binary file. A text view is not available." : "Binary file changed. A text diff is not available."}</p>
      : atRevision ? <Suspense fallback={<p className="wb-empty">Loading file…</p>}><CodeEditor path={path} value={diff.value.new} line={1} reveal={0} /></Suspense>
      : diff.value.old === diff.value.new ? <p className="wb-empty">No changes in this file.</p>
      : <Suspense fallback={<p className="wb-empty">Loading diff…</p>}><DiffView path={path} old={diff.value.old} next={diff.value.new} split={!smallScreen && split} /></Suspense>}
  </>
}
