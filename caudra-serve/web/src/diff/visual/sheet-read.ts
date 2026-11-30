import type { Model } from "@ironcalc/wasm"

import { filledCells } from "#web/media/sheet-gate"
import type { BookCell, BookSheet } from "@/sheet/compare"

/** Every sheet of `model`, with each cell it fills, read once the engine computed them. */
export function bookSheets(model: Model): BookSheet[] {
  model.evaluate()
  return model.getWorksheetsProperties().map(({ name }, index) => {
    const rows = new Map<number, Map<number, BookCell>>()
    for (const [row, column] of filledCells(model, index)) {
      const cells = rows.get(row) ?? rows.set(row, new Map()).get(row)!
      cells.set(column, {
        input: model.getCellContent(index, row, column),
        shown: model.getFormattedCellValue(index, row, column),
        style: JSON.stringify(model.getCellStyle(index, row, column)),
      })
    }
    return { name, rows }
  })
}
