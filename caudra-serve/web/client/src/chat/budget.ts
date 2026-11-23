/** How much of one block a card renders per page the reader asked for:
 * plenty to read, and little enough that a 50 MB output or diff cannot
 * stall the page. Characters are UTF-16 code units, as JavaScript counts
 * them, and a cut never splits a character. */
export const SHOWN_LINES = 500
export const SHOWN_CHARS = 64 * 1024
/** How much of a title or command a one-line summary holds. */
export const SUMMARY_CHARS = 200
/** Past this many line breaks a block stops counting the lines it hides. */
export const COUNTED_LINES = 100_000
const ELLIPSIS = "…"

export interface Clipped<T> {
  shown: T
  /** Lines not shown, counting a line cut short as one. */
  hidden: number
  /** Whether more lines than `hidden` are hidden: counting stopped short. */
  uncounted: boolean
}

/** Lines read lazily, and how many there are, or as many as were counted
 * before counting stopped. */
export interface Counted<T> {
  lines: Iterable<T>
  total: number
  uncounted: boolean
}

/** `text` cut to at most `length` code units, never inside a surrogate pair. */
export function cut(text: string, length: number): string {
  if (length >= text.length) {
    return text
  }
  const last = text.charCodeAt(length - 1)
  return text.slice(0, last >= 0xd800 && last <= 0xdbff ? length - 1 : length)
}

/** `text` as a one-line summary shows it: its start, then an ellipsis when
 * there is more than `length`. */
export function brief(text: string, length = SUMMARY_CHARS): string {
  return text.length > length ? cut(text, length) + ELLIPSIS : text
}

/** How many line breaks `text` holds from `from` on, read without splitting
 * it and only until there are more than `cap`: then `cap + 1`. */
export function breaksUpTo(text: string, cap: number, from = 0): number {
  let count = 0
  for (let at = text.indexOf("\n", from); at !== -1 && count <= cap; at = text.indexOf("\n", at + 1)) {
    count++
  }
  return count
}

/** The start of `text` that `pages` pages hold. */
export function clipText(text: string, pages: number): Clipped<string> {
  const shown = cut(text, SHOWN_CHARS * pages)
    .split("\n")
    .slice(0, SHOWN_LINES * pages)
    .join("\n")
  if (shown.length === text.length) {
    return { shown, hidden: 0, uncounted: false }
  }
  const cutShort = text[shown.length] !== "\n"
  const breaks = breaksUpTo(text, COUNTED_LINES, shown.length)
  return {
    shown,
    hidden: Math.min(breaks, COUNTED_LINES) + (cutShort ? 1 : 0),
    uncounted: breaks > COUNTED_LINES,
  }
}

/** How much one page of a block holds: lines, characters, and characters of
 * any one line. */
export interface Budget {
  lines: number
  chars: number
  lineChars: number
}

const PAGE: Budget = { lines: SHOWN_LINES, chars: SHOWN_CHARS, lineChars: Infinity }

/** The first of `lines` that `pages` pages of `budget` hold, a line cut short
 * where it runs past what one line or the page has left. Reads `lines` only
 * as far as the page goes, and one line past it to tell whether more remain:
 * `total` only says how many, and only up to where counting stopped. A line
 * cut short counts as hidden. */
export function clipLines<T extends { text: string }>(
  { lines, total, uncounted }: Counted<T>,
  pages: number,
  budget: Budget = PAGE
): Clipped<T[]> {
  const shown: T[] = []
  let chars = budget.chars * pages
  let cutLines = 0
  const reading = lines[Symbol.iterator]()
  let next = reading.next()
  for (; !next.done && shown.length < budget.lines * pages && chars > 0; next = reading.next()) {
    const line = next.value
    const room = Math.min(chars, budget.lineChars * pages)
    const cutShort = line.text.length > room
    shown.push(cutShort ? { ...line, text: cut(line.text, room) } : line)
    if (cutShort) {
      cutLines++
    }
    chars -= Math.min(line.text.length, room) + 1
  }
  if (next.done && cutLines === 0) {
    return { shown, hidden: 0, uncounted: false }
  }
  return { shown, hidden: Math.max(total - shown.length + cutLines, 0), uncounted }
}
