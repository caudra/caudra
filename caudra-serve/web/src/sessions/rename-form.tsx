import { useState, type FormEvent } from "react"

import { Button } from "#web/components/ui/button"
import { DialogBody, DialogFooter, DialogForm } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import type { ListedSession } from "@/sessions/api"
import { useApp } from "@/store"

/** Renames the focused session. Inside the title field it does nothing, so a question card never takes it. */
export const RENAME_KEY = "F2"

export default function RenameSession({
  session,
  close,
  dialog = false,
}: {
  session: ListedSession
  close: () => void
  /** Lays the form out as a dialog's body and pinned footer. */
  dialog?: boolean
}) {
  const change = useApp((state) => state.changeSession)
  const [title, setTitle] = useState(session.title || session.name)
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const onSubmit = (event: FormEvent) => {
    event.preventDefault()
    if (!title.trim() || saving) return
    setSaving(true)
    void change(session, { title: title.trim() }, "Session renamed")
      .then(close)
      .catch((error) => {
        setError(error instanceof Error ? error.message : "Could not rename the session")
      })
      .finally(() => setSaving(false))
  }
  const fields = (
    <>
      <Input
        aria-label="Session title"
        autoFocus
        value={title}
        disabled={saving}
        onChange={(event) => setTitle(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === RENAME_KEY) event.preventDefault()
          if (event.key === "Escape") {
            event.preventDefault()
            close()
          }
        }}
      />
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </>
  )
  if (dialog)
    return (
      <DialogForm onSubmit={onSubmit}>
        <DialogBody className="space-y-1">{fields}</DialogBody>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={saving} onClick={close}>
            Cancel
          </Button>
          <Button type="submit" disabled={saving || !title.trim()}>
            Save
          </Button>
        </DialogFooter>
      </DialogForm>
    )
  return (
    <form className="min-w-0 space-y-1 p-1" onSubmit={onSubmit}>
      {fields}
      <div className="flex gap-1">
        <Button type="submit" size="sm" disabled={saving || !title.trim()}>
          Save
        </Button>
        <Button type="button" size="sm" variant="ghost" disabled={saving} onClick={close}>
          Cancel
        </Button>
      </div>
    </form>
  )
}
