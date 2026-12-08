import { lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react"

import { tabId, worktreeKey, worktreeRef, type TabId, type WorktreeTab } from "@/center/model"
import { PreviewFragment } from "#web/media/markdown-links"
import { SplitPane, useScrollSync } from "./text-view"
import { useTextView, viewFamily } from "./text-view-setting"
import { intelRuntime } from "#web/intel/runtime"
import { nextProblem, problems } from "#web/intel/problems"
import type { Position, Symbol } from "@/intel/schema"
import { dispatchKey, keyContext } from "#web/lib/keybindings"
import { useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { documentMedia, hasTextPreview, takesNotes, useSaveFile } from "./file-tab-tools"
import { HostedTab } from "./hosted-tab"
import { errorMessage } from "@/lib/error-message"
import { fileSheet } from "@/media/sheet"
import { resolvePath } from "@/lib/paths"
import { CHANGED_ON_DISK, dirty, snapshot } from "@/workbench/model"
import { useOpenInTab } from "./open"
import { caudraKind } from "./use-worktree"
import { READ_ONLY_KIND } from "@/workbench/schema"
import { useFileChanges } from "./use-file-changes"
import { isTypst, typstProblems } from "@/workbench/typst"
import { graphPath, isGraphFile } from "@/graph/link"
import type { WorktreeFile } from "@/sessions/source"
import { CiteToSession } from "#web/sessions/cite-to-session"
import { TypstPreviewPane, typstReveal, useTypstPreview } from "./typst-preview"

const CodeEditor = lazy(() => import("./code-editor"))
const DiffView = lazy(() => import("./diff-view"))
const Preview = lazy(() => import("#web/media/preview"))
const SheetViewer = lazy(() => import("#web/media/sheet-viewer"))
const DrawingViewer = lazy(() => import("#web/media/drawing-viewer"))
const GraphView = lazy(() => import("#web/graph/graph-view"))
const BinaryFile = lazy(() => import("./binary-file"))
const ImageNotes = lazy(() => import("./image-notes"))
const PdfNotes = lazy(() => import("./pdf-notes"))
const PlaybackNotes = lazy(() => import("./playback-notes"))
const Breadcrumbs = lazy(() => import("#web/intel/breadcrumbs"))
const NO_REVEAL = { line: 1, nonce: 0 }
const TYPST_SOURCE = "Typst"

type FileTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "file" }>; shown: boolean; focused: boolean }

/** A file in a tab: its editor, or a preview for media, kept while the tab is open. */
export default function FileTab(props: FileTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <FileEditor {...props} hosted={hosted} />}</HostedTab>
}

function FileEditor({ id, tab, shown, focused, hosted: { workbench, client, worktree } }: FileTabProps & { hosted: HostedWorkbench }) {
  const { path } = tab
  const intel = useApp(state => state.intel[worktreeKey(tab)])
  const preferences = useApp(state => state.intelPreferences)
  const setIntelPanel = useApp(state => state.setIntelPanel)
  const setCursor = useApp(state => state.setIntelCursor)
  useEffect(() => () => setCursor(id, null), [id, setCursor])
  const document = Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  const reveal = useApp(state => state.reveal[id]) ?? NO_REVEAL
  const keep = useApp(state => state.keepCenterTab)
  const setShownLanguage = useApp(state => state.setShownLanguage)
  const sourceOpen = useApp(state => state.sourceOpen[id] ?? false)
  const setSourceOpen = useApp(state => state.setSourceOpen)
  const find = useApp(state => state.find[id])
  const media = documentMedia(path, document, client)
  const sheet = media?.kind === "sheet" && document?.snapshot?.kind === "binary" ? fileSheet(media, worktree.root, document.snapshot.hash) : null
  const keepEdited = useCallback(() => keep(id), [keep, id])
  const textPreview = hasTextPreview(media)
  const [comparison, setComparison] = useState<string | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const [error, setError] = useState<string | null>(null)
  const edited = document !== null && dirty(document)
  const open = useOpenInTab()
  const readOnly = useApp(state => caudraKind(state, tab) === READ_ONLY_KIND)
  const conflicted = workbench.status?.conflicts.some(entry => entry.path === path) ?? false
  const save = useSaveFile(id, path, workbench)
  const changes = useFileChanges({ path, workbench, client, report: setError, confirm: setAction })
  useEffect(() => { if (edited) keep(id) }, [edited, id, keep])
  const forgetRecentFile = useApp(state => state.forgetRecentFile)
  const removed = document?.issue === "removed"
  useEffect(() => { if (removed) forgetRecentFile(tab) }, [removed, tab, forgetRecentFile])
  useEffect(() => {
    if (!focused) return
    const handle = (event: KeyboardEvent) => dispatchKey(event, [{ id: "save", keys: "mod+s", label: "Save file", when: context => !context.dialog && !context.terminal, run: () => { void save() } }], keyContext(event.target, true), /Mac|iPhone|iPad/.test(navigator.platform))
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [focused, path, workbench.save])
  const reload = () => {
    if (!document) return
    const run = async () => { await workbench.read(path, true); setComparison(null) }
    if (dirty(document)) setAction({ title: "Reload from disk?", description: "Your unsaved edits will be replaced by the file on disk.", action: "Reload", destructive: true, run })
    else void run()
  }
  const compare = () => {
    void client.read(path).then(read => {
      if (read.status === 304) return
      const next = snapshot(read)
      if (next.kind !== "text") throw new Error("The file on disk is not UTF-8 text.")
      setComparison(next.contents)
    }).catch(error => setError(errorMessage(error)))
  }
  const binding = document && {
    runtime: intelRuntime(worktreeKey(tab)), state: intel, preferences, revision: document.revision,
    open: (target: Symbol) => open.file(tab, target.path, { line: target.selectionRange.start.line + 1, column: target.selectionRange.start.character + 1, keep: true, side: false }),
    references: (position: Position) => setIntelPanel({ kind: "references", worktree: tab, path, position }),
    cursor: (position: Position) => setCursor(id, position),
    problem: (position: Position, direction: 1 | -1) => {
      const target = nextProblem(problems(intel), path, position, direction)
      if (target) open.file(tab, target.path, { line: target.diagnostic.range.start.line + 1, column: target.diagnostic.range.start.character + 1, keep: true, side: false })
    },
  }
  const streamed = document?.snapshot?.kind === "stream"
  const changedOnDisk = () => workbench.update(path, current => ({ ...current, issue: "external" }))
  const saved = document?.snapshot?.kind === "text" ? document.snapshot.hash : undefined
  const previewHidden = useApp(state => state.typstPreviewHidden[id] ?? false)
  const previewShown = isTypst(path) && saved !== undefined && !previewHidden
  const preview = useTypstPreview({ client, workbench }, path, saved, previewShown && shown)
  const draft = document !== null && !dirty(document) ? document.draft : null
  const typstMarks = useMemo(() => previewShown && draft !== null ? { source: TYPST_SOURCE, items: typstProblems(preview.diagnostics, path, draft) } : undefined, [previewShown, draft, preview.diagnostics, path])
  const view = useTextView(id, media)
  const family = viewFamily(media)
  const split = view === "split"
  const scroll = useScrollSync(split && document ? document.draft : "")
  const fragment = useApp(state => state.previewFragment[id]) ?? null
  const revealFragment = useApp(state => state.revealFragment)
  const sendSource: WorktreeFile = { kind: "file", node: tab.node, ...(tab.instance === undefined ? {} : { instance: tab.instance }), root: worktree.root, path }
  const openLinked = (target: string, at: string | null) => {
    if (at !== null) revealFragment(tabId({ kind: "file", ...worktreeRef(tab), path: target }), at)
    open.file(tab, target, { keep: true, side: false })
  }
  if (isGraphFile(path) && !sourceOpen) return <Suspense fallback={<p className="wb-empty">Loading graph…</p>}>
    <GraphView tab={id} path={graphPath(worktree.root, path)} client={client} version={document?.snapshot?.kind === "text" ? document.snapshot.hash : undefined} focused={focused} openSource={() => setSourceOpen(id, true)} source={sendSource} />
  </Suspense>
  const editing = document?.snapshot?.kind === "text" && <><Suspense fallback={null}><Breadcrumbs id={id} tab={tab} shown={shown} /></Suspense><CodeEditor path={path} intel={binding ?? undefined} problems={typstMarks} language={tab.language} onLanguage={name => setShownLanguage(id, name)} line={reveal.line} column={reveal.column} reveal={reveal.nonce} find={find} value={document.draft} onChange={readOnly ? undefined : draft => workbench.update(path, current => ({ ...current, draft }))} save={() => { void save() }} compare={conflicted ? index => open.merge(tab, path, index) : undefined} changes={changes} onTopLine={split ? scroll.onTopLine : undefined} scrollTo={split ? scroll.scrollTo : undefined} /></>
  const viewed = media && document && shown && <PreviewFragment value={fragment}>
    <Preview key={path} item={media} contents={document.draft} panel sync={split ? scroll.sync : undefined} onOpenFile={openLinked} />
  </PreviewFragment>
  return <CiteToSession source={sendSource}>
    {document?.issue && <div role="status" className="shrink-0 border-b bg-muted px-3 py-2 text-xs">
      <p>{document.issue === "conflict" ? "Save conflict. The file changed on disk. Your edits are safe in this tab." : document.issue === "removed" ? "The file was removed or this worktree is unavailable. Your edits are still in this tab." : streamed ? CHANGED_ON_DISK : "The file changed on disk. Your unsaved edits have been kept."}</p>
      <div className="flex flex-wrap">
        <button className="wb-action" disabled={document.saving} onClick={reload}>Reload</button>
        {document.issue !== "removed" && !streamed && <>
          <button className="wb-action" onClick={compare}>Compare</button>
          <button className="wb-action" disabled={document.saving} onClick={() => setAction({ title: "Overwrite disk contents?", description: "Replace the current file on disk with your draft. A concurrent write will still be refused.", action: "Overwrite", destructive: true, run: async () => { await save(true); setComparison(null) } })}>Overwrite</button>
        </>}
      </div>
    </div>}
    {(document?.error || error) && <p role="alert" className="wb-error">{document?.error ?? error}</p>}
    {document && (media?.kind === "svg" || media?.kind === "drawing") && !sourceOpen && dirty(document) && <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">{media.kind === "svg" ? "The SVG preview" : "The drawing"} shows the saved file. Save to preview your edits.</p>}
    {(!document || (!document.snapshot && !document.error)) && <p className="wb-empty">Loading file…</p>}
    {document?.snapshot?.kind === "binary" && <Suspense fallback={<p className="wb-empty">Loading preview…</p>}>
      {media && !sourceOpen ? media.kind === "sheet" && sheet ? <SheetViewer key={path} item={media} live={sheet} shown={shown} onEdit={keepEdited} notes={{ client, workbench }} source={sendSource} /> : shown && (media.kind === "image"
        ? <ImageNotes key={`${path}:${document.snapshot.hash}`} item={media} path={path} hash={document.snapshot.hash} client={client} workbench={workbench} source={sendSource} />
        : takesNotes(media, "pdf") ? <PdfNotes key={`${path}:${document.snapshot.hash}`} item={media} path={path} client={client} workbench={workbench} source={sendSource} />
        : takesNotes(media, "audio", "video") ? <PlaybackNotes key={`${path}:${document.snapshot.hash}`} item={media} path={path} client={client} workbench={workbench} source={sendSource} />
        : <Preview key={`${path}:${document.snapshot.hash}`} item={media} />)
        : <BinaryFile client={client} path={path} snapshot={document.snapshot} />}
    </Suspense>}
    {document?.snapshot?.kind === "stream" && media && <Suspense fallback={<p className="wb-empty">Loading preview…</p>}>
      {shown && (takesNotes(media, "pdf")
        ? <PdfNotes key={`${path}:${document.snapshot.version}`} item={media} path={path} client={client} workbench={workbench} stream={document.snapshot} changed={changedOnDisk} source={sendSource} />
        : takesNotes(media, "audio", "video") ? <PlaybackNotes key={`${path}:${document.snapshot.version}`} item={media} path={path} client={client} workbench={workbench} stream={document.snapshot} changed={changedOnDisk} source={sendSource} />
        : <Preview key={`${path}:${document.snapshot.version}`} item={media} changed={changedOnDisk} />)}
    </Suspense>}
    {document?.snapshot?.kind === "text" && <Suspense fallback={<p className="wb-empty">Loading editor…</p>}>
      {comparison !== null ? <>
        <div className="flex shrink-0 items-center justify-between border-b px-3 text-xs"><span>Disk compared with your draft</span><button className="wb-action" onClick={() => setComparison(null)}>Back to editor</button></div>
        <DiffView path={path} old={comparison} next={document.draft} />
      </> : family !== null && view !== "source" ? split ? <SplitPane family={family} editor={editing} preview={viewed} /> : viewed
        : media && family === null && (!sourceOpen || !textPreview) ? media.kind === "drawing" ? <DrawingViewer key={path} item={media} snapshot={document.snapshot} reread={() => workbench.read(path, true)} editable={!dirty(document)} filePath={resolvePath(path, worktree.root) ?? undefined} tab={id} source={sendSource} />
        : shown && (takesNotes(media, "pdf")
        ? <PdfNotes key={`${path}:${document.snapshot.hash}`} item={media} path={path} client={client} workbench={workbench} source={sendSource} />
        : <Preview key={media.kind === "svg" ? `${path}:${document.snapshot.hash}` : path} item={media} contents={document.draft} />)
        : previewShown ? <div className="flex min-h-0 flex-1 flex-col md:flex-row">
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">{editing}</div>
          <TypstPreviewPane path={path} preview={preview} reveal={diagnostic => typstReveal({ client, workbench }, preview.files, diagnostic, (file, line, column) => open.file(tab, file, { line, column, keep: true, side: false }))} />
        </div> : editing}
    </Suspense>}
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
  </CiteToSession>
}
