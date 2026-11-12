import type { AbandonReason } from "@/acp/structured"
import { isOpen } from "@/chat/calls"
import { EARLY_NOTE, leftBehind, PROVENANCE_LABELS, type Marked } from "@/chat/tools/model"
import type { Provenance } from "@/chat/types"

export const ADOPTED_NOTE = `${EARLY_NOTE} The finished response kept this run instead of starting the call again.`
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
/** Marks the header already says aloud: the chip names an early call, the state an abandoned one. */
const SAID_IN_HEADER: ReadonlySet<Provenance> = new Set(["early", "abandoned"])

/** What the row's detail says of how the call came to run, once it has
 * ended: a mark, and why in plain words. While it runs, its header says it. */
export function provenanceNote(marked: Marked): { mark: string; lines: string[] } | null {
  const { execution, provenance, revised } = marked
  if (isOpen(execution)) return null
  if (provenance === "early") return { mark: PROVENANCE_LABELS.early, lines: [EARLY_NOTE] }
  if (provenance === "adopted") return { mark: PROVENANCE_LABELS.adopted, lines: revised ? [ADOPTED_NOTE, REVISED_NOTE] : [ADOPTED_NOTE] }
  if (provenance !== "abandoned") return null
  const left = leftBehind(marked)
  if (left === undefined) return { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.other] }
  const effects = left.finished === null ? ABANDONED_EFFECTS.ended : left.finished ? ABANDONED_EFFECTS.finished : ABANDONED_EFFECTS.stopped
  return { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS[left.reason], effects] }
}

/** The quiet note under an ended call's detail that says it started early,
 * was adopted, left behind, or revised. */
export function ProvenanceNote({ call }: { call: Marked }) {
  const note = provenanceNote(call)
  if (note === null) return null
  return (
    <div className="tool-provenance" data-testid="tool-provenance" data-provenance={call.provenance} data-revised={call.revised || undefined}>
      <span className="tool-provenance-mark" aria-hidden={(call.provenance !== undefined && SAID_IN_HEADER.has(call.provenance)) || undefined}>
        {note.mark}
      </span>
      {note.lines.map((line) => (
        <p key={line}>{line}</p>
      ))}
    </div>
  )
}
