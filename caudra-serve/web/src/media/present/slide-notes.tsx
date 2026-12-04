import { Component, useEffect, useRef, useState, type ReactNode } from "react"
import { AArrowDownIcon, AArrowUpIcon, PencilIcon } from "lucide-react"
import { toast } from "sonner"

import { Markdown } from "#web/chat/markdown"
import { Textarea } from "#web/components/ui/textarea"
import type { Slide } from "@/drawing/slides"
import { mediaError } from "../client"
import { CANCEL_NOTES, EDIT_NOTES, LARGER_NOTES, NO_NOTES, NOTES, NOTES_TOO_LONG_TO_SHOW, NOTES_MOVED, NOTES_NOT_SAVED, notesTooLong, SAVE_MY_NOTES, SAVE_NOTES, SAVING_NOTES, SMALLER_NOTES, stepMarker, USE_THEIR_NOTES } from "../drawing-words"
import { MAX_NOTES_BYTES, NOTES_FONT_KEY, notesFit, notesFontStep, noteSegments, NotesMoved, segmentState, storedNotesFont, type SegmentState } from "./notes"
import { reducedMotion } from "./transition"

const ACTION = "media-action text-white"
const SEGMENT_STYLE: Record<SegmentState, string> = {
  past: "opacity-50",
  current: "rounded bg-white/10 ring-1 ring-white/40",
  future: "",
}

/** Writes `notes` as the notes of the frame `frame`, unless they changed from `base` since. */
export type SaveNotes = (frame: string, notes: string, base: string) => Promise<void>

/** Notes being edited: the text, the notes it started from, whether it saves, and the notes the frame
 * holds now when they changed since it started, null while they did not. */
interface Draft {
  text: string
  base: string
  saving: boolean
  theirs: string | null
}

export type NoteDrafts = ReturnType<typeof useNoteDrafts>

/** The notes being edited, kept for each frame while Present runs, so moving the talk never loses
 * them, and saved through `save`. */
export function useNoteDrafts(save: SaveNotes | undefined) {
  const [drafts, setDrafts] = useState<ReadonlyMap<string, Draft>>(() => new Map())
  const change = (frame: string, next: (draft: Draft) => Draft | null) =>
    setDrafts((current) => {
      const was = current.get(frame)
      if (was === undefined) return current
      const now = next(was)
      const changed = new Map(current)
      if (now === null) changed.delete(frame)
      else changed.set(frame, now)
      return changed
    })
  const store = (frame: string, text: string, base: string) => {
    if (!save) return
    change(frame, (draft) => ({ ...draft, saving: true, theirs: null }))
    save(frame, text, base).then(
      () => change(frame, () => null),
      (error: unknown) => {
        if (error instanceof NotesMoved) return change(frame, (draft) => ({ ...draft, saving: false, theirs: error.notes }))
        toast.error(NOTES_NOT_SAVED, { description: mediaError(error) })
        change(frame, (draft) => ({ ...draft, saving: false }))
      }
    )
  }
  return {
    editable: save !== undefined,
    /** Whether any draft holds notes it has not saved. */
    unsaved: [...drafts.values()].some(({ text, base }) => text !== base),
    of: (frame: string) => drafts.get(frame) ?? null,
    start: (frame: string, notes: string) => setDrafts((current) => new Map(current).set(frame, { text: notes, base: notes, saving: false, theirs: null })),
    edit: (frame: string, text: string) => change(frame, (draft) => ({ ...draft, text })),
    drop: (frame: string) => change(frame, () => null),
    save: (frame: string, draft: Draft) => store(frame, draft.text, draft.base),
    /** Saves the draft over the notes someone else wrote since it started. */
    overwrite: (frame: string, draft: Draft) => draft.theirs !== null && store(frame, draft.text, draft.theirs),
  }
}

/** The notes of `slide`, a part for each step, which marks the part for the step shown and jumps to
 * a part's step on a double click or its chip. Where `drafts` edit, an Edit button turns them into
 * text to change, which Escape leaves as they were. When the notes changed since the edit started,
 * saving waits for the presenter to take the new notes or save over them. */
export function SlideNotes({ slide, step, steps, jump, drafts }: { slide: Slide; step: number; steps: number; jump: (step: number) => void; drafts: NoteDrafts }) {
  const notes = slide.notes ?? ""
  const { segments, cut } = noteSegments(notes)
  const shown = Math.min(step, segments.length - 1)
  const draft = drafts.of(slide.id)
  const [size, setSize] = useState(() => storedNotesFont(localStorage))
  const current = useRef<HTMLDivElement>(null)
  useEffect(() => {
    current.current?.scrollIntoView({ block: "nearest", behavior: reducedMotion() ? "auto" : "smooth" })
  }, [shown, draft === null])

  const resize = (by: 1 | -1) => {
    const next = notesFontStep(size, by)
    setSize(next)
    try {
      localStorage.setItem(NOTES_FONT_KEY, String(next))
    } catch {
      // Private browsing and full storage only lose the size the next Present starts at.
    }
  }
  const fits = draft === null || notesFit(draft.text)
  const saving = draft?.saving ?? false

  return (
    <section aria-label={NOTES} className="flex min-h-0 flex-[2] flex-col gap-1 md:max-w-[40%]" data-testid="slide-notes">
      <div className="flex shrink-0 items-center gap-1">
        <span className="flex-1 text-xs opacity-70">{NOTES}</span>
        <button type="button" className={ACTION} onClick={() => resize(-1)} aria-label={SMALLER_NOTES} title={SMALLER_NOTES}>
          <AArrowDownIcon className="size-4" />
        </button>
        <button type="button" className={ACTION} onClick={() => resize(1)} aria-label={LARGER_NOTES} title={LARGER_NOTES}>
          <AArrowUpIcon className="size-4" />
        </button>
        {drafts.editable && draft === null && (
          <button type="button" className={ACTION} disabled={!notesFit(notes)} onClick={() => drafts.start(slide.id, notes)}>
            <PencilIcon className="size-4" />
            {EDIT_NOTES}
          </button>
        )}
        {draft !== null && (
          <>
            <button type="button" className={ACTION} disabled={saving} onClick={() => drafts.drop(slide.id)}>
              {CANCEL_NOTES}
            </button>
            {draft.theirs === null && (
              <button type="button" className={ACTION} disabled={saving || !fits} onClick={() => drafts.save(slide.id, draft)}>
                {saving ? SAVING_NOTES : SAVE_NOTES}
              </button>
            )}
          </>
        )}
      </div>
      {!fits && (
        <p className="text-xs text-red-400" role="alert">
          {notesTooLong(MAX_NOTES_BYTES)}
        </p>
      )}
      {draft?.theirs != null && (
        <div className="flex shrink-0 flex-wrap items-center gap-1 text-xs" role="alert" data-testid="notes-moved">
          <span className="flex-1">{NOTES_MOVED}</span>
          <button type="button" className={ACTION} onClick={() => drafts.drop(slide.id)}>
            {USE_THEIR_NOTES}
          </button>
          <button type="button" className={ACTION} disabled={!fits} onClick={() => drafts.overwrite(slide.id, draft)}>
            {SAVE_MY_NOTES}
          </button>
        </div>
      )}
      {draft !== null ? (
        <Textarea
          aria-label={NOTES}
          className="min-h-0 flex-1 resize-none border-white/30 p-2 font-mono select-text field-sizing-fixed dark:bg-transparent"
          style={{ fontSize: size }}
          value={draft.text}
          autoFocus
          readOnly={saving}
          onChange={(event) => drafts.edit(slide.id, event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Escape" || saving) return
            event.preventDefault()
            drafts.drop(slide.id)
          }}
        />
      ) : (
        <div className="min-h-0 flex-1 overflow-y-auto pr-1 select-text" style={{ fontSize: size }}>
          {notes.trim() === "" ? (
            <p className="opacity-70">{NO_NOTES}</p>
          ) : (
            segments.map((text, index) => (
              <div
                key={index}
                ref={index === shown ? current : undefined}
                className={`p-1 motion-safe:transition-opacity ${SEGMENT_STYLE[segmentState(index, shown)]}`}
                data-testid="notes-segment"
                data-state={segmentState(index, shown)}
                onDoubleClick={() => jump(Math.min(index, steps))}
              >
                {index > 0 && (
                  <button type="button" className="rounded-full border border-white/40 px-2 text-xs" onClick={() => jump(Math.min(index, steps))}>
                    {stepMarker(index)}
                  </button>
                )}
                {text.trim() !== "" && (
                  <PlainOnFailure text={text}>
                    <Markdown text={text} />
                  </PlainOnFailure>
                )}
              </div>
            ))
          )}
          {cut && (
            <p className="p-1 text-xs opacity-70" role="status">
              {NOTES_TOO_LONG_TO_SHOW}
            </p>
          )}
        </div>
      )}
    </section>
  )
}

/** Shows `text` as it is when the Markdown of it fails to render. */
class PlainOnFailure extends Component<{ text: string; children: ReactNode }, { failed: boolean }> {
  state = { failed: false }

  static getDerivedStateFromError() {
    return { failed: true }
  }

  render() {
    return this.state.failed ? <p className="whitespace-pre-wrap">{this.props.text}</p> : this.props.children
  }
}
