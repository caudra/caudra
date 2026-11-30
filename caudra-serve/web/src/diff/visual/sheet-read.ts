import type { Model } from "@ironcalc/wasm"

import { filledCells } from "#web/media/sheet-gate"
import { columnName } from "@/media/sheet"
import { compareBooks, type BookCell, type BookSheet, type SheetDiff, type ValueType } from "@/sheet/compare"

/** The most a comparison reads and answers: filled cells in each workbook, and cells, rows and
 * columns in its result, which the page receives whole. */
export const COMPARE_BUDGET = { cells: 200_000, results: 1_000_000 }
export const tooManyCells = (most: number) => `Visual compares workbooks of at most ${most.toLocaleString("en-US")} filled cells.`
export const tooManyResults = (most: number) => `Visual shows at most ${most.toLocaleString("en-US")} changed cells, rows and columns.`

/** What IronCalc's `getCellType` answers for each type of value. */
const VALUE_TYPES: Record<number, ValueType> = { 1: "number", 2: "text", 4: "boolean", 16: "error" }
const NUMBER_FORMAT = "num_fmt"
/** A number as its 15 significant digits, all the engine writes. */
const DIGITS_FORMAT = "0.00000000000000E+00"
/** 2^27 + 1, which splits a double into two halves of at most 26 significant bits each (Veltkamp). */
const SPLITTER = 134_217_729
/** Past this, a number times `SPLITTER` overflows, so it splits scaled down by `SCALE`. */
const HUGE = 1e290
const HUGE_FORMULA = "1E+290"
const SCALE = 2 ** 64
const SCALE_FORMULA = "2^64"
/** The rows of a sheet, which the halves of the numbers fill a pair of columns at a time. */
const SHEET_ROWS = 1_048_576
/** A number as the engine formats it with `DIGITS_FORMAT`, which writes a three-digit exponent
 * after its first two digits, such as `E+30300` for `E+300`. */
const FORMATTED = /^(-?\d\.\d+)E([+-])(\d+)$/

/** Every sheet of `model`, with each cell it fills, read once the engine computed them: what was
 * typed, what it shows, its formatting, and the type and exact value of what it holds. A number's
 * exact value is read as two halves the engine computes in a sheet added for them, whose 15 digits
 * hold every bit, so read nothing else from `model` afterwards. Refused past `most` filled cells,
 * before any is read. */
export function bookSheets(model: Model, most = COMPARE_BUDGET.cells): BookSheet[] {
  model.evaluate()
  let left = most
  const filled = model.getWorksheetsProperties().map((_, index) => {
    const cells = filledCells(model, index, left)
    left -= cells.length
    if (left < 0) throw new Error(tooManyCells(most))
    return cells
  })
  const numbers: { cell: BookCell; reference: string }[] = []
  const sheets = model.getWorksheetsProperties().map(({ name }, index) => {
    const rows = new Map<number, Map<number, BookCell>>()
    for (const [row, column] of filled[index]) {
      const shown = model.getFormattedCellValue(index, row, column)
      const type = VALUE_TYPES[model.getCellType(index, row, column)] ?? "text"
      const cell = { input: model.getCellContent(index, row, column), shown, type, value: shown, style: JSON.stringify(model.getCellStyle(index, row, column)) }
      ;(rows.get(row) ?? rows.set(row, new Map()).get(row)!).set(column, cell)
      if (type === "number") numbers.push({ cell, reference: `'${name.replaceAll("'", "''")}'!${columnName(column)}${row}` })
    }
    return { name, rows }
  })
  if (numbers.length > 0) readExactly(model, numbers)
  return sheets
}

/** Sets each of `numbers` to the exact value of the cell `reference` names, as JavaScript writes it. */
function readExactly(model: Model, numbers: readonly { cell: BookCell; reference: string }[]) {
  model.pauseEvaluation()
  model.newSheet()
  const halves = model.getWorksheetsProperties().length - 1
  const at = (index: number) => ({ row: (index % SHEET_ROWS) + 1, column: Math.floor(index / SHEET_ROWS) * 2 + 1 })
  numbers.forEach(({ reference: x }, index) => {
    const { row, column } = at(index)
    const scaled = `${x}/${SCALE_FORMULA}`
    model.setUserInput(halves, row, column, `=IF(ABS(${x})>${HUGE_FORMULA},(${scaled}*${SPLITTER}-(${scaled}*${SPLITTER}-${scaled}))*${SCALE_FORMULA},${x}*${SPLITTER}-(${x}*${SPLITTER}-${x}))`)
    model.setUserInput(halves, row, column + 1, `=${x}-${columnName(column)}${row}`)
  })
  model.resumeEvaluation()
  model.evaluate()
  for (let column = 1; column <= at(numbers.length - 1).column; column += 2)
    model.updateRangeStyle({ sheet: halves, row: 1, column, width: 2, height: Math.min(numbers.length - ((column - 1) / 2) * SHEET_ROWS, SHEET_ROWS) }, NUMBER_FORMAT, DIGITS_FORMAT)
  numbers.forEach(({ cell }, index) => {
    const { row, column } = at(index)
    const exact = half(model.getFormattedCellValue(halves, row, column)) + half(model.getFormattedCellValue(halves, row, column + 1))
    if (!Number.isNaN(exact)) cell.value = String(exact)
  })
}

/** A half of a number from its 15 digits, which round to it at its 26 bits: NaN for digits the
 * engine writes no number in, such as for a number too small for its formatter. */
function half(text: string): number {
  const match = FORMATTED.exec(text)
  if (!match) return NaN
  const read = Number(`${match[1]}e${match[2]}${match[3].length > 3 ? match[3].slice(2) : match[3]}`)
  return Math.abs(read) > HUGE ? rounded(read / SCALE) * SCALE : rounded(read)
}

/** `value` rounded to its 26 leading significant bits. */
function rounded(value: number): number {
  const scaled = value * SPLITTER
  return scaled - (scaled - value)
}

/** The workbooks `old` and `next`, in the engine's encoding, each opened by `open`, read, freed,
 * and compared with every change counted; null stands for a side without the file. Refused past
 * `budget`. */
export function compareWorkbooks(open: (bytes: Uint8Array) => Model, old: Uint8Array | null, next: Uint8Array | null, budget = COMPARE_BUDGET): SheetDiff[] {
  const read = (bytes: Uint8Array | null) => {
    if (!bytes) return []
    const model = open(bytes)
    try {
      return bookSheets(model, budget.cells)
    } finally {
      model.free()
    }
  }
  const diffs = compareBooks(read(old), read(next), "both")
  if (diffs.reduce((sum, diff) => sum + diff.cells.length + diff.rows.length + diff.columns.length, 0) > budget.results) throw new Error(tooManyResults(budget.results))
  return diffs
}
