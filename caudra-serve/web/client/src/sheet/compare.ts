import { columnName, rectAddress, type CellRect } from "@/media/sheet"
import { alignLines, type Pair } from "./align"
import type { ChangedCell, FormatChange } from "./changes"

/** Which changes of a cell count: what was typed in it or what it computes, or either. */
export type CompareMode = "both" | "formulas" | "values"
export const COMPARE_MODES: readonly CompareMode[] = ["both", "formulas", "values"]
/** The most cells a sheet aligns by content, as the rows that hold anything times the columns that
 * do. A larger sheet compares cell by address. */
export const MAX_ALIGNED_CELLS = 1_000_000
/** How much of what two sheets, columns or rows hold they share at least to count as one changed. */
const MOSTLY = 0.5
/** The most values of a column that its likeness to another reads. */
const MAX_SAMPLED = 1_000
const FORMULA = "="
const FIELD = "\u0000"
const NO_CELLS: ReadonlyMap<number, BookCell> = new Map()

/** The type of what a cell holds. */
export type ValueType = "number" | "text" | "boolean" | "error"

/** A cell as a workbook holds it: what was typed, what it shows, the type of what it holds and
 * what it holds apart from its format, which for a number is its exact value as JavaScript writes
 * it, and its formatting as text. */
export interface BookCell {
  input: string
  shown: string
  type: ValueType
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

/** A cell that changed, where it sits in the aligned grid, how, and whether its value changed. */
export type DiffCell = ChangedCell & { row: number; column: number; change: CellChange; recomputed: boolean }

/** One sheet compared: its name on each side, null where the sheet is missing; the aligned rows
 * and columns that hold anything, by content, or by address when the sheet is past the aligned
 * limits; the cells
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

/** The rows `sheet` fills, in order. */
const filledRows = (sheet: BookSheet | null) => [...sheet?.rows.keys() ?? []].sort((a, b) => a - b)

/** The columns `sheet` fills, in order. */
function filledColumns(sheet: BookSheet | null): number[] {
  const columns = new Set<number>()
  for (const cells of sheet?.rows.values() ?? []) for (const column of cells.keys()) columns.add(column)
  return [...columns].sort((a, b) => a - b)
}

/** `diffs` with only the cells `mode` counts: what was typed in them, what they hold, or either. */
export function narrowed(diffs: readonly SheetDiff[], mode: CompareMode): SheetDiff[] {
  if (mode === "both") return [...diffs]
  return diffs.map(diff => ({ ...diff, cells: diff.cells.filter(cell => mode === "formulas" ? cell.kind === "content" : cell.recomputed) }))
}

/** `old` and `next` compared: columns aligned by what they hold, then rows by what they hold in the
 * columns both sides share, so neither an inserted row nor an inserted column marks every cell
 * after it changed. Columns that differ pair when they hold mostly the same values, rows when most
 * of their cells match. */
export function compareSheets(old: BookSheet | null, next: BookSheet | null, mode: CompareMode): SheetDiff {
  const [oldRows, newRows] = [filledRows(old), filledRows(next)]
  const [oldColumns, newColumns] = [filledColumns(old), filledColumns(next)]
  const aligned = Math.max(oldRows.length, newRows.length) * Math.max(oldColumns.length, newColumns.length) <= MAX_ALIGNED_CELLS
  let rows: Line[]
  let columns: Line[]
  if (aligned) {
    const [oldValues, newValues] = [columnValues(old, oldColumns), columnValues(next, newColumns)]
    const [oldSets, newSets] = [oldValues.map(sampled), newValues.map(sampled)]
    columns = lines(alignLines(oldValues.map(signature), newValues.map(signature), (oldIndex, newIndex) => mostlyShared(oldSets[oldIndex], newSets[newIndex])), oldColumns, newColumns)
    const shared = columns.filter(line => line.old !== null && line.new !== null)
    const [oldCells, newCells] = [rowCells(old, oldRows, shared.map(line => line.old!)), rowCells(next, newRows, shared.map(line => line.new!))]
    rows = lines(alignLines(oldCells.map(cells => cells.join(FIELD)), newCells.map(cells => cells.join(FIELD)), (oldIndex, newIndex) => mostlyMatch(oldCells[oldIndex], newCells[newIndex])), oldRows, newRows)
  } else {
    rows = byAddress([...oldRows, ...newRows], old !== null, next !== null)
    columns = byAddress([...oldColumns, ...newColumns], old !== null, next !== null)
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
      else if (before?.style !== after?.style && (before?.input ?? "") === (after?.input ?? "") && sameValue(before, after)) {
        formatted++
        rect = rect ? { top: Math.min(rect.top, at.row), left: Math.min(rect.left, at.column), bottom: Math.max(rect.bottom, at.row), right: Math.max(rect.right, at.column) } : { top: at.row, left: at.column, bottom: at.row, right: at.column }
      }
    }
  }
  return { old, new: next, aligned, rows, columns, cells, formats: rect ? { sheet, count: formatted, range: rectAddress(rect) } : null }
}

/** Whether `before` and `after` hold the same value of the same type. */
const sameValue = (before: BookCell | undefined, after: BookCell | undefined) => before?.type === after?.type && (before?.value ?? "") === (after?.value ?? "")

/** How `before` became `after` under `mode`, or null when it did not change. A value counts as
 * changed by the type and exact value of what the cell holds, not by what its format shows, so a
 * new format changes no value, and a result that moved past the digits shown, or text that took
 * the place of a logical value it reads as, does. */
function cellChange(before: BookCell | undefined, after: BookCell | undefined, mode: CompareMode): Omit<DiffCell, "sheet" | "cell" | "row" | "column"> | null {
  const was = { input: before?.input ?? "", shown: before?.shown ?? "", value: before?.value ?? "" }
  const is = { input: after?.input ?? "", shown: after?.shown ?? "", value: after?.value ?? "" }
  const retyped = was.input !== is.input
  const recomputed = !sameValue(before, after)
  if (mode === "formulas" ? !retyped : mode === "values" ? !recomputed : !retyped && !recomputed) return null
  const formula = was.input.startsWith(FORMULA) || is.input.startsWith(FORMULA)
  const [shownBefore, shownAfter] = !recomputed || was.shown !== is.shown ? [was.shown, is.shown]
    : was.value !== is.value ? [was.value, is.value]
    : [typed(was.value, before?.type), typed(is.value, after?.type)]
  return {
    kind: retyped ? "content" : "value",
    recomputed,
    change: !was.input && !was.value ? "added" : !is.input && !is.value ? "removed" : "changed",
    before: { input: was.input, shown: shownBefore },
    after: { input: is.input, value: shownAfter },
    values: formula && recomputed ? { before: shownBefore, after: shownAfter } : null,
  }
}

/** `value` with the type it holds, for one that reads as a value of another type. */
const typed = (value: string, type: ValueType | undefined) => type ? `${value} (${type})` : value

/** What each of `numbers`, the columns `sheet` fills, types, top to bottom, by row. */
function columnValues(sheet: BookSheet | null, numbers: readonly number[]): [number, string][][] {
  const at = new Map(numbers.map((column, index) => [column, index]))
  const columns = numbers.map((): [number, string][] => [])
  for (const [row, cells] of [...sheet?.rows ?? []].sort(([a], [b]) => a - b))
    for (const [column, cell] of cells) columns[at.get(column)!].push([row, cell.input])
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

/** What each of `numbers`, the rows `sheet` fills, types in `columns`, in order. */
function rowCells(sheet: BookSheet | null, numbers: readonly number[], columns: readonly number[]): string[][] {
  return numbers.map(row => {
    const cells = sheet?.rows.get(row)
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

/** Aligned indexes into `oldNumbers` and `newNumbers` as the lines they stand for. */
function lines(pairs: Pair[], oldNumbers: readonly number[], newNumbers: readonly number[]): Line[] {
  return pairs.map(pair => ({ old: pair.old === null ? null : oldNumbers[pair.old], new: pair.new === null ? null : newNumbers[pair.new] }))
}

/** Each line any side holds, once, in order, the same number on every side the sheet is on. */
function byAddress(numbers: number[], hasOld: boolean, hasNew: boolean): Line[] {
  return [...new Set(numbers)].sort((a, b) => a - b).map(number => ({ old: hasOld ? number : null, new: hasNew ? number : null }))
}
