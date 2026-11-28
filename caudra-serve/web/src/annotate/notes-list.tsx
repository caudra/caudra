import { useEffect, useId, useRef, useState } from "react"
import { Trash2Icon } from "lucide-react"

import { MAX_NOTE_CHARS } from "@/annotate/sidecar"
import { Button } from "#web/components/ui/button"
import { Textarea } from "#web/components/ui/textarea"
import { moveKeyboardTo } from "#web/lib/soft-keyboard"

export const NOTES = "Notes"
export const NO_NOTES = "No notes yet."
export const NOTE_PLACEHOLDER = "Add text"

export function noteLabel(number: number): string {
  return `Note ${number}`
}

export function deleteNoteLabel(number: number): string {
  return `Delete note ${number}`
}

export function goNoteLabel(label: string, number: number): string {
  return `${label} note ${number}`
}

/** A note as the list shows it, whatever its file holds: an id, its words, and what it points at. */
export type ListedNote<Target> = { id: string; text?: string; target: Target }

/** What a note's own button does with it, such as playing the span it points at, and the word on
 * that button. */
export type NoteAction<Target> = { label: string; run: (note: ListedNote<Target>) => void }

/** The notes on a file, numbered as the model reads them, each with where it points as `summarize`
 * words it. A note's text saves as its field is left. `save` and `remove` answer whether the notes
 * file took the change, and an unsaved text stays in its field to try again. Pointing at a note or
 * focusing it makes it the one `onActive` names, so the view can show what it marks. With `go`, each
 * note, read-only or not, has a button that hands it to `go.run` when pressed, by pointer or key,
 * and never when the note is only pointed at or focused. */
export function NotesList<Target>({
  notes,
  summarize,
  readOnly,
  save,
  remove,
  onActive,
  go
}: {
  notes: ListedNote<Target>[]
  summarize: (target: Target) => string
  readOnly: boolean
  save: (id: string, text: string) => Promise<boolean>
  remove: (id: string) => Promise<boolean>
  onActive: (id: string | null) => void
  go?: NoteAction<Target>
}) {
  const ids = useId()
  const heading = useRef<HTMLHeadingElement>(null)
  const list = useRef<HTMLOListElement>(null)
  /** Text typed into a note and not yet saved, by note. */
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [hovered, setHovered] = useState<string | null>(null)
  const [focused, setFocused] = useState<string | null>(null)
  /** A note being removed, and the row whose field takes the focus once it has left the list. */
  const refocus = useRef<{ id: string; index: number } | null>(null)
  const active = hovered ?? focused

  useEffect(() => {
    onActive(active)
    return () => onActive(null)
  }, [active, onActive])
  useEffect(() => {
    const removed = refocus.current
    if (!removed || notes.some((note) => note.id === removed.id)) return
    refocus.current = null
    const fields = list.current?.querySelectorAll("textarea") ?? []
    if (!moveKeyboardTo(fields[Math.min(removed.index, fields.length - 1)])) heading.current?.focus()
  }, [notes])

  const forget = (id: string, draft: string) =>
    setDrafts((current) => {
      if (current[id] !== draft) return current
      const { [id]: _saved, ...rest } = current
      return rest
    })

  const leave = (note: ListedNote<Target>) => {
    const draft = drafts[note.id]
    if (draft === undefined) return
    if (draft === (note.text ?? "")) return forget(note.id, draft)
    void save(note.id, draft).then((saved) => saved && forget(note.id, draft))
  }

  const removeAt = (index: number, id: string) => {
    refocus.current = { id, index }
    setHovered(null)
    setFocused(null)
    void remove(id).then((removed) => {
      if (!removed && refocus.current?.id === id) refocus.current = null
    })
  }

  return (
    <section aria-labelledby={`${ids}-heading`} className="max-h-56 shrink-0 overflow-y-auto border-t">
      <h3 ref={heading} id={`${ids}-heading`} tabIndex={-1} className="px-3 pt-2 text-xs font-medium text-muted-foreground outline-none">
        {NOTES}
      </h3>
      {notes.length ? (
        <ol ref={list} className="flex flex-col gap-1 p-1">
          {notes.map((note, index) => {
            const number = index + 1
            const summary = `${ids}-${note.id}`
            return (
              <li
                key={note.id}
                data-active={active === note.id || undefined}
                className="flex items-start gap-2 rounded-md p-1.5 data-active:bg-muted"
                onPointerEnter={() => setHovered(note.id)}
                onPointerLeave={() => setHovered(null)}
                onFocus={() => setFocused(note.id)}
                onBlur={(event) => {
                  if (!event.currentTarget.contains(event.relatedTarget)) setFocused(null)
                }}
              >
                <span aria-hidden className="mt-1 flex size-6 shrink-0 items-center justify-center rounded-full bg-muted text-xs tabular-nums">
                  {number}
                </span>
                <div className="flex min-w-0 flex-1 flex-col gap-1">
                  <div className="flex min-w-0 items-center gap-1">
                    <p id={summary} className="min-w-0 truncate text-xs text-muted-foreground">
                      {summarize(note.target)}
                    </p>
                    {go && (
                      <Button variant="ghost" size="xs" aria-label={goNoteLabel(go.label, number)} onClick={() => go.run(note)}>
                        {go.label}
                      </Button>
                    )}
                  </div>
                  <Textarea
                    aria-label={noteLabel(number)}
                    aria-describedby={summary}
                    className="min-h-9 py-1.5"
                    rows={1}
                    maxLength={MAX_NOTE_CHARS}
                    placeholder={readOnly ? undefined : NOTE_PLACEHOLDER}
                    readOnly={readOnly}
                    value={drafts[note.id] ?? note.text ?? ""}
                    onChange={(event) => {
                      const text = event.target.value
                      setDrafts((current) => ({ ...current, [note.id]: text }))
                    }}
                    onBlur={() => leave(note)}
                  />
                </div>
                {!readOnly && (
                  <Button
                    variant="ghost"
                    size="icon"
                    aria-label={deleteNoteLabel(number)}
                    title={deleteNoteLabel(number)}
                    onClick={() => removeAt(index, note.id)}
                  >
                    <Trash2Icon />
                  </Button>
                )}
              </li>
            )
          })}
        </ol>
      ) : (
        <p className="px-3 pb-2 text-xs text-muted-foreground">{NO_NOTES}</p>
      )}
    </section>
  )
}
