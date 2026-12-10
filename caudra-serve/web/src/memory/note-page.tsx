import { useId, useState } from "react"
import { useParams } from "@tanstack/react-router"
import { ArrowLeftIcon } from "lucide-react"

import { MarkdownDocument } from "#web/chat/markdown"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Label } from "#web/components/ui/label"
import { Textarea } from "#web/components/ui/textarea"
import { PageHeader } from "#web/fleet/layout"
import { useMemoryNavigate } from "#web/memory/links"
import { useMemoryNote } from "@/headless/use-memory-note"
import { HUB_MEMORY, type MemoryOwner } from "@/memory/api"
import { byteSize, CANCEL, DELETE, DELETE_NOTE_DETAIL, deleteTitle, EDIT, LOADING_NOTE, MEMORY_UNSUPPORTED, NOTE_TEXT, originLabel, RELOAD, SAVE, SAVING } from "@/memory/text"

/** One note of a collection, shown as Markdown, edited as text and saved at the revision read, or deleted. A save
 * that finds the note changed since offers to read it again rather than overwrite it. */
export function NoteView({ owner, collection, name }: { owner: MemoryOwner; collection: string; name: string }) {
  const id = useId()
  const editor = useMemoryNote(owner, collection, name)
  const navigate = useMemoryNavigate(owner)
  const [deleting, setDeleting] = useState(false)
  const { view, note } = editor
  return (
    <div className="flex flex-col gap-4" data-testid="memory-note-page" data-name={name}>
      <Button size="sm" variant="ghost" className="self-start pointer-coarse:min-h-11" onClick={() => navigate.collection(collection)} data-testid="memory-note-back">
        <ArrowLeftIcon />{collection}
      </Button>
      {owner === HUB_MEMORY ? <PageHeader title={name} topic="memory" /> : <h2 className="font-mono text-base font-semibold break-all">{name}</h2>}
      {view.state === "loading" && <p role="status" className="text-muted-foreground">{LOADING_NOTE}</p>}
      {view.state === "unsupported" && <Notice tone="info">{MEMORY_UNSUPPORTED}</Notice>}
      {view.state === "failed" && <Notice tone="danger" role="alert" data-testid="memory-note-unreadable">{view.message}</Notice>}
      {note !== null && (
        <>
          <p className="text-xs text-muted-foreground" data-testid="memory-note-meta">{[byteSize(note.bytes), originLabel(note.origin), note.model].filter(Boolean).join(" · ")}</p>
          {editor.problem && (
            <Notice
              tone="danger"
              role="alert"
              data-testid="memory-note-problem"
              action={editor.stale && <Button size="sm" variant="outline" onClick={editor.reload} className="pointer-coarse:min-h-11" data-testid="memory-note-reload">{RELOAD}</Button>}
            >
              {editor.problem}
            </Notice>
          )}
          {editor.editing ? (
            <div className="flex flex-col gap-1 text-sm">
              <Label htmlFor={`${id}-body`}>{NOTE_TEXT}</Label>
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
                  <Button disabled={editor.saving} onClick={() => void editor.save()} className="pointer-coarse:min-h-11" data-testid="memory-note-save">{editor.saving ? SAVING : SAVE}</Button>
                  <Button variant="outline" onClick={editor.cancel} className="pointer-coarse:min-h-11">{CANCEL}</Button>
                </>
              ) : (
                <>
                  <Button variant="outline" onClick={editor.edit} className="pointer-coarse:min-h-11" data-testid="memory-note-edit">{EDIT}</Button>
                  <Button variant="outline" onClick={() => setDeleting(true)} className="pointer-coarse:min-h-11" data-testid="memory-note-delete">{DELETE}</Button>
                </>
              )}
            </div>
          )}
        </>
      )}
      <ConfirmAction
        open={deleting}
        onOpenChange={setDeleting}
        title={deleteTitle(name)}
        detail={DELETE_NOTE_DETAIL}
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
