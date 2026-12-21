import { useId, type FormEvent } from "react"
import { PlusIcon, XIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import { Textarea } from "#web/components/ui/textarea"
import { Field } from "#web/env/env-sections"
import { BusyIcon } from "#web/memory/busy-icon"
import { useMemoryMachine } from "#web/memory/links"
import { useMemoryNote } from "@/headless/use-memory-note"
import type { MemoryOwner } from "@/memory/api"
import { CANCEL, CREATE, NEW_NOTE, NOTE_NAME, NOTE_NAME_HINT, NOTE_TEXT, SAVING } from "@/memory/text"

/** Writes a new note into `collection`, refused when one of its name exists, then opens it. */
export function NewNoteDialog({ owner, collection, onClose, onCreated }: { owner: MemoryOwner; collection: string; onClose: () => void; onCreated: (name: string) => void }) {
  const id = useId()
  const editor = useMemoryNote(owner, collection, null)
  const machine = useMemoryMachine(owner)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    const outcome = await editor.save()
    if (outcome.done) onCreated(outcome.name)
  }
  return (
    <Dialog open onOpenChange={(open) => { if (!open) onClose() }}>
      <DialogContent className="sm:max-w-2xl max-sm:h-[calc(100dvh-2rem)]" data-testid="memory-new-note">
        <form className="contents" onSubmit={(event) => void submit(event)} noValidate>
          <DialogHeader>
            <DialogTitle>{NEW_NOTE} · {machine}</DialogTitle>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field id={`${id}-name`} label={NOTE_NAME} hint={NOTE_NAME_HINT} problem={editor.nameProblem}>
              <Input id={`${id}-name`} value={editor.named} autoComplete="off" spellCheck={false} aria-invalid={editor.nameProblem !== null} onChange={(event) => editor.setNamed(event.target.value)} className="font-mono pointer-coarse:min-h-11" data-testid="memory-new-note-name" />
            </Field>
            <Field id={`${id}-body`} label={NOTE_TEXT} problem={null}>
              <Textarea id={`${id}-body`} rows={12} value={editor.body} onChange={(event) => editor.setBody(event.target.value)} className="font-mono" data-testid="memory-new-note-body" />
            </Field>
            {editor.problem && <Notice tone="danger" role="alert" data-testid="memory-new-note-failed">{editor.problem}</Notice>}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onClose} className="pointer-coarse:min-h-11"><XIcon />{CANCEL}</Button>
            <Button type="submit" disabled={editor.saving} className="pointer-coarse:min-h-11" data-testid="memory-new-note-save"><BusyIcon busy={editor.saving} icon={PlusIcon} />{editor.saving ? SAVING : CREATE}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
