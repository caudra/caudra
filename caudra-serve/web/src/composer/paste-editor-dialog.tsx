import { useEffect, useRef, useState } from "react"
import type { EditorView } from "@codemirror/view"
import { toast } from "sonner"

import { byteLength, draftRefusal, type Draft } from "@/composer/draft"
import { EDIT_PASTE_TITLE, holdsChip, linesLabel, replacePaste, spliced } from "@/composer/pastes"
import { formatBytes } from "#web/lib/bytes"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { editField } from "#web/composer/paste-field"
import type { PasteEditorProps } from "#web/composer/paste-editor"
import { PasteEditorBody } from "./paste-editor-body"

export const DISCARD_QUESTION = "Discard your edits?"
export const KEEP_EDITING = "Keep editing"
export const DISCARD = "Discard"
export const SAVE = "Save"
export const INSERT_AS_TEXT = "Insert as text"
export const REMOVE = "Remove"
export const CANCEL = "Cancel"
const SAVE_KEY = "s"
const EDITOR_PANELS = ".cm-panel"

type Edit = (field: HTMLTextAreaElement) => void

/** Asks whether to drop unsaved edits, Keep editing taking the focus. */
export function DiscardConfirm({ keep, discard }: { keep: () => void; discard: () => void }) {
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-2" data-testid="paste-discard">
      <span className="flex-1">{DISCARD_QUESTION}</span>
      <Button variant="outline" autoFocus onClick={keep}>
        {KEEP_EDITING}
      </Button>
      <Button variant="destructive" onClick={discard}>
        {DISCARD}
      </Button>
    </div>
  )
}

/** Edits `chip`'s text. Every way out closes the dialog first and edits the
 * field after, once the dialog's focus trap lets go of it, so the edit goes
 * through the field's own undo. A chip that leaves its place in the draft
 * closes the dialog, and nothing touches the field unless the field still
 * shows the chip where it was. A Save or Cancel leaves the caret after the
 * chip, where Enter sends. */
export default function PasteEditorDialog({ chip, draft, field, live, setDraft, close }: PasteEditorProps) {
  const paste = holdsChip(draft, chip) ? draft.pastes?.find((entry) => entry.id === chip.id) : undefined
  const [text, setText] = useState(paste?.text ?? "")
  const [confirming, setConfirming] = useState(false)
  const view = useRef<EditorView | null>(null)
  const after = useRef<Edit | null>(null)
  const gone = paste === undefined

  useEffect(() => {
    if (gone) close()
  }, [gone, close])

  if (!paste) return null
  const dirty = text !== paste.text
  const blank = text.trim() === ""
  const finish = (edit: Edit) => {
    after.current = edit
    close()
  }
  const fits = (next: Draft) => {
    const refusal = draftRefusal(next)
    if (refusal) toast.error(refusal)
    return refusal === null
  }
  const cancel = () => finish((input) => input.setSelectionRange(chip.end, chip.end))
  const save = () => {
    if (blank) return
    const replaced = dirty ? replacePaste(draft, chip, text) : null
    if (!replaced) return cancel()
    const next = { ...draft, pastes: replaced.pastes }
    if (!fits(spliced(next, chip.start, chip.end, replaced.label))) return
    finish((input) => {
      setDraft(next)
      editField(input, chip.start, chip.end, replaced.label)
    })
  }
  const insert = () => {
    if (fits(spliced(draft, chip.start, chip.end, text))) finish((input) => editField(input, chip.start, chip.end, text))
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
          const input = field.current
          const edit = after.current
          if (!input || !edit || !live()) return
          event.preventDefault()
          input.focus()
          edit(input)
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
          <DialogTitle>{EDIT_PASTE_TITLE}</DialogTitle>
          <DialogDescription>
            {linesLabel(text)} · {formatBytes(byteLength(text))}
          </DialogDescription>
        </DialogHeader>
        <PasteEditorBody value={paste.text} onChange={setText} view={view} />
        {confirming && <DiscardConfirm keep={keepEditing} discard={cancel} />}
        <DialogFooter>
          <Button variant="destructive" className="sm:me-auto" onClick={() => finish((input) => editField(input, chip.start, chip.end, ""))}>
            {REMOVE}
          </Button>
          <Button variant="outline" onClick={insert}>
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
