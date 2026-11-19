import type { Draft } from "@/composer/draft"
import { chipRanges, foldPaste, type ChipRange, type TextRange } from "@/composer/pastes"

const LOW_SURROGATE_MIN = 0xdc00
const LOW_SURROGATE_MAX = 0xdfff
const FOLD_MIN_LINES = 3
const PREVIEW_MAX_UNITS = 80
const LINE_BREAK = /\r\n?|\n/

/** One edit of a text: the range of the old text it replaced and what it put there. */
export interface Insertion extends TextRange {
  text: string
}

export interface Change {
  draft: Draft
  caret: number | null
  lost: string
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

/** What one change of the composer's text makes of `draft`. An insertion of
 * three lines or more folds into a chip, a deletion that cuts into a chip deletes it
 * whole, and `caret` says where the caret goes when either happened. `lost`
 * is what the change removed; pass it to the next change, which never folds
 * an insertion of exactly that text, since that is an undo. React Native's
 * TextInput has no paste event, so a paste is told from its lines: typing,
 * dictation and IME commits insert no line breaks of their own. */
export function textChange(draft: Draft, text: string, selection: TextRange | undefined, lost: string): Change {
  const edit = insertion(draft.text, text, selection)
  const diff = selection ? insertion(draft.text, text) : edit
  const removed = draft.text.slice(diff.start, diff.end)
  if (pasted(edit.text) && diff.text !== lost) {
    const { pastes, label } = foldPaste(draft, edit.text)
    return { draft: { ...draft, pastes, text: splice(text, { start: edit.start, end: edit.start + edit.text.length }, label) }, caret: edit.start + label.length, lost: removed }
  }
  const touched = edit.text === "" && edit.start < edit.end ? chipRanges(draft).filter((chip) => chip.start < edit.end && edit.start < chip.end) : []
  if (touched.length > 0) {
    const deleted = { start: Math.min(edit.start, touched[0]!.start), end: Math.max(edit.end, touched.at(-1)!.end) }
    return { draft: { ...draft, text: splice(draft.text, deleted, "") }, caret: deleted.start, lost: draft.text.slice(deleted.start, deleted.end) }
  }
  return { draft: { ...draft, text }, caret: null, lost: removed }
}

/** Whether `draft` still shows `chip`: a chip with its id at its range. */
export function holdsChip(draft: Draft, chip: ChipRange): boolean {
  return chipRanges(draft).some(({ start, end, id }) => id === chip.id && start === chip.start && end === chip.end)
}

/** `draft` with `chip` replaced by `text`, or null when it no longer holds that chip. */
export function replaceChip(draft: Draft, chip: ChipRange, text: string): Draft | null {
  return holdsChip(draft, chip) ? { ...draft, text: splice(draft.text, chip, text) } : null
}

/** `draft` with `chip` holding `text` under a new label, the old paste kept
 * for undo, or null when it no longer holds that chip. */
export function savePaste(draft: Draft, chip: ChipRange, text: string): Draft | null {
  if (!holdsChip(draft, chip)) return null
  const { pastes, label } = foldPaste(draft, text)
  return { ...draft, pastes, text: splice(draft.text, chip, label) }
}

/** The first line of `text` that is not blank, trimmed and cut short, for a chip to show. */
export function previewLine(text: string): string {
  const line = text.split("\n").find((candidate) => candidate.trim() !== "")?.trim() ?? ""
  if (line.length <= PREVIEW_MAX_UNITS) return line
  return line.slice(0, isLowSurrogate(line, PREVIEW_MAX_UNITS) ? PREVIEW_MAX_UNITS - 1 : PREVIEW_MAX_UNITS)
}

/** How many lines `text` holds, as its chip shows them: "12 lines". */
export function linesLabel(text: string): string {
  const lines = Math.max(1, text.split("\n").length)
  return `${lines} ${lines === 1 ? "line" : "lines"}`
}

function pasted(text: string): boolean {
  return text.trim() !== "" && text.split(LINE_BREAK).length >= FOLD_MIN_LINES
}

function splice(text: string, { start, end }: TextRange, replacement: string): string {
  return text.slice(0, start) + replacement + text.slice(end)
}

function isLowSurrogate(text: string, index: number): boolean {
  const code = text.charCodeAt(index)
  return code >= LOW_SURROGATE_MIN && code <= LOW_SURROGATE_MAX
}
