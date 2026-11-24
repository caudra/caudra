import { expect, test } from "bun:test"

import type { CellLine } from "@/terminal/file-links"
import { cellAt, cellBox, spanning, wordAt, type ScreenGeometry } from "#web/terminal/selection"

const SCREEN: ScreenGeometry = { left: 10, top: 40, cellWidth: 8, cellHeight: 16, cols: 20, rows: 5 }
const SEPARATORS = " ()[]{}',\"`"
/** A wide character takes its cell and an empty one after it. */
const WIDE = "界"

/** A row of cells holding `text`, one character a cell, `WIDE` in two. */
function row(text: string): CellLine {
  const cells = Array.from(text).flatMap((chars) => (chars === WIDE ? [{ chars, width: 2 }, { chars: "", width: 0 }] : [{ chars, width: 1 }]))
  return { getCell: (x) => (cells[x] ? { getChars: () => cells[x]!.chars, getWidth: () => cells[x]!.width } : undefined) }
}

test.each([
  ["inside a cell", { x: 10 + 3 * 8 + 1, y: 40 + 2 * 16 + 15 }, { col: 3, row: 2 }],
  ["left of and above the screen", { x: 0, y: 0 }, { col: 0, row: 0 }],
  ["right of and below the screen", { x: 1000, y: 1000 }, { col: 19, row: 4 }],
])("the cell %s", (_, point, cell) => {
  expect(cellAt(point, SCREEN)).toEqual(cell)
})

test.each([
  ["a word", "ls src/main.rs now", 5, { start: 3, end: 14 }],
  ["the first word", "echo hi", 0, { start: 0, end: 4 }],
  ["a word that runs to the last column", `cat ${"n".repeat(16)}`, 6, { start: 4, end: 20 }],
  ["a word in brackets", "f(arg)", 3, { start: 2, end: 5 }],
  ["a separator alone", "f(arg)", 1, { start: 1, end: 2 }],
  ["a blank cell alone", "a  b", 1, { start: 1, end: 2 }],
  ["an empty cell past the text", "ab", 9, { start: 9, end: 10 }],
  [`a word with ${WIDE}, from its second half`, `a ${WIDE}x b`, 3, { start: 2, end: 5 }],
])("a long press selects %s", (_, text, col, word) => {
  expect(wordAt(row(text), SCREEN.cols, col, SEPARATORS)).toEqual(word)
})

test.each([
  ["after it", { start: 4, end: 8 }, 30, { start: 4, end: 31 }],
  ["before it", { start: 4, end: 8 }, 1, { start: 1, end: 8 }],
  ["inside it", { start: 4, end: 8 }, 6, { start: 4, end: 8 }],
  ["on its last cell", { start: 4, end: 8 }, 7, { start: 4, end: 8 }],
])("a drag to a cell %s keeps the anchor", (_, anchor, offset, span) => {
  expect(spanning(anchor, offset)).toEqual(span)
})

test("a cell's box counts rows from the shown top", () => {
  expect(cellBox(3 * SCREEN.cols + 2, 1, SCREEN)).toEqual({ left: 10 + 2 * 8, top: 40 + 2 * 16, right: 10 + 3 * 8, bottom: 40 + 3 * 16 })
})
