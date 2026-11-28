/** Grid text, cut into cells exactly as `caudra-agent/src/code/sheet/grid.rs` cuts it: rows on
 * lines, cells split by tabs, or by commas when the text has no tab. One tab anywhere, even inside a
 * quoted cell or a formula, splits every row by tabs. Spaces around a cell are dropped. A cell that
 * starts with a double quote may hold the separator, line breaks and doubled quotes, and text after
 * its closing quote joins it. A cell starting with `=` is a formula, and the separators inside its
 * parentheses or string literals stay in it. `caudra-agent/testdata/sheet-grid-cases.json` holds the
 * cases both sides check. */

const TAB = "\t"
const COMMA = ","
const LINE = "\n"
const CRLF = "\r\n"
const QUOTE = '"'
const SPACE = " "
const FORMULA = "="
const OPEN = "("
const CLOSE = ")"

export interface Grid {
  rows: string[][]
  /** The text ends inside a quoted cell: the rows so far while it is still written, and a grid the
   * server refuses once it is whole. */
  unclosed: boolean
}

interface Cell {
  text: string
  end: number
  unclosed: boolean
}

export function parseGrid(source: string): Grid {
  const normalized = source.replaceAll(CRLF, LINE)
  const text = normalized.endsWith(LINE) ? normalized.slice(0, -1) : normalized
  const separator = text.includes(TAB) ? TAB : COMMA
  const rows: string[][] = []
  let row: string[] = []
  for (let at = 0; ; at++) {
    while (text[at] === SPACE) at++
    const cell = text[at] === QUOTE ? quoted(text, at + 1, separator) : unquoted(text, at, separator)
    row.push(cell.text)
    at = cell.end
    if (at >= text.length) {
      rows.push(row)
      return { rows, unclosed: cell.unclosed }
    }
    if (text[at] === LINE) {
      rows.push(row)
      row = []
    }
  }
}

function quoted(text: string, start: number, separator: string): Cell {
  let cell = ""
  let at = start
  for (;;) {
    const quote = text.indexOf(QUOTE, at)
    if (quote === -1) return { text: cell + text.slice(at), end: text.length, unclosed: true }
    cell += text.slice(at, quote)
    at = quote + 1
    if (text[at] !== QUOTE) break
    cell += QUOTE
    at++
  }
  const end = cellEnd(text, at, separator)
  return { text: cell + trimEndSpaces(text.slice(at, end)), end, unclosed: false }
}

function cellEnd(text: string, start: number, separator: string): number {
  let at = start
  while (at < text.length && text[at] !== LINE && text[at] !== separator) at++
  return at
}

function unquoted(text: string, start: number, separator: string): Cell {
  if (text[start] !== FORMULA) {
    const end = cellEnd(text, start, separator)
    return { text: trimEndSpaces(text.slice(start, end)), end, unclosed: false }
  }
  let depth = 0
  let inString = false
  let at = start
  for (; at < text.length; at++) {
    const char = text[at]
    if (char === LINE || (char === separator && depth === 0 && !inString)) break
    if (char === QUOTE) inString = !inString
    else if (inString) continue
    else if (char === OPEN) depth++
    else if (char === CLOSE) depth = Math.max(0, depth - 1)
  }
  return { text: trimEndSpaces(text.slice(start, at)), end: at, unclosed: false }
}

function trimEndSpaces(cell: string): string {
  let end = cell.length
  while (end > 0 && cell[end - 1] === SPACE) end--
  return cell.slice(0, end)
}
