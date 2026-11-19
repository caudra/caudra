import { useEffect, useRef, useState } from "react"
import type { EditorView } from "@codemirror/view"

import { byteLength } from "@/composer/draft"
import { chipRanges, pasteLines, replacePaste } from "@/composer/pastes"
import { formatBytes } from "#web/binary/summary"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { editField } from "#web/composer/paste-field"
import type { PasteEditorProps } from "#web/composer/paste-editor"
import { counted } from "#web/lib/clipboard"
import { PasteEditorBody } from "./paste-editor-body"

export const PASTE_EDITOR_TITLE = "Edit pasted text"
export const DISCARD_QUESTION = "Discard your edits?"
export const KEEP_EDITING = "Keep editing"
export const DISCARD = "Discard"
export const SAVE = "Save"
export const INSERT_AS_TEXT = "Insert as text"
export const REMOVE = "Remove"
const CANCEL = "Cancel"
const SAVE_KEY = "s"
const EDITOR_PANELS = ".cm-panel"

type Edit = (field: HTMLTextAreaElement) => void

/** Edits chip `id`'s text. Every way out closes the dialog first and edits
 * the field after, once the dialog's focus trap lets go of it, so the edit
 * goes through the field's own undo. A chip that leaves the draft closes the
 * dialog without touching the field. */
export default function PasteEditorDialog({ id, draft, field, setDraft, close }: PasteEditorProps) {
  const range = chipRanges(draft).find((chip) => chip.id === id)
  const paste = range && draft.pastes?.find((entry) => entry.id === id)
  const [text, setText] = useState(paste?.text ?? "")
  const [confirming, setConfirming] = useState(false)
  const view = useRef<EditorView | null>(null)
  const after = useRef<Edit | null>(null)
  const gone = paste === undefined

  useEffect(() => {
    if (gone) close()
  }, [gone, close])

  if (!range || !paste) return null
  const dirty = text !== paste.text
  const blank = text.trim() === ""
  const finish = (edit: Edit) => {
    after.current = edit
    close()
  }
  const toChip: Edit = (input) => input.setSelectionRange(range.start, range.start)
  const cancel = () => finish(toChip)
  const save = () => {
    if (blank) return
    const replaced = dirty ? replacePaste(draft, id, text) : null
    if (!replaced) return cancel()
    finish((input) => {
      setDraft({ ...draft, pastes: replaced.pastes })
      editField(input, range.start, range.end, replaced.label)
      toChip(input)
    })
  }
  const keepEditing = () => {
    setConfirming(false)
    view.current?.focus()
  }

  return (
    <Dialog open onOpenChange={(open) => open || cancel()}>
      <DialogContent
        className="paste-editor"
        showCloseButton={false}
        data-testid="paste-editor"
        onOpenAutoFocus={(event) => event.preventDefault()}
        onCloseAutoFocus={(event) => {
          event.preventDefault()
          const input = field.current
          if (!input || !after.current) return
          input.focus()
          after.current(input)
        }}
        onEscapeKeyDown={(event) => {
          if (event.target instanceof Element && event.target.closest(EDITOR_PANELS)) return event.preventDefault()
          if (!dirty && !confirming) return
          event.preventDefault()
          if (confirming) keepEditing()
          else setConfirming(true)
        }}
        onInteractOutside={(event) => {
          if (!dirty) return
          event.preventDefault()
          setConfirming(true)
        }}
        onKeyDown={(event) => {
          if (!(event.metaKey || event.ctrlKey) || event.altKey || event.key.toLowerCase() !== SAVE_KEY) return
          event.preventDefault()
          save()
        }}
      >
        <DialogHeader>
          <DialogTitle>{PASTE_EDITOR_TITLE}</DialogTitle>
          <DialogDescription>
            {counted(pasteLines(text), "line", "lines")} · {formatBytes(byteLength(text))}
          </DialogDescription>
        </DialogHeader>
        <PasteEditorBody value={paste.text} onChange={setText} view={view} />
        {confirming && (
          <div role="alert" className="flex flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-2" data-testid="paste-discard">
            <span className="flex-1">{DISCARD_QUESTION}</span>
            <Button variant="outline" autoFocus onClick={keepEditing}>
              {KEEP_EDITING}
            </Button>
            <Button variant="destructive" onClick={cancel}>
              {DISCARD}
            </Button>
          </div>
        )}
        <DialogFooter>
          <Button variant="destructive" className="sm:me-auto" onClick={() => finish((input) => editField(input, range.start, range.end, ""))}>
            {REMOVE}
          </Button>
          <Button variant="outline" onClick={() => finish((input) => editField(input, range.start, range.end, text))}>
            {INSERT_AS_TEXT}
          </Button>
          <Button variant="outline" onClick={cancel}>
            {CANCEL}
          </Button>
          <Button disabled={blank} onClick={save}>
            {SAVE}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
