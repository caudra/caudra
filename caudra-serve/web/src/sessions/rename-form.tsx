import { useState } from "react"

import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import type { ListedSession } from "@/sessions/api"
import { useApp } from "@/store"

/** Renames the focused session. Inside the title field it does nothing, so a question card never takes it. */
export const RENAME_KEY = "F2"

export default function RenameSession({
  session,
  close,
}: {
  session: ListedSession
  close: () => void
}) {
  const change = useApp((state) => state.changeSession)
  const [title, setTitle] = useState(session.title || session.name)
  const [error, setError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  return (
    <form
      className="min-w-0 space-y-1 p-1"
      onSubmit={(event) => {
        event.preventDefault()
        if (!title.trim() || saving) return
        setSaving(true)
        void change(session, { title: title.trim() }, "Session renamed")
          .then(close)
          .catch((error) => {
            setError(error instanceof Error ? error.message : "Could not rename the session")
          })
          .finally(() => setSaving(false))
      }}
    >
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
