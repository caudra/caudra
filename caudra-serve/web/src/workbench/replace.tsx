import { useMemo, useRef, useState } from "react"
import { toast } from "sonner"

import { Sticky } from "#web/components/surfaces/sticky"
import { DialogBody } from "#web/components/ui/dialog"
import { usePanel } from "#web/router"
import type { workbenchClient } from "@/workbench/client"
import { WorkbenchDialog } from "./dialogs"
import { readDrafts } from "./drafts"
import { useHostedWorkbench } from "./editors"
import { errorMessage } from "@/lib/error-message"
import { defaultSelection, hasDraft, replacementResult, selectedFiles, selectedMatches, type ReplacementPreview, type ReplacementState } from "./replace-model"
import type { ReplaceRequest } from "@/workbench/schema"

export function Replacements({ hostKey, client, request, busy, setBusy, close }: {
  hostKey: string
  client: ReturnType<typeof workbenchClient>
  request: ReplaceRequest
  busy: boolean
  setBusy: (busy: boolean) => void
  close: () => void
}) {
  const [state, setState] = useState<ReplacementState>({ phase: "idle" })
  const running = useRef(false)
  const editors = useHostedWorkbench(hostKey)?.workbench
  const restored = useMemo(() => readDrafts(hostKey, sessionStorage), [hostKey])
  const documents = editors?.documents ?? restored
  const latestDocuments = useRef(documents)
  latestDocuments.current = documents
  const { setPanel } = usePanel()
  const changes = () => { setPanel("changes"); close() }
  const preview = async () => {
    if (running.current) return
    running.current = true
    setBusy(true)
    setState({ phase: "loading" })
    try {
      const preview = await client.replacePreview(request)
      setState({ phase: "preview", request, preview, selected: defaultSelection(preview, latestDocuments.current) })
    } catch (error) { setState({ phase: "failed", error: errorMessage(error) }) }
    finally { running.current = false; setBusy(false) }
  }
  const apply = async (preview: ReplacementPreview) => {
    if (running.current) return
    running.current = true
    setBusy(true)
    setState({ ...preview, phase: "applying" })
    try {
      const result = await client.replaceApply({ ...preview.request, files: selectedFiles(preview) })
      setState({ phase: "done", result })
      const paths = new Set(result.files.filter(file => file.status === "replaced").map(file => file.path))
      if (paths.size > 0) {
        toast("Replacements saved. Review the changes in Changes.", { action: { label: "Open Changes", onClick: changes } })
        await editors?.settle(paths)
      }
    } catch (error) {
      setState({ phase: "failed", error: `${errorMessage(error)} Some files may have changed. Review Changes and preview again before retrying.` })
    } finally { running.current = false; setBusy(false) }
  }
  const current = "preview" in state ? state : null
  const count = current ? selectedFiles(current).length : 0
  const matches = current ? selectedMatches(current) : 0
  const selectedDraft = current?.preview.files.some(file => current.selected.has(file.path) && hasDraft(documents, file.path))
  return <div className="flex min-h-0 flex-1 flex-col gap-3" aria-label="Replacements">
    <div className="flex shrink-0 flex-wrap items-center gap-2">
      <button className="wb-action border" disabled={busy || !request.query} onClick={() => { void preview() }}>{state.phase === "loading" ? "Preparing preview…" : "Preview replacements"}</button>
      {current && <button className="wb-action border" disabled={busy || count === 0} onClick={() => setState({ ...current, phase: "confirming" })}>Replace in {count} {count === 1 ? "file" : "files"}</button>}
    </div>
    {state.phase === "idle" && <p className="text-xs text-muted-foreground">Preview saved files before replacing text. Select whole files, not individual matches.</p>}
    {state.phase === "loading" && <p role="status" className="text-xs text-muted-foreground">Reading matching files…</p>}
    {state.phase === "failed" && <p role="alert" className="wb-error">{state.error}</p>}
    {current && <>
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-x-3 text-xs">
        <label className="flex min-h-11 items-center gap-2"><input type="checkbox" aria-label="Select all files" disabled={busy} checked={count > 0 && count === current.preview.files.length} ref={input => { if (input) input.indeterminate = count > 0 && count < current.preview.files.length }} onChange={event => setState({ ...current, selected: new Set(event.target.checked ? current.preview.files.map(file => file.path) : []) })} />Select all files</label>
        <span role="status">{count} of {current.preview.files.length} files selected · {matches} {current.preview.truncated ? "shown " : ""}{matches === 1 ? "match" : "matches"}</span>
      </div>
      {current.preview.truncated && <p role="alert" className="text-xs">Preview limit reached. Applying replaces every match in selected files, including matches not shown. Narrow your search to see more.</p>}
      {selectedDraft && <p role="alert" className="text-xs">A selected file has unsaved edits. Replacement changes the saved file only. Your draft stays in its tab with a conflict banner.</p>}
      {current.preview.files.length === 0 && <p role="status" className="text-sm text-muted-foreground">No matching files.</p>}
      <DialogBody className="overscroll-contain [@media(height<42rem)]:scroll-pt-0!" aria-label="Replacement preview">
        {current.preview.files.map(file => <section key={file.path} className="mb-3 rounded border" aria-label={file.path}>
          <Sticky className="rounded-t border-border data-stuck:rounded-none [@media(height<42rem)]:static">
            <label className="flex min-h-11 items-center gap-2 px-3 py-2 text-xs">
              <input type="checkbox" aria-label={`Replace in ${file.path}`} disabled={busy} checked={current.selected.has(file.path)} onChange={event => {
                const selected = new Set(current.selected)
                if (event.target.checked) selected.add(file.path)
                else selected.delete(file.path)
                setState({ ...current, selected })
              }} />
              <span className="min-w-0 flex-1 break-all font-medium">{file.path}{hasDraft(documents, file.path) && <span className="wb-draft-label block text-muted-foreground">has unsaved edits</span>}</span>
              <span className="shrink-0 text-muted-foreground">{file.matches.length} {current.preview.truncated ? "shown" : file.matches.length === 1 ? "match" : "matches"}</span>
            </label>
          </Sticky>
          {file.matches.map((match, index) => <div key={index} className="wb-replacement border-b px-3 py-2">
            <span className="text-xs text-muted-foreground">Line {match.line}, column {match.column}</span>
            <div className="wb-removed"><span aria-hidden="true">− </span><span className="sr-only">Before </span><del>{match.before || "(empty)"}</del></div>
            <div className="wb-added"><span aria-hidden="true">+ </span><span className="sr-only">After </span><ins>{match.after || "(empty)"}</ins></div>
          </div>)}
        </section>)}
      </DialogBody>
    </>}
    {state.phase === "done" && <div className="min-h-0 overflow-auto overscroll-contain" aria-label="Replacement results">
      <p role="status" className="mb-2 text-sm">Replacement finished. Review changed files in Changes. There is no undo.</p>
      <button className="wb-action mb-2 border" onClick={changes}>Open Changes</button>
      {state.result.files.map(file => <section key={file.path} className="mb-2 rounded border p-3 text-xs" aria-label={file.path}><h3 className="mb-1 break-all font-medium">{file.path}</h3><p className="whitespace-pre-wrap break-words">{replacementResult(file)}</p></section>)}
    </div>}
    {state.phase === "confirming" && <WorkbenchDialog action={{
      title: "Replace saved files?", action: "Replace files", destructive: true,
      description: `Replace ${state.preview.truncated ? "at least " : ""}${matches} ${matches === 1 ? "match" : "matches"} in ${count} ${count === 1 ? "file" : "files"}? This cannot be undone.${state.preview.truncated ? " Matches not shown in the preview will also change." : ""}${selectedDraft ? " Unsaved drafts will be kept and show a conflict banner." : ""}`,
      run: () => apply(state),
    }} close={() => setState(current => current.phase === "confirming" ? { ...current, phase: "preview" } : current)} />}
    {state.phase === "applying" && <p role="status" className="text-xs">Replacing saved files…</p>}
  </div>
}
