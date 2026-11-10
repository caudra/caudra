import { lazy, Suspense, useEffect, useState } from "react"

import type { TabId, WorktreeTab } from "@/center/model"
import { dispatchKey, keyContext } from "@/lib/keybindings"
import { fileMedia, type PreviewKind } from "@/media/model"
import { useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { HostedTab } from "./hosted-tab"
import { useMinimap } from "./minimap-setting"
import { dirty, errorMessage, snapshot } from "./model"

const CodeEditor = lazy(() => import("./code-editor"))
const DiffView = lazy(() => import("./diff-view"))
const Preview = lazy(() => import("@/media/preview"))
const TEXT_PREVIEWS: ReadonlySet<PreviewKind> = new Set(["csv", "tsv", "svg", "markdown"])
const NO_REVEAL = { line: 1, nonce: 0 }

type FileTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "file" }>; shown: boolean; focused: boolean }

/** A file in a tab: its editor, or a preview for media, kept while the tab is open. */
export default function FileTab(props: FileTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <FileEditor {...props} hosted={hosted} />}</HostedTab>
}

function FileEditor({ id, tab, shown, focused, hosted: { workbench, client } }: FileTabProps & { hosted: HostedWorkbench }) {
  const { path } = tab
  const document = Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  const reveal = useApp(state => state.reveal[id]) ?? NO_REVEAL
  const keep = useApp(state => state.keepCenterTab)
  const drop = useApp(state => state.dropCenterTab)
  const closing = useApp(state => state.closingTab === id)
  const setClosing = useApp(state => state.setClosingTab)
  const [sourceOpen, setSourceOpen] = useState(false)
  const media = document?.snapshot ? fileMedia(path, { contentType: document.snapshot.kind === "binary" ? document.snapshot.contentType : undefined, worktreeId: client.worktreeId, includeIgnored: workbench.includeIgnored }) : null
  const textPreview = media !== null && TEXT_PREVIEWS.has(media.kind)
  const [comparison, setComparison] = useState<string | null>(null)
  const editorShown = comparison === null && (!media || (textPreview && sourceOpen))
  const [showMinimap, setShowMinimap] = useMinimap()
  const [action, setAction] = useState<ActionDialog | null>(null)
  const [error, setError] = useState<string | null>(null)
  const edited = document !== null && dirty(document)
  const save = (overwrite = false) => { keep(id); return workbench.save(path, overwrite) }
  useEffect(() => { if (edited) keep(id) }, [edited, id, keep])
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
    void client.read(path, { include_ignored: workbench.includeIgnored }).then(read => {
      if (read.status === 304) return
      const next = snapshot(read)
      if (next.kind !== "text") throw new Error("The file on disk is not UTF-8 text.")
      setComparison(next.contents)
    }).catch(error => setError(errorMessage(error)))
  }
  return <>
    {document?.snapshot?.kind === "text" && (!media || textPreview) && <div className="flex min-h-11 shrink-0 flex-wrap items-center border-b px-1">
      <span className="min-w-0 flex-1 truncate px-2 font-mono text-xs text-muted-foreground" title={path}>{path}</span>
      <button className="wb-action" disabled={document.saving || !dirty(document)} onClick={() => { void save() }}>{document.saving ? "Saving…" : "Save"}</button>
      {editorShown && <button className="wb-action wb-minimap-toggle" aria-pressed={showMinimap} onClick={() => setShowMinimap(!showMinimap)}>Minimap</button>}
      {textPreview && <button className="wb-action" aria-pressed={sourceOpen} onClick={() => setSourceOpen(!sourceOpen)}>{sourceOpen ? "Preview" : "Source"}</button>}
    </div>}
    {document?.issue && <div role="status" className="shrink-0 border-b bg-muted px-3 py-2 text-xs">
      <p>{document.issue === "conflict" ? "Save conflict. The file changed on disk. Your edits are safe in this tab." : document.issue === "removed" ? "The file was removed or this worktree is unavailable. Your edits are still in this tab." : "The file changed on disk. Your unsaved edits have been kept."}</p>
      <div className="flex flex-wrap">
        <button className="wb-action" disabled={document.saving} onClick={reload}>Reload</button>
        {document.issue !== "removed" && <>
          <button className="wb-action" onClick={compare}>Compare</button>
          <button className="wb-action" disabled={document.saving} onClick={() => setAction({ title: "Overwrite disk contents?", description: "Replace the current file on disk with your draft. A concurrent write will still be refused.", action: "Overwrite", destructive: true, run: async () => { await save(true); setComparison(null) } })}>Overwrite</button>
        </>}
      </div>
    </div>}
    {(document?.error || error) && <p role="alert" className="wb-error">{document?.error ?? error}</p>}
    {document && media?.kind === "svg" && !sourceOpen && dirty(document) && <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">The SVG preview shows the saved file. Save to preview your edits.</p>}
    {(!document || (!document.snapshot && !document.error)) && <p className="wb-empty">Loading file…</p>}
    {document?.snapshot?.kind === "binary" && (media ? shown && <Suspense fallback={<p className="wb-empty">Loading preview…</p>}>
      <Preview key={`${path}:${document.snapshot.hash}`} item={media} />
    </Suspense> : <div className="wb-empty space-y-2"><h3 className="font-medium text-foreground">Binary or non-UTF-8 file</h3><p>{document.snapshot.bytes.toLocaleString()} bytes · {document.snapshot.contentType}</p><p>This file cannot be edited as text.</p></div>)}
    {document?.snapshot?.kind === "text" && <Suspense fallback={<p className="wb-empty">Loading editor…</p>}>
      {comparison !== null ? <>
        <div className="flex shrink-0 items-center justify-between border-b px-3 text-xs"><span>Disk compared with your draft</span><button className="wb-action" onClick={() => setComparison(null)}>Back to editor</button></div>
        <DiffView path={path} old={comparison} next={document.draft} />
      </> : media && (!sourceOpen || !textPreview) ? shown && <Preview key={media.kind === "svg" ? `${path}:${document.snapshot.hash}` : path} item={media} contents={document.draft} />
        : <CodeEditor path={path} line={reveal.line} column={reveal.column} reveal={reveal.nonce} value={document.draft} onChange={draft => workbench.update(path, current => ({ ...current, draft }))} save={() => { void save() }} />}
    </Suspense>}
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
    {closing && <WorkbenchDialog
      action={{ title: "Close without saving?", description: `Unsaved edits to ${path} will be lost.`, action: "Close without saving", destructive: true, run: async () => { workbench.close(path); drop(id) } }}
      close={() => setClosing(null)}
    />}
  </>
}
