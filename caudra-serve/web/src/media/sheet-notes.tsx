import { AtSignIcon, StickyNoteIcon } from "lucide-react"
import { toast } from "sonner"

import { noteRefusal } from "@/annotate/playback"
import { describeSidecar, targetPhrase, withNoteText, withoutNote, withSheetNote, type Note } from "@/annotate/sidecar"
import { textAttachment } from "@/composer/draft"
import { errorMessage } from "@/lib/error-message"
import { NotesList } from "#web/annotate/notes-list"
import { NOTES_NOT_SAVED, isConflict, useSidecar } from "#web/annotate/use-sidecar"
import { usePanel } from "#web/router"
import type { HostedWorkbench } from "#web/workbench/editors"
import { ATTACH_TO_CHAT, NEWER_NOTES, notesName } from "#web/workbench/image-notes"
import { useAddToChat } from "#web/workbench/open"
import type { Workbench } from "#web/workbench/use-workbench"
import { ADD_NOTE, ADD_NOTE_TITLE, NOTES_STALE, SELECT, UNREADABLE_NOTES } from "./sheet-words"

/** The worktree a view's notes live in: its client, and the workbench that hears when they change. */
export interface NotesHost {
  client: HostedWorkbench["client"]
  workbench: Pick<Workbench, "batch" | "includeIgnored">
}

const NO_ACTIVE = () => {}
const NO_SHEET_NOTES: Note[] = []

/** The notes kept beside the workbook at `path` in `host`, each on a range of its cells. Add note
 * puts a note on the cells `selected` names, made on the file as it is now, the version `hash`,
 * and Select hands a note's range to `go`. A quiet line says when the workbook changed since. Notes
 * save to their own file, so a workbook the view only reads takes them too. Attach to chat adds the
 * notes in words. */
export function SheetNotes({ host, path, hash, selected, go }: { host: NotesHost; path: string; hash: string | null; selected: () => string | null; go: (range: string) => void }) {
  const { notes, save, change, settled } = useSidecar(host.client, host.workbench, path, "sheet")
  const { sessionId } = usePanel()
  const addToChat = useAddToChat()
  const name = path.split("/").at(-1) || path
  const sidecar = notes.kind === "read" ? notes.sidecar : null
  const editable = notes.kind === "none" || (notes.kind === "read" && !notes.readOnly)
  const message =
    notes.kind === "failed"
      ? notes.error
      : notes.kind === "unreadable"
        ? UNREADABLE_NOTES
        : notes.kind === "read" && notes.readOnly
          ? NEWER_NOTES
          : sidecar !== null && hash !== null && sidecar.source.sha256 !== hash
            ? NOTES_STALE
            : null

  const add = async () => {
    const range = selected()
    const base = await settled()
    if (range === null || hash === null || (base.kind !== "none" && base.kind !== "read")) return
    const kept = base.kind === "read" ? base.sidecar : null
    const refusal = noteRefusal(kept, [])
    if (refusal) throw new Error(refusal)
    const next = withSheetNote(kept, range, { name, sha256: hash, media: "sheet" }, new Date().toISOString())
    await save(base, next).catch((error: unknown) => toast.error(isConflict(error) ? NOTES_NOT_SAVED : errorMessage(error)))
  }

  const attach = async () => {
    const written = await settled()
    if (written.kind !== "read") return
    const original = hash === null ? "unchecked" : written.sidecar.source.sha256 === hash ? "matches" : "changed"
    addToChat({ ...textAttachment(describeSidecar(written.sidecar, original)), name: notesName(name) })
  }

  const run = (action: () => Promise<unknown>) => () => {
    action().catch((error: unknown) => toast.error(errorMessage(error)))
  }

  return (
    <div className="flex flex-col" data-testid="sheet-notes">
      {(notes.kind === "read" || notes.kind === "none") && (
        <NotesList
          notes={sidecar?.notes ?? NO_SHEET_NOTES}
          summarize={targetPhrase}
          readOnly={notes.kind === "read" && notes.readOnly}
          save={(id, text) => change((kept) => withNoteText(kept, id, text))}
          remove={(id) => change((kept) => withoutNote(kept, id))}
          onActive={NO_ACTIVE}
          go={{ label: SELECT, run: ({ target }) => target.type === "sheet" && go(target.range) }}
        />
      )}
      {message && <p className="px-3 pt-1 text-xs text-muted-foreground">{message}</p>}
      <div className="flex flex-wrap items-center gap-1 p-1">
        <button className="media-action" title={ADD_NOTE_TITLE} disabled={!editable || hash === null} onClick={run(add)}>
          <StickyNoteIcon className="size-4" />
          {ADD_NOTE}
        </button>
        <button className="media-action" disabled={!sessionId || sidecar === null} onClick={run(attach)}>
          <AtSignIcon className="size-4" />
          {ATTACH_TO_CHAT}
        </button>
      </div>
    </div>
  )
}
