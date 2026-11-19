import type { Draft } from "@/composer/draft"

const FOLD_MIN_UNITS = 150
const FOLD_MIN_LINES = 3
const LABEL = /\[Pasted (\d+) lines? #(\d+)\]/g
const HIGH_SURROGATE = /[\uD800-\uDBFF]/
const LOW_SURROGATE = /[\uDC00-\uDFFF]/
export const EDIT_PASTE_TITLE = "Edit pasted text"

export interface Paste {
  id: number
  text: string
}
export interface TextRange {
  start: number
  end: number
}
export interface ChipRange extends TextRange {
  id: number
}
export type SnapDirection = "backward" | "forward" | "nearest"
/** A draft's text and the pastes its labels may show. */
type Labelled = { text: string; pastes: Paste[] }

/** Whether a paste of `text` folds into a chip, as the TUI decides it. */
export function shouldFold(text: string): boolean {
  const normalized = normalizedPaste(text)
  return normalized.trim() !== "" && (normalized.length > FOLD_MIN_UNITS || lineCount(normalized) >= FOLD_MIN_LINES)
}

/** How many lines a chip holding `text` says it has. */
export function pasteLines(text: string): number {
  return Math.max(1, lineCount(text))
}

/** How many lines a chip holding `text` has, in words: "12 lines". */
export function linesLabel(text: string): string {
  const lines = pasteLines(text)
  return `${lines} ${lines === 1 ? "line" : "lines"}`
}

/** What a chip holding `text` is called to a screen reader. */
export function editChipLabel(text: string): string {
  return `${EDIT_PASTE_TITLE}, ${linesLabel(text)}`
}

export function pasteLabel({ id, text }: Paste): string {
  return `[Pasted ${linesLabel(text)} #${id}]`
}

/** Where `draft`'s text holds a chip: a label whose id `draft.pastes` has and
 * that reads exactly as that paste's label. Any other label is prose. */
export function chipRanges(draft: Draft): ChipRange[] {
  return chips(draft).map(({ start, end, paste }) => ({ start, end, id: paste.id }))
}

/** The chip that starts at `offset` or holds it. */
export function chipAt(draft: Draft, offset: number): ChipRange | undefined {
  return chipRanges(draft).find((chip) => chip.start <= offset && offset < chip.end)
}

/** `offset`, moved to an edge of the chip it falls inside. */
export function snapCaret(draft: Draft, offset: number, direction: SnapDirection): number {
  const chip = chipRanges(draft).find(({ start, end }) => start < offset && offset < end)
  if (!chip) return offset
  if (direction === "nearest") return offset - chip.start <= chip.end - offset ? chip.start : chip.end
  return direction === "backward" ? chip.start : chip.end
}

/** `start` to `end` widened to cover every chip it cuts into. */
export function widened(draft: Draft, start: number, end: number): TextRange {
  return { start: snapCaret(draft, start, "backward"), end: snapCaret(draft, end, "forward") }
}

/** Whether `chip` still sits in `draft` where it did. */
export function holdsChip(draft: Draft, chip: ChipRange): boolean {
  return chipRanges(draft).some(({ start, end, id }) => start === chip.start && end === chip.end && id === chip.id)
}

/** `draft` with `start` to `end` of its text replaced by `text`. */
export function spliced(draft: Draft, start: number, end: number, text: string): Draft {
  return { ...draft, text: draft.text.slice(0, start) + text + draft.text.slice(end) }
}

/** A new paste of `text` for `draft`, and the label that shows it. Its id is
 * one `draft` has never held or named, so undo can bring back older labels. */
export function foldPaste(draft: Draft, text: string): { pastes: Paste[]; label: string } {
  const paste = { id: idsAfter(takenIds(draft))(), text: normalizedPaste(text) }
  return { pastes: [...(draft.pastes ?? []), paste], label: pasteLabel(paste) }
}

/** `chip` holding `text` instead: a new paste whose label replaces it, while
 * the old paste stays for undo. Null when `chip` is no longer where it was. */
export function replacePaste(draft: Draft, chip: ChipRange, text: string): { pastes: Paste[]; label: string } | null {
  return holdsChip(draft, chip) ? foldPaste(draft, text) : null
}

/** The text `draft` sends, every chip expanded, and where each chip's text lies in it. */
export function expandedText(draft: Draft): { text: string; ranges: TextRange[] } {
  const { text, ranges } = rewrite(draft, (paste) => paste.text)
  return { text, ranges: ranges.map(({ start, end }) => ({ start, end })) }
}

/** The draft that folds `ranges` of `text` into chips, the inverse of
 * `expandedText`. As the server reads them, in the order given: a range out
 * of bounds, empty, splitting a surrogate pair, or starting before the end of
 * one kept is dropped, and the ranges after it still fold. */
export function foldRanges(text: string, ranges: readonly TextRange[]): Draft {
  const next = idsAfter(takenIds({ text, attachments: [] }))
  const kept: ChipRange[] = []
  for (const { start, end } of ranges) {
    if (
      Number.isInteger(start) && Number.isInteger(end) &&
      start >= (kept.at(-1)?.end ?? 0) && start < end && end <= text.length &&
      !splitsPair(text, start) && !splitsPair(text, end)
    )
      kept.push({ start, end, id: next() })
  }
  const pastes = kept.map(({ start, end, id }) => ({ id, text: text.slice(start, end) }))
  return { text: labelText(text, kept), attachments: [], ...(pastes.length && { pastes }) }
}

/** The pastes `draft`'s chips show, without those only undo could bring back. */
export function referencedPastes(draft: Draft): Paste[] {
  const ids = new Set(chipRanges(draft).map((chip) => chip.id))
  return (draft.pastes ?? []).filter((paste) => ids.has(paste.id))
}

/** The text a copy of `start` to `end` takes, a chip it touches expanded whole. */
export function expandSelection(draft: Draft, start: number, end: number): string {
  const range = widened(draft, start, end)
  return expandedText({ ...draft, text: draft.text.slice(range.start, range.end) }).text
}

/** The text and pastes of `first` and of `second`, ids moved so the two can
 * join with each chip showing its own paste and each prose label staying
 * prose: a chip of `second` whose id `first` holds or names, and a chip of
 * `first` whose id `second` names in prose, moves to an id neither holds or
 * names. A paste of `first` only undo could bring back, whose id `second`
 * names, is dropped. */
export function disjoint(first: Draft, second: Draft): [Labelled, Labelled] {
  const held = takenIds(first)
  const next = idsAfter(new Set([...held, ...takenIds(second)]))
  const added = moved(second, referencedPastes(second), (id) => held.has(id), next)
  const named = takenIds({ text: added.text, attachments: [] })
  const shown = new Set(chipRanges(first).map((chip) => chip.id))
  const kept = (first.pastes ?? []).filter((paste) => shown.has(paste.id) || !named.has(paste.id))
  return [moved(first, kept, (id) => named.has(id), next), added]
}

/** `draft`'s text with `pastes`, each chip whose id `clashes` relabelled with `next`. */
function moved(draft: Draft, pastes: Paste[], clashes: (id: number) => boolean, next: () => number): Labelled {
  const ids = new Map(pastes.filter((paste) => clashes(paste.id)).map((paste) => [paste.id, next()]))
  const renamed = (paste: Paste) => ({ id: ids.get(paste.id) ?? paste.id, text: paste.text })
  return { text: rewrite(draft, (paste) => pasteLabel(renamed(paste))).text, pastes: pastes.map(renamed) }
}

/** `whole`'s text without `start` to `end` of its expanded text. A chip that
 * range cuts into stays as the text left of it. */
export function withoutExpanded(whole: Draft, start: number, end: number): string {
  const { text, ranges } = rewrite(whole, (paste) => paste.text)
  const cut = end - start
  const kept = ranges.flatMap((range) =>
    range.end <= start ? [range] : range.start >= end ? [{ ...range, start: range.start - cut, end: range.end - cut }] : []
  )
  return labelText(text.slice(0, start) + text.slice(end), kept)
}

function normalizedPaste(text: string): string {
  return text.replace(/\r\n?/g, "\n")
}

function lineCount(text: string): number {
  return text === "" ? 0 : text.split("\n").length
}

function chips({ text, pastes }: Draft): (TextRange & { paste: Paste })[] {
  if (!pastes?.length) return []
  const byId = new Map(pastes.map((paste) => [paste.id, paste]))
  return [...text.matchAll(LABEL)].flatMap((match) => {
    const paste = byId.get(Number(match[2]))
    return paste && pasteLabel(paste) === match[0] ? [{ start: match.index, end: match.index + match[0].length, paste }] : []
  })
}

/** Every id `draft` holds or names in a label, prose included, so no label
 * already typed can come to mean a new paste. */
function takenIds({ text, pastes = [] }: Draft): Set<number> {
  return new Set([...pastes.map((paste) => paste.id), ...[...text.matchAll(LABEL)].map((match) => Number(match[2]))])
}

/** Gives out safe integer ids `taken` lacks, taking each: one above the
 * largest safe id taken, or the smallest free one once that is the largest
 * safe integer. Ids past it, which a typed label can name, count as free. */
function idsAfter(taken: Set<number>): () => number {
  return () => {
    let id = 1
    for (const held of taken) if (held < Number.MAX_SAFE_INTEGER && held >= id) id = held + 1
    if (taken.has(id)) id = 1
    while (taken.has(id)) id++
    taken.add(id)
    return id
  }
}

function splitsPair(text: string, offset: number): boolean {
  return HIGH_SURROGATE.test(text.charAt(offset - 1)) && LOW_SURROGATE.test(text.charAt(offset))
}

/** `draft`'s text with each chip replaced by what `render` makes of its
 * paste, and where each rendering lies in the result. */
function rewrite(draft: Draft, render: (paste: Paste) => string): { text: string; ranges: ChipRange[] } {
  let text = ""
  let at = 0
  const ranges: ChipRange[] = []
  for (const { start, end, paste } of chips(draft)) {
    const rendered = render(paste)
    text += draft.text.slice(at, start)
    ranges.push({ start: text.length, end: text.length + rendered.length, id: paste.id })
    text += rendered
    at = end
  }
  return { text: text + draft.text.slice(at), ranges }
}

/** `text` with each of `chips`, ordered and disjoint, replaced by its label. */
function labelText(text: string, chips: readonly ChipRange[]): string {
  let labelled = ""
  let at = 0
  for (const { start, end, id } of chips) {
    labelled += text.slice(at, start) + pasteLabel({ id, text: text.slice(start, end) })
    at = end
  }
  return labelled + text.slice(at)
}
