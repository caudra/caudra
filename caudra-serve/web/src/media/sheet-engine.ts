import type { Model } from "@ironcalc/workbook"

import type { CellRect } from "@/media/sheet"
import type { SheetCells } from "@/sheet/ask"

/** IronCalc's own parts the viewer reaches into: the element that takes the grid's keys, and the
 * one it draws the cells in. */
const WORKBOOK = ".ic-workbook-container"
const CELLS = ".ic-worksheet-sheet-container"
/** The key on which IronCalc draws its workbook again from its model, leaving any copy or cut and
 * closing a cell being typed in. */
const DRAW_KEY = "Escape"
/** The window event on which IronCalc measures its grid again, leaving a cell being typed in open. */
const MEASURE_EVENT = "resize"
/** The height of IronCalc's column headings and the width of its row headings, in pixels, which
 * the cells it draws leave free. */
const HEADINGS_HEIGHT = 28
const HEADINGS_WIDTH = 30
/** The most lines a view counts past its first before taking a cell for out of view, which
 * hidden lines of no size could otherwise stretch to the sheet's end. */
const MAX_LINES_SHOWN = 1_000

/** The cells selected in `model`: the index and name of their sheet, and their block. */
export function selection(model: Model): { index: number; sheet: string; rect: CellRect } {
  const {
    sheet,
    range: [top, left, bottom, right],
  } = model.getSelectedView()
  return {
    index: sheet,
    sheet: model.getWorksheetsProperties()[sheet].name,
    rect: { top: Math.min(top, bottom), left: Math.min(left, right), bottom: Math.max(top, bottom), right: Math.max(left, right) },
  }
}

/** The cells of the sheet `index` of `model`, as a block about a selection reads them. */
export function sheetCells(model: Model, index: number): SheetCells {
  return {
    rowsWithData: (column) => model.getRowsWithData(index, column),
    columnsWithData: (row) => model.getColumnsWithData(index, row),
    input: (row, column) => model.getCellContent(index, row, column),
    shown: (row, column) => model.getFormattedCellValue(index, row, column),
  }
}

/** Has IronCalc in `root` draw its workbook again from its model, as one of its own keys does,
 * without starting it anew. */
function redraw(root: HTMLElement) {
  root.querySelector(WORKBOOK)?.dispatchEvent(new KeyboardEvent("keydown", { key: DRAW_KEY, bubbles: true }))
}

/** Has IronCalc fit its grid to the room it has now, as it does when the window resizes. Unlike a
 * redraw, this keeps open a cell being typed in. */
export function remeasure() {
  window.dispatchEvent(new Event(MEASURE_EVENT))
}

/** Selects `rect` on the sheet named `sheet`, or on the selected sheet when null, scrolled to put
 * its top left cell first unless IronCalc in `root` shows that cell already, as IronCalc follows a
 * link, and draws the grid again. False when the workbook has no such sheet. */
export function reveal(model: Model, root: HTMLElement | null, sheet: string | null, rect: CellRect): boolean {
  const index = sheet === null ? model.getSelectedView().sheet : model.getWorksheetsProperties().findIndex((properties) => properties.name === sheet)
  if (index < 0) return false
  model.setSelectedSheet(index)
  model.setSelectedCell(rect.top, rect.left)
  model.setSelectedRange(rect.top, rect.left, rect.bottom, rect.right)
  const cells = root?.querySelector(CELLS)
  if (!cells || !inView(model, index, cells, rect.top, rect.left)) model.setTopLeftVisibleCell(rect.top, rect.left)
  if (root) redraw(root)
  return true
}

/** Whether IronCalc shows the cell at `row` and `column` of the sheet `index` whole in `cells`, the
 * element it draws them in, with the sheet scrolled as `model` says. */
function inView(model: Model, index: number, { clientWidth, clientHeight }: Element, row: number, column: number): boolean {
  const { top_row, left_column } = model.getSelectedView()
  return (
    fits(row, model.getFrozenRowsCount(index), top_row, clientHeight - HEADINGS_HEIGHT, (line) => model.getRowHeight(index, line)) &&
    fits(column, model.getFrozenColumnsCount(index), left_column, clientWidth - HEADINGS_WIDTH, (line) => model.getColumnWidth(index, line))
  )
}

/** Whether the line `target` along one axis is frozen, or ends within `room` once the `frozen`
 * lines and those from `first` on before it take theirs, each as long as `size` says. */
function fits(target: number, frozen: number, first: number, room: number, size: (line: number) => number): boolean {
  if (target <= frozen) return true
  const start = Math.max(frozen + 1, first)
  if (target < start || target - start > MAX_LINES_SHOWN) return false
  let used = 0
  for (let line = 1; line <= frozen; line++) used += size(line)
  for (let line = start; line <= target && used <= room; line++) used += size(line)
  return used <= room
}
