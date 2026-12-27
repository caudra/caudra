import { useId, useState } from "react"
import { useParams } from "@tanstack/react-router"
import { ArrowLeftIcon, FolderInputIcon, PencilIcon, RotateCcwIcon, SaveIcon, Trash2Icon, XIcon } from "lucide-react"

import { MarkdownDocument } from "#web/chat/markdown"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Label } from "#web/components/ui/label"
import { Textarea } from "#web/components/ui/textarea"
import { PageHeader } from "#web/fleet/layout"
import { BusyIcon } from "#web/memory/busy-icon"
import { useMemoryMachine, useMemoryNavigate } from "#web/memory/links"
import { MoveDialog } from "#web/memory/move-dialog"
import { MemoryTopBar } from "#web/memory/quick-search"
import { useMemoryMove } from "@/headless/use-memory-bulk"
import { useMemoryProjects } from "@/headless/use-memory-collection"
import { useMemoryCollections } from "@/headless/use-memory-collections"
import { useMemoryNote } from "@/headless/use-memory-note"
import { HUB_MEMORY, type MemoryNoteText, type MemoryOwner } from "@/memory/api"
import { BULK_OUTCOMES, CANCEL, collectionLabel, DELETE, deleteNoteDetail, deleteTitle, EDIT, LOADING_NOTE, MEMORY_UNSUPPORTED, MOVE_TO, NOTE_TEXT, originLabel, RELOAD, SAVE, SAVING, tokenCount } from "@/memory/text"

/** One note of a collection, shown as Markdown, edited as text and saved at the revision read, moved to another
 * collection, which opens it there, or deleted. A save that finds the note changed since offers to read it again
 * rather than overwrite it, and a move that finds it changed reads it again before it offers another. */
export function NoteView({ owner, collection, name }: { owner: MemoryOwner; collection: string; name: string }) {
  const id = useId()
  const editor = useMemoryNote(owner, collection, name)
  const machine = useMemoryMachine(owner)
  const navigate = useMemoryNavigate(owner)
  const memory = useMemoryCollections(owner)
  const projects = useMemoryProjects(owner)
  const catalog = memory.view.state === "ready" ? memory.view.read : null
  const [deleting, setDeleting] = useState(false)
  const [moveFailure, setMoveFailure] = useState<string | null>(null)
  const [staleNote, setStaleNote] = useState<MemoryNoteText | null>(null)
  const move = useMemoryMove(owner, collection, catalog, (report, to) => {
    const result = "results" in report ? report.results.find((answered) => answered.name === name) : undefined
    if (result?.outcome === "moved") return navigate.note(to, name, true)
    if (result?.outcome === "stale") {
      setStaleNote(editor.note)
      editor.reload()
    }
    setMoveFailure("failure" in report ? report.failure : result === undefined ? null : (result.detail ?? BULK_OUTCOMES[result.outcome]))
    memory.reload()
  })
  const { view, note } = editor
  return (
    <div className="flex flex-col gap-4" data-testid="memory-note-page" data-name={name}>
      <MemoryTopBar owner={owner} collections={memory.collections} projects={projects}>
        <Button size="sm" variant="ghost" className="max-w-full pointer-coarse:min-h-11" onClick={() => navigate.collection(collection)} data-testid="memory-note-back">
          <ArrowLeftIcon /><span className="truncate">{collectionLabel(collection, memory.collections)}</span>
        </Button>
      </MemoryTopBar>
      {owner === HUB_MEMORY ? <PageHeader title={name} topic="memory" /> : <h2 className="font-mono text-base font-semibold break-all">{name}</h2>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_NOTE}</p>}
      {view.state === "unsupported" && <Notice tone="info">{MEMORY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="memory-note-unreadable">{view.message}</Notice>}
      {note !== null && (
        <>
          <p className="text-xs text-muted-foreground" data-testid="memory-note-meta">{[tokenCount(note.tokens), originLabel(note.origin), note.model].filter(Boolean).join(" · ")}</p>
          {editor.problem && (
            <Notice
              tone="danger"
              role="alert"
              data-testid="memory-note-problem"
              action={editor.stale && <Button size="sm" variant="outline" onClick={editor.reload} className="pointer-coarse:min-h-11" data-testid="memory-note-reload"><RotateCcwIcon />{RELOAD}</Button>}
            >
              {editor.problem}
            </Notice>
          )}
          {editor.editing ? (
            <div className="flex flex-col gap-1 text-sm">
              <Label htmlFor={`${id}-body`}>{NOTE_TEXT} · {machine}</Label>
              <Textarea id={`${id}-body`} rows={20} value={editor.body} onChange={(event) => editor.setBody(event.target.value)} className="font-mono" data-testid="memory-note-body" />
            </div>
          ) : (
            <div className="rounded-lg border p-4" data-testid="memory-note-text">
              <MarkdownDocument text={note.body} />
            </div>
          )}
          {editor.canWrite && (
            <div className="flex flex-wrap gap-2">
              {editor.editing ? (
                <>
                  <Button disabled={editor.saving} onClick={() => void editor.save()} className="pointer-coarse:min-h-11" data-testid="memory-note-save"><BusyIcon busy={editor.saving} icon={SaveIcon} />{editor.saving ? SAVING : SAVE}</Button>
                  <Button variant="outline" onClick={editor.cancel} className="pointer-coarse:min-h-11"><XIcon />{CANCEL}</Button>
                </>
              ) : (
                <>
                  <Button variant="outline" onClick={editor.edit} className="pointer-coarse:min-h-11" data-testid="memory-note-edit"><PencilIcon />{EDIT}</Button>
                  <Button variant="outline" disabled={catalog === null || note === staleNote} onClick={() => { setMoveFailure(null); move.start([note]) }} className="pointer-coarse:min-h-11" data-testid="memory-note-move"><FolderInputIcon />{MOVE_TO}</Button>
                  <Button variant="outline" onClick={() => setDeleting(true)} className="pointer-coarse:min-h-11" data-testid="memory-note-delete"><Trash2Icon />{DELETE}</Button>
                </>
              )}
            </div>
          )}
          {moveFailure && <Notice tone="danger" role="alert" data-testid="memory-note-move-failed">{moveFailure}</Notice>}
          <MoveDialog move={move} from={collection} collections={catalog?.collections ?? []} />
        </>
      )}
      <ConfirmAction
        open={deleting}
        onOpenChange={setDeleting}
        title={deleteTitle(name)}
        detail={deleteNoteDetail(machine, collection)}
        confirm={DELETE}
        onConfirm={() => void editor.remove().then((outcome) => { if (outcome.done) navigate.collection(collection) })}
        testId="memory-note-delete-confirm"
      />
    </div>
  )
}

/** The hub's note the address names. */
export function HubNotePage() {
  const { collection, name } = useParams({ strict: false })
  return collection === undefined || name === undefined ? null : <NoteView key={`${collection}/${name}`} owner={HUB_MEMORY} collection={collection} name={name} />
}
