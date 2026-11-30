import type { Model } from "@ironcalc/wasm"

import { filledCells } from "#web/media/sheet-gate"
import { compareBooks, type BookCell, type BookSheet, type SheetDiff } from "@/sheet/compare"

/** What IronCalc's `getCellType` answers for a number, a date among them. */
const NUMBER_TYPE = 1
const NUMBER_FORMAT = "num_fmt"
/** A number as its 15 significant digits, the most a double keeps, whatever its format shows. */
const EXACT_FORMAT = "0.00000000000000E+00"

/** Every sheet of `model`, with each cell it fills, read once the engine computed them: what it
 * shows, and, for a number, its value apart from its format. Reading the values reformats `model`'s
 * numbers, so read nothing else from it afterwards. */
export function bookSheets(model: Model): BookSheet[] {
  model.evaluate()
  return model.getWorksheetsProperties().map(({ name }, index) => {
    const filled = filledCells(model, index)
    const rows = new Map<number, Map<number, BookCell>>()
    let [height, width] = [0, 0]
    for (const [row, column] of filled) {
      const shown = model.getFormattedCellValue(index, row, column)
      const cells = rows.get(row) ?? rows.set(row, new Map()).get(row)!
      cells.set(column, { input: model.getCellContent(index, row, column), shown, value: shown, style: JSON.stringify(model.getCellStyle(index, row, column)) })
      height = Math.max(height, row)
      width = Math.max(width, column)
    }
    if (filled.length > 0) model.updateRangeStyle({ sheet: index, row: 1, column: 1, width, height }, NUMBER_FORMAT, EXACT_FORMAT)
    for (const [row, column] of filled)
      if (model.getCellType(index, row, column) === NUMBER_TYPE) rows.get(row)!.get(column)!.value = model.getFormattedCellValue(index, row, column)
    return { name, rows }
  })
}

/** The workbooks `old` and `next`, in the engine's encoding, each opened by `open`, read, freed,
 * and compared with every change counted; null stands for a side without the file. */
export function compareWorkbooks(open: (bytes: Uint8Array) => Model, old: Uint8Array | null, next: Uint8Array | null): SheetDiff[] {
  const read = (bytes: Uint8Array | null) => {
    if (!bytes) return []
    const model = open(bytes)
    try {
      return bookSheets(model)
    } finally {
      model.free()
    }
  }
  return compareBooks(read(old), read(next), "both")
}
