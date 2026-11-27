import { useEffect, useState, type ReactNode } from "react"

import type { TabId, WorktreeTab } from "@/center/model"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { baseName } from "@/lib/paths"
import { useApp } from "@/store"
import { WorkbenchError } from "@/workbench/client"
import { mergePreviewNote } from "@/workbench/compare"
import type { HostedWorkbench } from "#web/workbench/editors"
import { HostedTab } from "#web/workbench/hosted-tab"
import { errorMessage } from "@/lib/error-message"
import type { FileConflict, ResolveRequest } from "@/workbench/schema"
import { MergeEditor } from "./editor"

const STALE_STATUS = 409
const NOT_CONFLICTED_STATUS = 404
export const STALE_TEXT = "The conflict changed since this editor read it. Reload to merge the latest version. Your Result is kept."
export const NOT_CONFLICTED = "This file has no merge conflict anymore."
export const CHOICE_LABELS = { current: "Keep Current", incoming: "Keep Incoming", delete: "Delete File" } as const
const CHOICE_TEXT: Record<FileConflict["kind"], string> = {
  deleted_by_us: "Current deleted this file, and Incoming changed it.",
  deleted_by_them: "Incoming deleted this file, and Current changed it.",
  binary: "Both sides changed this file, and it does not merge line by line.",
  text: "Pick the side to keep.",
  added_by_both: "Pick the side to keep.",
}

/** The kinds whose only text says to pick a side. */
const SIDE_CHOICES: ReadonlySet<FileConflict["kind"]> = new Set(["text", "added_by_both"])
export const PREVIEW_PICK = "This file does not merge line by line, so the merge would stop for you to pick a side."

type Choice = Extract<ResolveRequest, { choice: unknown }>["choice"]
type Resolution = { contents: string } | { choice: Choice }
type Loaded = { kind: "loading" } | { kind: "ready"; conflict: FileConflict } | { kind: "error"; message: string; resolved: boolean }
type MergeTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "merge" }>; shown: boolean; focused: boolean }

/** A conflicted file's merge editor, or for a conflict that does not merge as text, a choice of side. */
export default function MergeTab(props: MergeTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <Merge {...props} hosted={hosted} />}</HostedTab>
}

function Merge({ id, tab, shown, focused, hosted: { workbench, client } }: MergeTabProps & { hosted: HostedWorkbench }) {
  const { path } = tab
  const [load, setLoad] = useState<Loaded>({ kind: "loading" })
  const [generation, setGeneration] = useState(0)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [stale, setStale] = useState(false)
  const drop = useApp(state => state.dropCenterTab)
  const reveal = useApp(state => state.revealConflict[id])
  const document = Object.hasOwn(workbench.documents, path) ? workbench.documents[path] : null
  useEffect(() => {
    let disposed = false
    setLoad({ kind: "loading" })
    client.conflict(path).then(
      conflict => { if (!disposed) setLoad({ kind: "ready", conflict }) },
      (error: unknown) => { if (!disposed) setLoad({ kind: "error", message: errorMessage(error), resolved: error instanceof WorkbenchError && error.status === NOT_CONFLICTED_STATUS }) },
    )
    return () => { disposed = true }
  }, [client, path, generation])

  const resolve = async (conflict: FileConflict, resolution: Resolution) => {
    setBusy(true)
    setError(null)
    try {
      await client.resolve({ path, ...resolution, expected: { stage_ids: conflict.stage_ids, result_hash: conflict.result_hash }, stage: true })
      await workbench.read(path, true)
      await workbench.settle(new Set([path]))
      drop(id)
    } catch (error) {
      if (error instanceof WorkbenchError && error.status === STALE_STATUS) setStale(true)
      else setError(errorMessage(error))
    } finally {
      setBusy(false)
    }
  }
  const reload = () => {
    setStale(false)
    setError(null)
    setGeneration(generation + 1)
  }

  const notice = <>
    {stale && <div role="alert" className="flex shrink-0 flex-wrap items-center gap-2 border-b bg-muted px-3 py-2 text-xs">
      <p className="min-w-0 flex-1">{STALE_TEXT}</p>
      <button className="wb-action border" onClick={reload}>Reload</button>
    </div>}
    {error && <p role="alert" className="wb-error">{error}</p>}
  </>
  if (load.kind === "loading") return <p className="wb-empty">Loading conflict…</p>
  if (load.kind === "error") {
    return load.resolved
      ? <div className="wb-empty space-y-3"><p>{NOT_CONFLICTED}</p><button className="wb-action border" onClick={() => drop(id)}>Close tab</button></div>
      : <p role="alert" className="wb-error">{load.message}</p>
  }
  const { conflict } = load
  if (conflict.auto_result === null) {
    return <Chooser path={path} conflict={conflict} open={shown} busy={busy} notice={notice} choose={choice => { void resolve(conflict, { choice }) }} cancel={() => drop(id)} />
  }
  return <>
    {notice}
    {document?.error && <p role="alert" className="wb-error">{document.error}</p>}
    {document?.snapshot?.kind === "text"
      ? <MergeEditor path={path} conflict={conflict} focused={focused} reveal={reveal} editing={{
        draft: document.draft, onDisk: document.draft === document.snapshot.contents, busy,
        update: draft => workbench.update(path, current => ({ ...current, draft })), complete: contents => resolve(conflict, { contents }),
      }} />
      : !document?.error && <p className="wb-empty">Loading file…</p>}
  </>
}

type MergePreviewTabProps = { id: TabId; tab: Extract<WorktreeTab, { kind: "merge-preview" }>; focused: boolean }

/** One file as merging a commit into another would leave it, read-only: the merge's own Result, and
 * for a conflict that does not merge as text, what it would ask. */
export function MergePreviewTab(props: MergePreviewTabProps) {
  return <HostedTab id={props.id} tab={props.tab}>{hosted => <MergePreview {...props} client={hosted.client} />}</HostedTab>
}

function MergePreview({ tab, focused, client }: MergePreviewTabProps & { client: HostedWorkbench["client"] }) {
  const { path, from, base, head, baseLabel, headLabel } = tab
  const [load, setLoad] = useState<Loaded>({ kind: "loading" })
  useEffect(() => {
    let disposed = false
    setLoad({ kind: "loading" })
    client.compareConflict({ base, head, path, from, base_label: baseLabel, head_label: headLabel }).then(
      conflict => { if (!disposed) setLoad({ kind: "ready", conflict }) },
      (error: unknown) => { if (!disposed) setLoad({ kind: "error", message: errorMessage(error), resolved: false }) },
    )
    return () => { disposed = true }
  }, [client, base, head, path, from, baseLabel, headLabel])
  return <>
    <p role="status" className="shrink-0 border-b bg-muted px-3 py-2 text-xs">{mergePreviewNote(headLabel, baseLabel)}</p>
    {load.kind === "loading" ? <p className="wb-empty">Loading conflict…</p>
      : load.kind === "error" ? <p role="alert" className="wb-error">{load.message}</p>
      : load.conflict.auto_result === null ? <p className="wb-empty">{SIDE_CHOICES.has(load.conflict.kind) ? "" : `${CHOICE_TEXT[load.conflict.kind]} `}{PREVIEW_PICK}</p>
      : <MergeEditor path={path} conflict={load.conflict} focused={focused} reveal={undefined} />}
  </>
}

type ChooserProps = { path: string; conflict: FileConflict; open: boolean; busy: boolean; notice: ReactNode; choose: (choice: Choice) => void; cancel: () => void }

/** Settles a conflict that does not merge as text by keeping one side, or deleting the file. */
function Chooser({ path, conflict, open, busy, notice, choose, cancel }: ChooserProps) {
  const { labels, stage_ids } = conflict
  const sides = [labels.current && `Current: ${labels.current}`, labels.incoming && `Incoming: ${labels.incoming}`].filter(Boolean).join(" · ")
  return <>
    <p className="wb-empty">{CHOICE_TEXT[conflict.kind]}</p>
    <Dialog open={open} onOpenChange={next => { if (!next && !busy) cancel() }}>
      <DialogContent className="workbench" showCloseButton={!busy}>
        <DialogHeader>
          <DialogTitle>Resolve {baseName(path)}</DialogTitle>
          <DialogDescription className="break-words">{CHOICE_TEXT[conflict.kind]} {sides}</DialogDescription>
        </DialogHeader>
        {notice}
        <DialogFooter className="flex-wrap">
          <Button className="min-h-11" variant="outline" disabled={busy} onClick={cancel}>Cancel</Button>
          <Button className="min-h-11" variant="destructive" disabled={busy} onClick={() => choose("delete")}>{CHOICE_LABELS.delete}</Button>
          {stage_ids.incoming !== null && <Button className="min-h-11" variant="outline" disabled={busy} onClick={() => choose("incoming")}>{CHOICE_LABELS.incoming}</Button>}
          {stage_ids.current !== null && <Button className="min-h-11" disabled={busy} onClick={() => choose("current")}>{CHOICE_LABELS.current}</Button>}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>
}
