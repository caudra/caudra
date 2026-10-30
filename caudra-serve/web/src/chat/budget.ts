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
 * there is more. */
export function brief(text: string): string {
  return text.length > SUMMARY_CHARS ? cut(text, SUMMARY_CHARS) + ELLIPSIS : text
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

/** The first of `lines` that `pages` pages hold, the last one cut short
 * when the characters run out. Reads `lines` only as far as the page goes,
 * and one line past it to tell whether more remain: `total` only says how
 * many, and only up to where counting stopped. */
export function clipLines<T extends { text: string }>(
  { lines, total, uncounted }: Counted<T>,
  pages: number
): Clipped<T[]> {
  const shown: T[] = []
  let chars = SHOWN_CHARS * pages
  let cutShort = false
  const reading = lines[Symbol.iterator]()
  let next = reading.next()
  for (; !next.done && shown.length < SHOWN_LINES * pages && chars > 0; next = reading.next()) {
    const line = next.value
    cutShort = line.text.length > chars
    shown.push(cutShort ? { ...line, text: cut(line.text, chars) } : line)
    chars -= line.text.length + 1
  }
  if (next.done && !cutShort) {
    return { shown, hidden: 0, uncounted: false }
  }
  return { shown, hidden: Math.max(total - shown.length + (cutShort ? 1 : 0), 0), uncounted }
}
