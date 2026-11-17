import { ASSISTANT_LABEL, noteCount, REVIEW_DISPLAY_NAMES, type CompiledNote } from "@/chat/review"
import "@/chat/review.css"

export function ReviewCard({ notes }: { notes: CompiledNote[] }) {
  return <section className="review-card" aria-label="Review" data-testid="review-card">
    <strong>Review · {noteCount(notes.length)}</strong>
    {notes.map((note, index) => <div className="review-note" key={index}>
      {note.label !== ASSISTANT_LABEL && <span className="text-xs text-muted-foreground">{REVIEW_DISPLAY_NAMES[note.label]}</span>}
      <blockquote>{note.quote}</blockquote><span>{note.comment}</span>
    </div>)}
  </section>
}
