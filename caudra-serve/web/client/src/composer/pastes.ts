import type { Draft } from "@/composer/draft"

const FOLD_MIN_UNITS = 150
const FOLD_MIN_LINES = 3
const LABEL = /\[Pasted (\d+) lines? #(\d+)\]/g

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

/** Whether a paste of `text` folds into a chip, as the TUI decides it. */
export function shouldFold(text: string): boolean {
  const normalized = normalizedPaste(text)
  return normalized.trim() !== "" && (normalized.length > FOLD_MIN_UNITS || lineCount(normalized) >= FOLD_MIN_LINES)
}

/** How many lines a chip holding `text` says it has. */
export function pasteLines(text: string): number {
  return Math.max(1, lineCount(text))
}

export function pasteLabel({ id, text }: Paste): string {
  const lines = pasteLines(text)
  return `[Pasted ${lines} ${lines === 1 ? "line" : "lines"} #${id}]`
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

/** A new paste of `text` for `draft`, and the label that shows it. Its id is
 * one `draft` has never held or named, so undo can bring back older labels. */
export function foldPaste(draft: Draft, text: string): { pastes: Paste[]; label: string } {
  const paste = { id: nextId(draft), text: normalizedPaste(text) }
  return { pastes: [...(draft.pastes ?? []), paste], label: pasteLabel(paste) }
}

/** Chip `id` holding `text` instead: a new paste whose label replaces the
 * chip at `range`, while the old paste stays for undo. Null when `draft` has
 * no such chip. */
export function replacePaste(draft: Draft, id: number, text: string): { pastes: Paste[]; label: string; range: ChipRange } | null {
  const range = chipRanges(draft).find((chip) => chip.id === id)
  return range ? { ...foldPaste(draft, text), range } : null
}

/** `draft` with chip `id` turned back into the text it holds. */
export function expandChip(draft: Draft, id: number): Draft {
  return { ...draft, text: rewrite(draft, (paste) => (paste.id === id ? paste.text : pasteLabel(paste))).text }
}

/** The text `draft` sends, every chip expanded, and where each chip's text lies in it. */
export function expandedText(draft: Draft): { text: string; ranges: TextRange[] } {
  const { text, ranges } = rewrite(draft, (paste) => paste.text)
  return { text, ranges: ranges.map(({ start, end }) => ({ start, end })) }
}

/** The draft that folds `ranges` of `text` into chips, the inverse of
 * `expandedText`. Ranges out of bounds, empty, or overlapping one before them are dropped. */
export function foldRanges(text: string, ranges: readonly TextRange[]): Draft {
  const first = nextId({ text, attachments: [] })
  const kept: ChipRange[] = []
  for (const { start, end } of ranges.filter(({ start, end }) => Number.isInteger(start) && Number.isInteger(end)).sort((a, b) => a.start - b.start)) {
    if (start >= (kept.at(-1)?.end ?? 0) && start < end && end <= text.length) kept.push({ start, end, id: first + kept.length })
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
  const selected = draft.text.slice(snapCaret(draft, start, "backward"), snapCaret(draft, end, "forward"))
  return expandedText({ ...draft, text: selected }).text
}

/** `draft`'s text and the pastes its chips show, renumbered above every id
 * `before` holds or names when any of them is taken, so the two can join. */
export function renumbered(draft: Draft, before: Draft): { text: string; pastes: Paste[] } {
  const taken = nextId(before) - 1
  const pastes = referencedPastes(draft)
  const offset = pastes.every((paste) => paste.id > taken) ? 0 : Math.max(nextId(draft), taken + 1) - 1
  const moved = (paste: Paste) => ({ id: paste.id + offset, text: paste.text })
  return { text: rewrite(draft, (paste) => pasteLabel(moved(paste))).text, pastes: pastes.map(moved) }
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

/** One above every id `draft` holds or names in a label, prose included, so
 * no label already typed can come to mean a new paste. */
function nextId({ text, pastes = [] }: Draft): number {
  const named = [...text.matchAll(LABEL)].map((match) => Number(match[2]))
  return [...pastes.map((paste) => paste.id), ...named].reduce((max, id) => Math.max(max, id), 0) + 1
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
