import type { Model } from "@ironcalc/wasm"

import { filledCells } from "#web/media/sheet-gate"
import { cellKey, cellNumbers } from "@/media/sheet"
import { compareBooks, type BookCell, type BookSheet, type SheetDiff, type ValueType } from "@/sheet/compare"

/** The most a comparison reads and answers: filled cells in each workbook, and cells, rows and
 * columns in its result, which the page receives whole. */
export const COMPARE_BUDGET = { cells: 200_000, results: 1_000_000 }
export const tooManyCells = (most: number) => `Visual compares workbooks of at most ${most.toLocaleString("en-US")} filled cells.`
export const NO_EXACT_NUMBER = "The server sent no exact value for a number in this workbook."
export const tooManyResults = (most: number) => `Visual shows at most ${most.toLocaleString("en-US")} changed cells, rows and columns.`

/** What IronCalc's `getCellType` answers for each type of value. */
const VALUE_TYPES: Record<number, ValueType> = { 1: "number", 2: "text", 4: "boolean", 16: "error" }

/** A workbook side as the server converted it: the engine's encoding of it, and the records of the
 * exact number each of its cells holds. */
export type ConvertedBook = { bytes: Uint8Array; numbers: Uint8Array }

/** Every sheet of `model`, with each cell it fills, read once the engine computed them: what was
 * typed, what it shows, its formatting, and the type of what it holds and its value apart from its
 * format, which for a number is the one `numbers` holds for the cell, every bit the server
 * computed, as JavaScript writes it. Refused past `most` filled cells, before any is read, and for
 * a number `numbers` lacks. */
export function bookSheets(model: Model, numbers: ReadonlyMap<string, number>, most = COMPARE_BUDGET.cells): BookSheet[] {
  model.evaluate()
  let left = most
  const filled = model.getWorksheetsProperties().map((_, index) => {
    const cells = filledCells(model, index, left)
    left -= cells.length
    if (left < 0) throw new Error(tooManyCells(most))
    return cells
  })
  return model.getWorksheetsProperties().map(({ name }, index) => {
    const rows = new Map<number, Map<number, BookCell>>()
    for (const [row, column] of filled[index]) {
      const shown = model.getFormattedCellValue(index, row, column)
      const type = VALUE_TYPES[model.getCellType(index, row, column)] ?? "text"
      const cell = { input: model.getCellContent(index, row, column), shown, type, value: type === "number" ? exactly(numbers, index, row, column) : shown, style: JSON.stringify(model.getCellStyle(index, row, column)) }
      ;(rows.get(row) ?? rows.set(row, new Map()).get(row)!).set(column, cell)
    }
    return { name, rows }
  })
}

function exactly(numbers: ReadonlyMap<string, number>, sheet: number, row: number, column: number): string {
  const number = numbers.get(cellKey(sheet, row, column))
  if (number === undefined) throw new Error(NO_EXACT_NUMBER)
  return String(number)
}

/** The workbooks `old` and `next`, as the server converted them, each opened by `open`, read, freed,
 * and compared with every change counted; null stands for a side without the file. Refused past
 * `budget`. */
export function compareWorkbooks(open: (bytes: Uint8Array) => Model, old: ConvertedBook | null, next: ConvertedBook | null, budget = COMPARE_BUDGET): SheetDiff[] {
  const read = (book: ConvertedBook | null) => {
    if (!book) return []
    const model = open(book.bytes)
    try {
      return bookSheets(model, cellNumbers(book.numbers), budget.cells)
    } finally {
      model.free()
    }
  }
  const diffs = compareBooks(read(old), read(next), "both")
  if (diffs.reduce((sum, diff) => sum + diff.cells.length + diff.rows.length + diff.columns.length, 0) > budget.results) throw new Error(tooManyResults(budget.results))
  return diffs
}
