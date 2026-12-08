import { lazy, Suspense, useEffect, useRef, useState } from "react"
import { ChevronLeftIcon, ChevronRightIcon } from "lucide-react"

import type { DiffTarget, TabId, WorktreeTab } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { useLiveStructure } from "#web/diff/live"
import { DiffLayoutToggle } from "#web/diff/layout-toggle"
import { useSplitDiffs, useSplitFits } from "#web/diff/split-setting"
import { useDebounced } from "#web/hooks/use-debounced"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import { DiffBody, useFileDiff } from "./diff-body"
import type { HostedWorkbench } from "./editors"
import { HostedTab } from "./hosted-tab"
import { useHunkActions } from "./hunk-actions"
import { errorMessage } from "@/lib/error-message"
import { WORKING_TREE } from "@/workbench/compare"
import { changedFiles, dirty, SHORT_HASH } from "@/workbench/model"
import { useOpenInTab } from "./open"
import { DiffViewToggle, renderedKind, setDiffView, useDiffView } from "./rendered-diff-setting"
import { WORKING_REREAD_MS } from "./source-control/compare-tab/use-compare"
import { commitDetail } from "./source-control/commit-detail"
import { changePaths, changeTitle } from "./source-control/model"
import type { DiffQuery } from "@/workbench/schema"
import type { WorktreeFile } from "@/sessions/source"
import { CiteToSession } from "#web/sessions/cite-to-session"

const CodeEditor = lazy(() => import("./code-editor"))
const RenderedDiff = lazy(() => import("./rendered-diff"))
type DiffTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "diff" }> }

const shortSide = (id: string | undefined) => id?.slice(0, SHORT_HASH) ?? WORKING_TREE

/** A changed file's diff in a tab, against the index when staged. A commit's
 * diff steps through that commit's files, a range's through the range's, a
 * compare's through its folders' when it names them, and a file at a commit,
 * which shows read-only as the commit left it, through that commit's. A
 * working tree diff edits the file's draft, which its file tab shares. */
export default function DiffTab(props: DiffTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <Diff {...props} hosted={hosted} />}</HostedTab>
}

function Diff({ id, tab, hosted: { workbench, client, worktree } }: DiffTabProps & { hosted: HostedWorkbench }) {
  const { path, target, revision, base, from, folders } = tab
  const staged = target === "staged"
  const atRevision = target === "revision"
  const range = target === "range"
  const compare = target === "compare"
  const workingCompare = compare && (base === undefined || revision === undefined)
  const history = target === "commit" || atRevision || range || compare
  const smallScreen = useSmallScreen()
  const replace = useApp(state => state.replaceCenterTab)
  const keep = useApp(state => state.keepCenterTab)
  const open = useOpenInTab()
  const [split, setSplit] = useSplitDiffs()
  const toolbar = useRef<HTMLDivElement>(null)
  const fits = useSplitFits(toolbar)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const { status, batch } = workbench
  const [commitFiles, setCommitFiles] = useState<{ path: string; from?: string }[]>([])
  const files = history ? commitFiles.map(file => ({ ...file, target })) : changedFiles(status)
  const index = files.findIndex(file => file.path === path && file.target === target)
  const entry = (staged ? status?.staged : [...status?.conflicts ?? [], ...status?.unstaged ?? [], ...status?.untracked ?? []])?.find(file => file.path === path)?.status
  const [moved, setMoved] = useState(batch.sequence)
  if (moved !== batch.sequence && (batch.all || batch.git || batch.paths.has(path) || (workingCompare && from !== undefined && batch.paths.has(from)))) setMoved(batch.sequence)
  const show = (file: { path: string; from?: string; target: DiffTarget }) => replace(id, { ...tab, ...file })
  const listing = compare ? folders !== undefined : !!revision
  const relisted = useDebounced(workingCompare ? batch.sequence : 0, WORKING_REREAD_MS)
  useEffect(() => {
    if (!history || !listing) return
    let disposed = false
    const files = compare
      ? client.compare({ base, head: revision, base_path: folders?.base || undefined, head_path: folders?.head || undefined, direct: true, files_only: true })
      : range ? client.range(base ?? "", revision ?? "") : commitDetail(client, revision ?? "")
    void files.then(detail => { if (!disposed) setCommitFiles(detail.files.map(file => ({ path: file.path, from: file.from }))) }, () => undefined)
    return () => { disposed = true }
  }, [client, history, listing, compare, range, base, revision, folders?.base, folders?.head, relisted])
  const [acted, setActed] = useState(0)
  const [dialog, setDialog] = useState<ActionDialog | null>(null)
  const query: DiffQuery = compare ? { path, from, target: "compare", base, revision }
    : range ? { path, from, target: "range", base: base ?? "", revision: revision ?? "" }
    : history ? { path, from, target: "commit", revision: revision ?? "" } : { path, from, target }
  const diff = useFileDiff(client, query, `${moved}:${entry}:${acted}`)
  const document = target === "working" && Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  const draft = document?.snapshot?.kind === "text" && diff.kind === "ready" && !diff.value.binary ? document.draft : null
  const live = useLiveStructure(client, { path, from, target: "working" }, diff.kind === "ready" ? diff.value : null, draft)
  const edited = document !== null && (dirty(document) || document.saving)
  useEffect(() => { if (edited) keep(id) }, [edited, id, keep])
  const save = () => { keep(id); void workbench.save(path) }
  const edit = draft !== null && live.structure ? {
    next: draft, structure: live.structure, updating: live.updating, save, onChange: (text: string) => workbench.update(path, current => ({ ...current, draft: text })),
  } : undefined
  const shownDiff = diff.kind !== "ready" || diff.value.binary ? null : edit ?? (diff.value.structure && { structure: diff.value.structure, next: diff.value.new })
  const hunks = useHunkActions({
    client, path, from, target: staged ? "staged" : "working", shown: staged || target === "working" ? shownDiff : null, edited,
    refresh: async () => {
      setActed(count => count + 1)
      await Promise.all([workbench.settle(new Set([path])), document && workbench.read(path)])
    },
    report: setError, confirm: setDialog,
  })
  const rendersAs = atRevision ? null : renderedKind(path)
  const offersRendered = rendersAs !== null && !(diff.kind === "ready" && diff.value.binary)
  const diffView = useDiffView()
  const rendered = offersRendered && diffView === "rendered"
  const stage = async () => {
    setBusy(true)
    setError(null)
    try {
      await (staged ? client.unstage(changePaths(tab)) : client.stage(changePaths(tab)))
      show({ path, target: staged ? "working" : "staged" })
    } catch (error) { setError(errorMessage(error)) }
    finally { await workbench.settle(); setBusy(false) }
  }
  const source: WorktreeFile = { kind: "file", node: tab.node, ...(tab.instance === undefined ? {} : { instance: tab.instance }), root: worktree.root, path }
  return <CiteToSession source={source}>
    <div ref={toolbar} className="flex min-h-11 shrink-0 flex-wrap items-center border-b px-1">
      <span className="min-w-0 flex-1 truncate px-2 text-xs" title={changeTitle(tab)}><span className="font-mono">{changeTitle(tab)}</span> · {atRevision ? `At ${revision?.slice(0, SHORT_HASH)}, read-only` : range ? tab.label ?? `Changes ${base?.slice(0, SHORT_HASH)}..${revision?.slice(0, SHORT_HASH)}` : compare ? tab.label ?? `${shortSide(revision)} vs ${shortSide(base)}` : history ? `Commit ${revision?.slice(0, SHORT_HASH)}` : staged ? "Staged" : WORKING_TREE}</span>
      {draft !== null && <button className="wb-action" disabled={document?.saving || !edited} onClick={save}>{document?.saving ? "Saving…" : "Save"}</button>}
      {!history && <button className="wb-action" disabled={busy} onClick={() => { void stage() }}>{staged ? "Unstage" : "Stage"}</button>}
      <button className="wb-action" onClick={() => open.file(tab, path)}>Open file</button>
      {offersRendered && <DiffViewToggle view={diffView} onView={setDiffView} />}
      {!smallScreen && !atRevision && !rendered && <DiffLayoutToggle split={split} fits={fits} onSplit={setSplit} />}
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Previous changed file" disabled={index <= 0} onClick={() => show(files[index - 1]!)}><ChevronLeftIcon /></Button>
      <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" aria-label="Next changed file" disabled={index < 0 || index >= files.length - 1} onClick={() => show(files[index + 1]!)}><ChevronRightIcon /></Button>
    </div>
    {(error ?? document?.error) && <p role="alert" className="wb-error">{error ?? document?.error}</p>}
    {draft !== null && live.error && <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">The diff stopped following your edits: {live.error}</p>}
    {atRevision && diff.kind === "ready"
      ? diff.value.binary ? <p className="wb-empty">Binary file. A text view is not available.</p>
        : <Suspense fallback={<p className="wb-empty">Loading file…</p>}><CodeEditor path={path} value={diff.value.new} line={1} reveal={0} /></Suspense>
      : rendered && rendersAs !== null && diff.kind === "ready"
        ? <Suspense fallback={<p className="wb-empty">Loading preview…</p>}><RenderedDiff kind={rendersAs} client={client} query={query} old={diff.value.old} next={diff.value.new} draft={draft} /></Suspense>
        : <DiffBody path={path} diff={diff} origin={{ client, query, file: source }} split={!smallScreen && split && fits} edit={edit} actions={hunks} />}
    {dialog && <WorkbenchDialog action={dialog} close={() => setDialog(null)} />}
  </CiteToSession>
}
