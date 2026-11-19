import type { Draft } from "@/composer/draft"
import { chipRanges, foldPaste, replacePaste, shouldFold, type TextRange } from "@/composer/pastes"

const LOW_SURROGATE_MIN = 0xdc00
const LOW_SURROGATE_MAX = 0xdfff

/** One edit of a text: the range of the old text it replaced and what it put there. */
export interface Insertion extends TextRange {
  text: string
}

/** The edit that turns `before` into `after`. Read at `selection` when `after`
 * keeps the text on both sides of it, else from the longest common prefix and
 * suffix, never splitting a surrogate pair. */
export function insertion(before: string, after: string, selection?: TextRange): Insertion {
  if (selection && selection.start <= selection.end && selection.end <= before.length) {
    const head = before.slice(0, selection.start)
    const tail = before.slice(selection.end)
    if (after.length >= head.length + tail.length && after.startsWith(head) && after.endsWith(tail)) {
      return { ...selection, text: after.slice(head.length, after.length - tail.length) }
    }
  }
  const shorter = Math.min(before.length, after.length)
  let start = 0
  while (start < shorter && before[start] === after[start]) start++
  while (start > 0 && isLowSurrogate(after, start)) start--
  let kept = 0
  while (kept < shorter - start && before[before.length - 1 - kept] === after[after.length - 1 - kept]) kept++
  while (kept > 0 && isLowSurrogate(after, after.length - kept)) kept--
  return { start, end: before.length - kept, text: after.slice(start, after.length - kept) }
}

/** The draft whose text became `text` with what the edit inserted folded into
 * a chip, and the caret after its label. Null when the insertion is not a
 * paste: typing never inserts enough at once to fold. React Native's
 * TextInput has no paste event, so a paste is told from its size. */
export function foldedChange(draft: Draft, text: string, selection?: TextRange): { draft: Draft; caret: number } | null {
  const edit = insertion(draft.text, text, selection)
  if (!shouldFold(edit.text)) return null
  const { pastes, label } = foldPaste(draft, edit.text)
  const caret = edit.start + label.length
  return { draft: { ...draft, pastes, text: text.slice(0, edit.start) + label + text.slice(edit.start + edit.text.length) }, caret }
}

/** The draft whose text became `text` by a deletion that cut into a chip,
 * with every chip it touched deleted whole, and the caret where the deletion
 * starts. Null when the change inserted text or touched no chip. */
export function chipDeletion(draft: Draft, text: string, selection?: TextRange): { draft: Draft; caret: number } | null {
  const edit = insertion(draft.text, text, selection)
  if (edit.text !== "" || edit.start === edit.end) return null
  const touched = chipRanges(draft).filter((chip) => chip.start < edit.end && edit.start < chip.end)
  if (touched.length === 0) return null
  const deleted = { start: Math.min(edit.start, touched[0]!.start), end: Math.max(edit.end, touched.at(-1)!.end) }
  return { draft: { ...draft, text: splice(draft.text, deleted, "") }, caret: deleted.start }
}

/** `draft` with chip `id` replaced by `text`, or null when it holds no such chip. */
export function replaceChip(draft: Draft, id: number, text: string): Draft | null {
  const chip = chipRanges(draft).find((range) => range.id === id)
  return chip ? { ...draft, text: splice(draft.text, chip, text) } : null
}

/** `draft` with chip `id` holding `text`, under a new label, or null when it holds no such chip. */
export function savePaste(draft: Draft, id: number, text: string): Draft | null {
  const replaced = replacePaste(draft, id, text)
  return replaced && { ...draft, pastes: replaced.pastes, text: splice(draft.text, replaced.range, replaced.label) }
}

/** How many lines `text` holds, as its chip shows them: "12 lines". */
export function linesLabel(text: string): string {
  const lines = Math.max(1, text.split("\n").length)
  return `${lines} ${lines === 1 ? "line" : "lines"}`
}

function splice(text: string, { start, end }: TextRange, replacement: string): string {
  return text.slice(0, start) + replacement + text.slice(end)
}

function isLowSurrogate(text: string, index: number): boolean {
  const code = text.charCodeAt(index)
  return code >= LOW_SURROGATE_MIN && code <= LOW_SURROGATE_MAX
}
