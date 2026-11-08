import { lazy, Suspense, useEffect, useState } from "react"
import { XIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import { dispatchKey, keyContext } from "@/lib/keybindings"
import { fileMedia, type PreviewKind } from "@/media/model"
import type { workbenchClient } from "./client"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import { dirty, errorMessage, snapshot } from "./model"
import type { Workbench } from "./use-workbench"

const CodeEditor = lazy(() => import("./code-editor"))
const DiffView = lazy(() => import("./diff-view"))
const Preview = lazy(() => import("@/media/preview"))
const TEXT_PREVIEWS: ReadonlySet<PreviewKind> = new Set(["csv", "tsv", "svg", "markdown"])

export function EditorTabs({ workbench, client, path, line, shown, select, browse }: { workbench: Workbench; client: ReturnType<typeof workbenchClient>; path: string | null; line: number; shown: boolean; select: (path: string | null) => void; browse: () => void }) {
  const document = path && Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  const [sourceOpen, setSourceOpen] = useState(false)
  const media = document?.snapshot ? fileMedia(document.path, { contentType: document.snapshot.kind === "binary" ? document.snapshot.contentType : undefined, worktreeId: client.worktreeId, includeIgnored: workbench.includeIgnored }) : null
  const textPreview = media !== null && TEXT_PREVIEWS.has(media.kind)
  const [comparison, setComparison] = useState<{ path: string; contents: string } | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const [error, setError] = useState<string | null>(null)
  useEffect(() => { setSourceOpen(false); setComparison(null); setError(null) }, [path])
  useEffect(() => {
    if (!shown || !path) return
    const handle = (event: KeyboardEvent) => dispatchKey(event, [{ id: "save", keys: "mod+s", label: "Save file", when: context => !context.dialog && !context.terminal, run: () => { void workbench.save(path) } }], keyContext(event.target, true), /Mac|iPhone|iPad/.test(navigator.platform))
    window.addEventListener("keydown", handle)
    return () => window.removeEventListener("keydown", handle)
  }, [shown, path, workbench.save])
  const close = (path: string) => {
    const document = workbench.documents[path]
    const remove = async () => {
      workbench.close(path)
      select(Object.keys(workbench.documents).filter(open => open !== path).at(-1) ?? null)
    }
    if (dirty(document)) setAction({ title: "Close without saving?", description: `Unsaved edits to ${path} will be lost.`, action: "Close without saving", destructive: true, run: remove })
    else void remove()
  }
  const reload = () => {
    if (!document) return
    const run = async () => { await workbench.read(document.path, true); setComparison(null) }
    if (dirty(document)) setAction({ title: "Reload from disk?", description: "Your unsaved edits will be replaced by the file on disk.", action: "Reload", destructive: true, run })
    else void run()
  }
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <div className="flex shrink-0 overflow-x-auto border-b bg-muted/40" aria-label="Open files">
      {Object.values(workbench.documents).map(document => <div key={document.path} className={`flex shrink-0 items-center border-r ${path === document.path ? "bg-background" : ""}`}>
        <button className="wb-action max-w-56 truncate" aria-current={path === document.path ? "page" : undefined} title={document.path} onClick={() => select(document.path)}>{document.path.split("/").at(-1)}{dirty(document) && <span aria-label="Unsaved changes"> ●</span>}</button>
        <Button variant="ghost" size="icon-sm" className="min-h-11 min-w-11" disabled={document.saving} aria-label={`Close ${document.path}`} onClick={() => close(document.path)}><XIcon /></Button>
      </div>)}
    </div>
    <div className="flex min-h-11 shrink-0 flex-wrap items-center border-b px-1">
      <button className="wb-action" onClick={browse}>Browse files</button>
      {document?.snapshot?.kind === "text" && (!media || textPreview) && <>
        <button className="wb-action ml-auto" disabled={document.saving || !dirty(document)} onClick={() => { void workbench.save(document.path) }}>{document.saving ? "Saving…" : "Save"}</button>
        {textPreview && <button className="wb-action" aria-pressed={sourceOpen} onClick={() => setSourceOpen(!sourceOpen)}>{sourceOpen ? "Preview" : "Source"}</button>}
      </>}
    </div>
    {document && <div className="truncate border-b px-3 py-2 font-mono text-xs text-muted-foreground" title={document.path}>{document.path}</div>}
    {document?.issue && <div role="status" className="shrink-0 border-b bg-muted px-3 py-2 text-xs">
      <p>{document.issue === "conflict" ? "Save conflict. The file changed on disk. Your edits are safe in this tab." : document.issue === "removed" ? "The file was removed or this worktree is unavailable. Your edits are still in this tab." : "The file changed on disk. Your unsaved edits have been kept."}</p>
      <div className="flex flex-wrap">
        <button className="wb-action" disabled={document.saving} onClick={reload}>Reload</button>
        {document.issue !== "removed" && <><button className="wb-action" onClick={() => {
          void client.read(document.path, { include_ignored: workbench.includeIgnored }).then(read => {
            if (read.status === 304) return
            const next = snapshot(read)
            if (next.kind !== "text") throw new Error("The file on disk is not UTF-8 text.")
            setComparison({ path: document.path, contents: next.contents })
          }).catch(error => setError(errorMessage(error)))
        }}>Compare</button><button className="wb-action" disabled={document.saving} onClick={() => setAction({ title: "Overwrite disk contents?", description: "Replace the current file on disk with your draft. A concurrent write will still be refused.", action: "Overwrite", destructive: true, run: async () => { await workbench.save(document.path, true); setComparison(null) } })}>Overwrite</button></>}
      </div>
    </div>}
    {(document?.error || error) && <p role="alert" className="wb-error">{document?.error ?? error}</p>}
    {document && media?.kind === "svg" && !sourceOpen && dirty(document) && <p role="status" className="shrink-0 border-b px-3 py-2 text-xs text-muted-foreground">The SVG preview shows the saved file. Save to preview your edits.</p>}
    {!document && <p className="wb-empty">Open a file from the tree or use quick open.</p>}
    {document && !document.snapshot && !document.error && <p className="wb-empty">Loading file…</p>}
    {document?.snapshot?.kind === "binary" && (media ? <Suspense fallback={<p className="wb-empty">Loading preview…</p>}>
      <Preview key={`${document.path}:${document.snapshot.hash}`} item={media} />
    </Suspense> : <div className="wb-empty space-y-2"><h3 className="font-medium text-foreground">Binary or non-UTF-8 file</h3><p>{document.snapshot.bytes.toLocaleString()} bytes · {document.snapshot.contentType}</p><p>This file cannot be edited as text.</p></div>)}
    {document?.snapshot?.kind === "text" && <Suspense fallback={<p className="wb-empty">Loading editor…</p>}>
      {comparison?.path === document.path ? <><div className="flex shrink-0 items-center justify-between border-b px-3 text-xs"><span>Disk compared with your draft</span><button className="wb-action" onClick={() => setComparison(null)}>Back to editor</button></div><DiffView path={document.path} old={comparison.contents} next={document.draft} /></> : media && (!sourceOpen || !textPreview) ? <Preview key={media.kind === "svg" ? `${document.path}:${document.snapshot.hash}` : document.path} item={media} contents={document.draft} /> : <CodeEditor key={document.path} path={document.path} line={line} value={document.draft} onChange={draft => workbench.update(document.path, current => ({ ...current, draft }))} save={() => { void workbench.save(document.path) }} />}
    </Suspense>}
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
  </div>
}
