import type { AbandonReason } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { leftBehind, PROVENANCE_LABELS, type Marked } from "@/chat/tools/model"

export const REVISED_NOTE =
  "It ran with the arguments it started with. The finished response changed them. The changed call did not run, and the result sent to the model says so."
const UNUSED = "No response went on to use this call."
export const ABANDON_REASONS: Record<AbandonReason, string> = {
  stream_reset: "The response was cut off and started over, which left this call behind.",
  not_claimed: UNUSED,
  turn_ended: "The turn ended before its response was complete, which left this call behind.",
  other: UNUSED,
}
export const ABANDONED_EFFECTS = {
  finished: "It finished before it was abandoned, so whatever it changed stays changed.",
  stopped: "It was stopped before it finished. Whatever it changed before then stays changed.",
  ended: "Whatever it changed stays changed.",
}
/** What the row's detail says of how the call came to run, once it has
 * ended, where that changes what the row means: a mark, and why in plain
 * words. An early start alone, adopted or not, is left to the row's ⋮. */
export function provenanceNote(marked: Marked): { mark: string; lines: string[] } | null {
  const { execution, provenance, revised } = marked
  if (isOpen(execution)) return null
  if (provenance === "adopted" && revised) return { mark: PROVENANCE_LABELS.adopted, lines: [REVISED_NOTE] }
  if (provenance !== "abandoned") return null
  const left = leftBehind(marked)
  if (left === undefined) return { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.other] }
  const effects = left.finished === null ? ABANDONED_EFFECTS.ended : left.finished ? ABANDONED_EFFECTS.finished : ABANDONED_EFFECTS.stopped
  return { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS[left.reason], effects] }
}

/** The quiet note under an ended call's detail that says it was left behind,
 * or ran with arguments the response then changed. The state slot already
 * says aloud that a call was abandoned. */
export function ProvenanceNote({ call }: { call: Marked }) {
  const note = provenanceNote(call)
  if (note === null) return null
  return (
    <div className="tool-provenance" data-testid="tool-provenance" data-provenance={call.provenance} data-revised={call.revised || undefined}>
      <span className="tool-provenance-mark" aria-hidden={call.provenance === "abandoned" || undefined}>
        {note.mark}
      </span>
      {note.lines.map((line) => (
        <p key={line}>{line}</p>
      ))}
    </div>
  )
}
