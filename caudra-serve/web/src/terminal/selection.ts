import type { CellLine } from "@/terminal/file-links"
import type { Point } from "#web/terminal/touch"

/** Where a terminal's cells sit on the page, in CSS pixels. */
export interface ScreenGeometry {
  left: number
  top: number
  cellWidth: number
  cellHeight: number
  cols: number
  rows: number
}

/** A cell of the shown rows, counted from zero. */
export interface Cell {
  col: number
  row: number
}

/** A run of cells as offsets that count the buffer's cells row after row, with `end` past the last. */
export interface Span {
  start: number
  end: number
}

export interface CellBox {
  left: number
  top: number
  right: number
  bottom: number
}

function within(value: number, highest: number): number {
  return Math.min(Math.max(value, 0), highest)
}

/** The shown cell under `point`, or the nearest one when it is off the screen. */
export function cellAt(point: Point, screen: ScreenGeometry): Cell {
  return {
    col: within(Math.floor((point.x - screen.left) / screen.cellWidth), screen.cols - 1),
    row: within(Math.floor((point.y - screen.top) / screen.cellHeight), screen.rows - 1),
  }
}

/** The columns of the word at `col` in `line`, which whitespace and `separators` end. A separator is a word of its own. */
export function wordAt(line: CellLine, cols: number, col: number, separators: string): { start: number; end: number } {
  const chars = (x: number): string => {
    const cell = line.getCell(x)
    return cell?.getWidth() === 0 && x > 0 ? chars(x - 1) : cell?.getChars() || " "
  }
  const separates = (x: number) => {
    const text = chars(x)
    return text.trim() === "" || separators.includes(text)
  }
  if (separates(col)) return { start: col, end: col + 1 }
  let start = col
  while (start > 0 && !separates(start - 1)) start--
  let end = col + 1
  while (end < cols && !separates(end)) end++
  return { start, end }
}

/** The run from `anchor` to the cell at `offset` on either side of it, keeping all of `anchor`. */
export function spanning(anchor: Span, offset: number): Span {
  return { start: Math.min(anchor.start, offset), end: Math.max(anchor.end, offset + 1) }
}

/** Where the cell at `offset` is on the page while the screen shows the buffer from row `viewportY`. */
export function cellBox(offset: number, viewportY: number, screen: ScreenGeometry): CellBox {
  const left = screen.left + (offset % screen.cols) * screen.cellWidth
  const top = screen.top + (Math.floor(offset / screen.cols) - viewportY) * screen.cellHeight
  return { left, top, right: left + screen.cellWidth, bottom: top + screen.cellHeight }
}
