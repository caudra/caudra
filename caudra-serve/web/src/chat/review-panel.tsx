import { memo, useCallback, useId, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react"
import { ArrowDownToLineIcon, MessageSquarePlusIcon, MessageSquareTextIcon, PencilIcon, Trash2Icon } from "lucide-react"

import { NO_REVIEW_NOTES, REVIEW_PASSAGES, REVIEW_DISPLAY_NAMES, SEND_REVIEW, noteCount, sourceLines, trimReviewText, type ReviewNote, type ReviewSource } from "@/chat/review"
import { Button } from "#web/components/ui/button"
import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "#web/components/ui/dialog"
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "#web/components/ui/sheet"
import { Textarea } from "#web/components/ui/textarea"
import { useCoarsePointer, usePhoneLayout } from "#web/hooks/use-mobile"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { randomId } from "@/lib/random-id"
import { useApp } from "@/store"
import "#web/chat/review.css"

const SELECTION_HINT = "Drag or use Shift + arrows to select lines. Press Enter to add a note."
const TOUCH_HINT = "Tap a line, then use Extend selection to include more lines."
const LOADED_OUTPUT = "Only output loaded in this row is available here."
const NO_SOURCE = "No text is loaded for this passage."
const NO_SOURCES: ReviewSource[] = []

function rangeLabel(first: number, last: number) {
  return first === last ? `Line ${first + 1}` : `Lines ${first + 1}–${last + 1}`
}

const ReviewLine = memo(function ReviewLine({ id, index, text, selected, cursor, marked, disabled, point, edit }: {
  id: string; index: number; text: string; selected: boolean; cursor: boolean; marked: readonly ReviewNote[]; disabled: boolean
  point: (index: number, phase: "start" | "move" | "end", event: PointerEvent<HTMLDivElement>) => void
  edit: (note: ReviewNote) => void
}) {
  return <div id={id} role="option" aria-selected={selected} aria-disabled={disabled} tabIndex={-1}
    aria-label={`Line ${index + 1}: ${text || "blank"}${marked.length ? ". Has a note." : ""}`}
    className="review-line" data-line={index} data-selected={selected} data-cursor={cursor}
    onPointerDown={(event) => !disabled && point(index, "start", event)}
    onPointerEnter={(event) => !disabled && point(index, "move", event)}
    onPointerUp={(event) => !disabled && point(index, "end", event)}>
    <span className="review-line-text"><span aria-hidden className="review-number">{index + 1}</span><span>{text || " "}</span></span>
    {marked.map((note) => <span key={note.id} aria-hidden className="review-mark" data-testid="review-mark" onPointerDown={(event) => event.stopPropagation()} onPointerUp={(event) => event.stopPropagation()} onClick={() => !disabled && edit(note)}><MessageSquareTextIcon /></span>)}
  </div>
})

export function PendingReview({ sessionId }: { sessionId: string }) {
  const count = useApp((state) => state.reviewNotes[sessionId]?.length ?? 0)
  const [open, setOpen] = useState(false)
  return <>
    {count > 0 && <Button type="button" variant="ghost" size="sm" className="m-2 min-h-11 md:min-h-8" onClick={() => setOpen(true)} data-testid="pending-review"><MessageSquareTextIcon />{noteCount(count, true)}</Button>}
    {open && <ReviewPanel sessionId={sessionId} close={() => setOpen(false)} />}
  </>
}

export function ReviewPanel({ sessionId, sources = NO_SOURCES, close }: { sessionId: string; sources?: ReviewSource[]; close: () => void }) {
  const notes = useApp((state) => state.reviewNotes[sessionId] ?? NO_REVIEW_NOTES)
  const saveNote = useApp((state) => state.saveReviewNote)
  const deleteNote = useApp((state) => state.deleteReviewNote)
  const discard = useApp((state) => state.discardReview)
  const compose = useApp((state) => state.composeReview)
  const phone = usePhoneLayout()
  const touch = useCoarsePointer()
  const returnFocus = useFocusReturn(true)
  const [source, setSource] = useState(sources[0] ?? null)
  const [anchor, setAnchor] = useState(0)
  const [cursor, setCursor] = useState(0)
  const [editing, setEditing] = useState<ReviewNote | null>(null)
  const [comment, setComment] = useState("")
  const [extending, setExtending] = useState(false)
  const lines = useMemo(() => sourceLines(source?.text ?? ""), [source?.text])
  const first = Math.min(anchor, cursor)
  const last = Math.max(anchor, cursor)
  const markers = useMemo(() => {
    const map = new Map<number, ReviewNote[]>()
    for (const note of notes) {
      if (note.source.key !== source?.key) continue
      for (let line = note.range[0]; line <= Math.min(note.range[1], lines.length - 1); line++) {
        const marked = map.get(line) ?? []
        marked.push(note)
        map.set(line, marked)
      }
    }
    return map
  }, [notes, source?.key, lines.length])
  const selection = useRef<HTMLDivElement>(null)
  const dragging = useRef(false)
  const noteId = useId()
  const lineId = useId()
  const Title = phone ? SheetTitle : DialogTitle
  const Description = phone ? SheetDescription : DialogDescription

  const cancel = () => {
    setEditing(null)
    if (!sources.length && !notes.length) close()
    else selection.current?.focus()
  }
  const edit = useCallback((note: ReviewNote) => {
    setExtending(false)
    setSource(note.source)
    setAnchor(note.range[0])
    setCursor(note.range[1])
    setComment(note.comment)
    setEditing(note)
  }, [])
  const add = () => {
    if (source && lines.length) edit({ id: randomId(), source, label: source.label, range: [first, last], quote: lines.slice(first, last + 1).join("\n"), comment: "" })
  }
  const save = () => {
    if (!editing || !trimReviewText(comment)) return
    saveNote(sessionId, { ...editing, comment: trimReviewText(comment) })
    cancel()
  }
  const send = () => { if (!editing && compose(sessionId)) close() }
  const move = useCallback((next: number, extend: boolean) => {
    setCursor(next)
    if (!extend) setAnchor(next)
    selection.current?.querySelector(`[data-line="${next}"]`)?.scrollIntoView?.({ block: "nearest" })
  }, [])
  const point = useCallback((index: number, phase: "start" | "move" | "end", event: PointerEvent<HTMLDivElement>) => {
    if (phase === "start" && event.button === 0 && event.pointerType !== "touch") {
      event.preventDefault()
      selection.current?.focus()
      dragging.current = true
      move(index, event.shiftKey || extending)
    } else if (phase === "move" && dragging.current && event.buttons === 1) setCursor(index)
    else if (phase === "end" && event.pointerType === "touch") move(index, event.shiftKey || extending)
  }, [extending, move])
  const selectKey = (event: KeyboardEvent) => {
    if (editing || event.target !== event.currentTarget) return
    const mod = event.ctrlKey || event.metaKey
    if (mod && event.key.toLowerCase() === "a") { event.preventDefault(); setAnchor(0); setCursor(Math.max(0, lines.length - 1)); return }
    if (event.key === "Enter") { event.preventDefault(); add(); return }
    if (event.key.toLowerCase() === "e" && markers.get(cursor)?.[0]) { event.preventDefault(); edit(markers.get(cursor)![0]); return }
    const direction = { ArrowUp: -1, ArrowLeft: -1, ArrowDown: 1, ArrowRight: 1 }[event.key]
    const next = event.key === "Home" ? 0 : event.key === "End" ? lines.length - 1 : direction === undefined ? null : Math.max(0, Math.min(lines.length - 1, cursor + direction))
    if (next !== null) { event.preventDefault(); move(next, event.shiftKey) }
  }
  const content = <>
    <header className="space-y-1 pr-9"><Title>{REVIEW_PASSAGES}</Title>
      <Description>{editing ? "Comment on the selected passage." : !source ? "Select a note to edit it." : touch ? TOUCH_HINT : SELECTION_HINT}</Description>
    </header>
    <div className="review-scroll" data-split={!!source && (!!editing || notes.length > 0)} data-editing={!!editing}>
      {source && <section className="review-reader">
        <div className="review-toolbar">
          {sources.length > 1 ? <div className="review-switch" role="group" aria-label="Review source">
            {sources.map(entry => <Button key={entry.key} size="sm" variant="ghost" disabled={!!editing} aria-pressed={entry.key === source.key} onClick={() => {
              setSource(entry); setAnchor(0); setCursor(0); setExtending(false)
              if (selection.current) selection.current.scrollTop = 0
            }}>{REVIEW_DISPLAY_NAMES[entry.label]}</Button>)}
          </div> : <strong>{REVIEW_DISPLAY_NAMES[source.label]}</strong>}
          {lines.length > 0 && <span className="text-xs text-muted-foreground tabular-nums" aria-live="polite">{rangeLabel(first, last)}</span>}
        </div>
        {source.limited && <p className="text-xs text-muted-foreground">{LOADED_OUTPUT}</p>}
        {!lines.length && <p>{NO_SOURCE}</p>}
        <div ref={selection} className="review-source" role="listbox" aria-multiselectable aria-activedescendant={lines.length ? `${lineId}-${cursor}` : undefined} aria-label="Source lines" tabIndex={0} onKeyDown={selectKey}
          onPointerUp={() => { dragging.current = false }} onPointerCancel={() => { dragging.current = false }}>
          {lines.map((line, index) => <ReviewLine key={index} id={`${lineId}-${index}`} index={index} text={line} selected={index >= first && index <= last} cursor={cursor === index} marked={markers.get(index) ?? NO_REVIEW_NOTES} disabled={!!editing} point={point} edit={edit} />)}
        </div>
        {!editing && <div className="review-buttons">
          {touch && <Button variant={extending ? "secondary" : "ghost"} aria-pressed={extending} onClick={() => setExtending(!extending)}>Extend selection</Button>}
          <Button variant={notes.length ? "outline" : "default"} disabled={!lines.length} onClick={add}><MessageSquarePlusIcon />Add note</Button>
        </div>}
      </section>}
      {editing ? <div className="review-editor">
          <div className="review-toolbar"><label className="font-medium" htmlFor={noteId}>Note</label>
            <span className="text-muted-foreground text-xs">{REVIEW_DISPLAY_NAMES[editing.label]} · {rangeLabel(first, last)}</span>
          </div>
          <blockquote>{editing.quote}</blockquote>
          <Textarea id={noteId} autoFocus placeholder="What should change?" value={comment} onChange={(event) => setComment(event.target.value)} onKeyDown={(event) => {
            if ((event.ctrlKey || event.metaKey) && event.key === "Enter") { event.preventDefault(); save() }
          }} />
          <div className="review-buttons">
            {notes.some(note => note.id === editing.id) && <Button className="mr-auto" aria-label="Delete note" title="Delete note" variant="ghost" size="icon" onClick={() => {
              deleteNote(sessionId, editing.id)
              if (notes.length === 1 && !sources.length) close()
              else cancel()
            }}><Trash2Icon /></Button>}
            <Button variant="ghost" onClick={cancel}>Cancel</Button>
            <Button disabled={!trimReviewText(comment)} onClick={save}>Save</Button>
          </div>
        </div> : notes.length > 0 && <section aria-label="Pending notes" className="review-pending">
          <h3 className="font-medium">{noteCount(notes.length, true)}</h3>
          {notes.map(note => <button type="button" key={note.id} onClick={() => edit(note)} className="review-note">
            <span className="review-toolbar text-xs text-muted-foreground">{REVIEW_DISPLAY_NAMES[note.label]} · {rangeLabel(note.range[0], note.range[1])}<PencilIcon className="size-3.5" /></span>
            <blockquote>{note.quote}</blockquote><span>{note.comment}</span>
          </button>)}
        </section>}
    </div>
    {!editing && notes.length > 0 && <footer className="review-toolbar">
      <ConfirmAction title="Discard all notes?" detail="This removes all pending notes from this session. You cannot undo it." confirm="Discard notes" onConfirm={() => { discard(sessionId); close() }}>
        <Button variant="ghost" className="text-muted-foreground">Discard notes</Button>
      </ConfirmAction>
      <span className="ml-auto text-xs text-muted-foreground max-lg:hidden">Adds a draft without sending.</span>
      <Button onClick={send}><ArrowDownToLineIcon />{SEND_REVIEW}</Button>
    </footer>}
  </>
  const props = {
    className: `review-panel ${source && (notes.length || editing) ? "review-wide" : ""}`,
    onCloseAutoFocus: returnFocus,
    onEscapeKeyDown: (event: Event) => { if (editing) { event.preventDefault(); cancel() } },
    onKeyDown: (event: KeyboardEvent<HTMLDivElement>) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") { event.preventDefault(); event.stopPropagation(); send() }
    },
  }
  return phone
    ? <Sheet open onOpenChange={(open) => !open && close()}><SheetContent side="bottom" {...props}>{content}</SheetContent></Sheet>
    : <Dialog open onOpenChange={(open) => !open && close()}><DialogContent {...props}>{content}</DialogContent></Dialog>
}
