import { columnName, rectAddress, type CellRect } from "@/media/sheet"
import { alignLines, type Pair } from "./align"
import type { ChangedCell, FormatChange } from "./changes"

/** Which changes of a cell count: what was typed in it or what it computes, or either. */
export type CompareMode = "both" | "formulas" | "values"
export const COMPARE_MODES: readonly CompareMode[] = ["both", "formulas", "values"]
/** The most cells, rows times columns, a sheet aligns by content. A larger sheet compares cell by
 * address. */
export const MAX_ALIGNED_CELLS = 1_000_000
/** How much of what two sheets, columns or rows hold they share at least to count as one changed. */
const MOSTLY = 0.5
/** The most values of a column that its likeness to another reads. */
const MAX_SAMPLED = 1_000
const FORMULA = "="
const FIELD = "\u0000"
const NO_CELLS: ReadonlyMap<number, BookCell> = new Map()

/** A cell as a workbook holds it: what was typed, what it shows, what it holds apart from its
 * format, which for a number keeps every digit the format leaves out, and its formatting as text. */
export interface BookCell {
  input: string
  shown: string
  value: string
  style: string
}

/** A sheet's cells that hold anything, by row, then column. */
export interface BookSheet {
  name: string
  rows: ReadonlyMap<number, ReadonlyMap<number, BookCell>>
}

/** A row or column of the aligned grid, by its number on each side, null on the side that lacks it. */
export type Line = { old: number | null; new: number | null }
export type CellChange = "added" | "removed" | "changed"

/** A cell that changed, where it sits in the aligned grid, and how. */
export type DiffCell = ChangedCell & { row: number; column: number; change: CellChange }

/** One sheet compared: its name on each side, null where the sheet is missing; the aligned rows
 * and columns, by content, or by address when the sheet is past the aligned limits; the cells
 * whose content or value changed in grid order; and how many cells changed only their formatting. */
export interface SheetDiff {
  old: BookSheet | null
  new: BookSheet | null
  aligned: boolean
  rows: Line[]
  columns: Line[]
  cells: DiffCell[]
  formats: FormatChange | null
}

/** The sheet's name in the new workbook, or in the old one for a removed sheet. */
export const sheetName = (diff: SheetDiff) => (diff.new ?? diff.old)!.name

/** The sheets of `old` and `next` paired by name, then a removed and an added sheet that share at
 * least half their rows as one renamed, and each pair compared under `mode`. Sheets follow the new
 * workbook's order, removed ones last. */
export function compareBooks(old: readonly BookSheet[], next: readonly BookSheet[], mode: CompareMode): SheetDiff[] {
  const oldByName = new Map(old.map(sheet => [sheet.name, sheet]))
  const newNames = new Set(next.map(sheet => sheet.name))
  const unpaired = old.filter(sheet => !newNames.has(sheet.name))
  const pairs = next.map(sheet => {
    const same = oldByName.get(sheet.name)
    if (same) return [same, sheet] as const
    const renamed = mostAlike(sheet, unpaired)
    if (renamed) unpaired.splice(unpaired.indexOf(renamed), 1)
    return [renamed, sheet] as const
  })
  return [...pairs, ...unpaired.map(sheet => [sheet, null] as const)].map(([before, after]) => compareSheets(before, after, mode))
}

function mostAlike(sheet: BookSheet, candidates: readonly BookSheet[]): BookSheet | null {
  const rows = new Set(rowTexts(sheet))
  let best: { sheet: BookSheet; share: number } | null = null
  for (const candidate of candidates) {
    const texts = rowTexts(candidate)
    const share = texts.filter(text => rows.has(text)).length / Math.max(texts.length, rows.size, 1)
    if (share >= MOSTLY && share > (best?.share ?? 0)) best = { sheet: candidate, share }
  }
  return best?.sheet ?? null
}

function rowTexts({ rows }: BookSheet): string[] {
  return [...rows.values()].map(cells => [...cells.values()].map(cell => cell.input).join(FIELD))
}

/** The last row and the last column `sheet` fills. */
function extent(sheet: BookSheet | null): { rows: number; columns: number } {
  let [rows, columns] = [0, 0]
  for (const [row, cells] of sheet?.rows ?? []) {
    rows = Math.max(rows, row)
    for (const column of cells.keys()) columns = Math.max(columns, column)
  }
  return { rows, columns }
}

/** `old` and `next` compared: columns aligned by what they hold, then rows by what they hold in the
 * columns both sides share, so neither an inserted row nor an inserted column marks every cell
 * after it changed. Columns that differ pair when they hold mostly the same values, rows when most
 * of their cells match. */
export function compareSheets(old: BookSheet | null, next: BookSheet | null, mode: CompareMode): SheetDiff {
  const { rows: oldRows, columns: oldColumns } = extent(old)
  const { rows: newRows, columns: newColumns } = extent(next)
  const aligned = Math.max(oldRows, newRows) * Math.max(oldColumns, newColumns) <= MAX_ALIGNED_CELLS
  let rows: Line[]
  let columns: Line[]
  if (aligned) {
    const [oldValues, newValues] = [columnValues(old, oldColumns), columnValues(next, newColumns)]
    const [oldSets, newSets] = [oldValues.map(sampled), newValues.map(sampled)]
    columns = lines(alignLines(oldValues.map(signature), newValues.map(signature), (oldIndex, newIndex) => mostlyShared(oldSets[oldIndex], newSets[newIndex])))
    const shared = columns.filter(line => line.old !== null && line.new !== null)
    const [oldCells, newCells] = [rowCells(old, oldRows, shared.map(line => line.old!)), rowCells(next, newRows, shared.map(line => line.new!))]
    rows = lines(alignLines(oldCells.map(cells => cells.join(FIELD)), newCells.map(cells => cells.join(FIELD)), (oldIndex, newIndex) => mostlyMatch(oldCells[oldIndex], newCells[newIndex])))
  } else {
    rows = byAddress([...old?.rows.keys() ?? [], ...next?.rows.keys() ?? []], old !== null, next !== null)
    columns = byAddress([old, next].flatMap(sheet => [...sheet?.rows.values() ?? []].flatMap(cells => [...cells.keys()])), old !== null, next !== null)
  }
  const sheet = (next ?? old)!.name
  const cells: DiffCell[] = []
  let formatted = 0
  let rect: CellRect | null = null
  const oldColumnAt = new Map(columns.flatMap((line, index) => line.old === null ? [] : [[line.old, index] as const]))
  const newColumnAt = new Map(columns.flatMap((line, index) => line.new === null ? [] : [[line.new, index] as const]))
  for (const [rowIndex, row] of rows.entries()) {
    const oldCells = (row.old !== null && old?.rows.get(row.old)) || NO_CELLS
    const newCells = (row.new !== null && next?.rows.get(row.new)) || NO_CELLS
    const filled = new Set([...[...oldCells.keys()].map(column => oldColumnAt.get(column)!), ...[...newCells.keys()].map(column => newColumnAt.get(column)!)])
    for (const columnIndex of [...filled].sort((a, b) => a - b)) {
      const column = columns[columnIndex]
      const before = column.old === null ? undefined : oldCells.get(column.old)
      const after = column.new === null ? undefined : newCells.get(column.new)
      const at = row.new !== null && column.new !== null ? { row: row.new, column: column.new } : { row: row.old!, column: column.old! }
      const changed = cellChange(before, after, mode)
      if (changed) cells.push({ ...changed, sheet, cell: `${columnName(at.column)}${at.row}`, row: rowIndex, column: columnIndex })
      else if (before?.style !== after?.style && (before?.input ?? "") === (after?.input ?? "") && (before?.value ?? "") === (after?.value ?? "")) {
        formatted++
        rect = rect ? { top: Math.min(rect.top, at.row), left: Math.min(rect.left, at.column), bottom: Math.max(rect.bottom, at.row), right: Math.max(rect.right, at.column) } : { top: at.row, left: at.column, bottom: at.row, right: at.column }
      }
    }
  }
  return { old, new: next, aligned, rows, columns, cells, formats: rect ? { sheet, count: formatted, range: rectAddress(rect) } : null }
}

/** How `before` became `after` under `mode`, or null when it did not change. A value counts as
 * changed by what the cell holds, not by what its format shows, so a new format changes no value
 * and a result that moved past the digits shown does. */
function cellChange(before: BookCell | undefined, after: BookCell | undefined, mode: CompareMode): Omit<DiffCell, "sheet" | "cell" | "row" | "column"> | null {
  const was = { input: before?.input ?? "", shown: before?.shown ?? "", value: before?.value ?? "" }
  const is = { input: after?.input ?? "", shown: after?.shown ?? "", value: after?.value ?? "" }
  const retyped = was.input !== is.input
  const recomputed = was.value !== is.value
  if (mode === "formulas" ? !retyped : mode === "values" ? !recomputed : !retyped && !recomputed) return null
  const formula = was.input.startsWith(FORMULA) || is.input.startsWith(FORMULA)
  const [shownBefore, shownAfter] = recomputed && was.shown === is.shown ? [plain(was.value), plain(is.value)] : [was.shown, is.shown]
  return {
    kind: retyped ? "content" : "value",
    change: !was.input && !was.value ? "added" : !is.input && !is.value ? "removed" : "changed",
    before: { input: was.input, shown: shownBefore },
    after: { input: is.input, value: shownAfter },
    values: formula && recomputed ? { before: shownBefore, after: shownAfter } : null,
  }
}

/** A number's value as JavaScript writes it, for one whose format shows it as it showed another. */
function plain(value: string): string {
  const number = Number(value)
  return Number.isNaN(number) ? value : String(number)
}

/** What each of the first `count` columns of `sheet` types, top to bottom, by row. */
function columnValues(sheet: BookSheet | null, count: number): [number, string][][] {
  const columns = Array.from({ length: count }, (): [number, string][] => [])
  for (const [row, cells] of [...sheet?.rows ?? []].sort(([a], [b]) => a - b))
    for (const [column, cell] of cells) columns[column - 1].push([row, cell.input])
  return columns
}

const signature = (values: [number, string][]) => values.flat().join(FIELD)
const sampled = (values: [number, string][]) => new Set(values.slice(0, MAX_SAMPLED).map(([, input]) => input))

/** Whether most of the values either column holds, as sampled, both hold. */
function mostlyShared(old: ReadonlySet<string>, next: ReadonlySet<string>): boolean {
  let both = 0
  for (const value of old) if (next.has(value)) both++
  return both / Math.max(old.size + next.size - both, 1) >= MOSTLY
}

/** What each of the first `count` rows of `sheet` types in `columns`, in order. */
function rowCells(sheet: BookSheet | null, count: number, columns: readonly number[]): string[][] {
  return Array.from({ length: count }, (_, index) => {
    const cells = sheet?.rows.get(index + 1)
    return columns.map(column => cells?.get(column)?.input ?? "")
  })
}

/** Whether most of the cells either row fills match. */
function mostlyMatch(old: readonly string[], next: readonly string[]): boolean {
  let [filled, same] = [0, 0]
  old.forEach((input, index) => {
    if (!input && !next[index]) return
    filled++
    if (input === next[index]) same++
  })
  return filled > 0 && same / filled >= MOSTLY
}

/** Aligned indexes as the 1-based lines they stand for. */
function lines(pairs: Pair[]): Line[] {
  return pairs.map(pair => ({ old: pair.old === null ? null : pair.old + 1, new: pair.new === null ? null : pair.new + 1 }))
}

/** Each line any side holds, once, in order, the same number on every side the sheet is on. */
function byAddress(numbers: number[], hasOld: boolean, hasNew: boolean): Line[] {
  return [...new Set(numbers)].sort((a, b) => a - b).map(number => ({ old: hasOld ? number : null, new: hasNew ? number : null }))
}
