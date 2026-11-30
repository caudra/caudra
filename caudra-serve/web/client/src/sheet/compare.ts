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
/** What a run of empty lines aligns as, before how many there are. */
const GAP = "\u0001"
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

/** A row or column of the aligned grid, by its number on each side, null on the side that lacks
 * it; or, with `count`, a run of that many empty ones from those numbers on. */
export type Line = { old: number | null; new: number | null; count?: number }
/** A line a sheet fills, or, with a `gap`, the run of that many empty lines from `number` on. */
type Run = { number: number; gap: number }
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

/** How many of `lines` a sheet in both workbooks gained and lost, every empty one in a run counted. */
export function insertedAndDeleted(lines: readonly Line[]): { inserted: number; deleted: number } {
  let [inserted, deleted] = [0, 0]
  for (const line of lines) {
    if (line.old === null) inserted += line.count ?? 1
    else if (line.new === null) deleted += line.count ?? 1
  }
  return { inserted, deleted }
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
    const [oldColumnRuns, newColumnRuns] = [runs(oldColumns), runs(newColumns)]
    const [oldValues, newValues] = [columnValues(old, oldColumnRuns), columnValues(next, newColumnRuns)]
    const [oldSets, newSets] = [oldValues.map(sampled), newValues.map(sampled)]
    columns = lines(alignLines(texts(oldColumnRuns, oldValues.map(signature)), texts(newColumnRuns, newValues.map(signature)),
      alike(oldColumnRuns, newColumnRuns, (oldIndex, newIndex) => mostlyShared(oldSets[oldIndex], newSets[newIndex]))), oldColumnRuns, newColumnRuns)
    const shared = columns.filter(line => line.old !== null && line.new !== null && line.count === undefined)
    const [oldRowRuns, newRowRuns] = [runs(oldRows), runs(newRows)]
    const [oldCells, newCells] = [rowCells(old, oldRowRuns, shared.map(line => line.old!)), rowCells(next, newRowRuns, shared.map(line => line.new!))]
    rows = lines(alignLines(texts(oldRowRuns, oldCells.map(cells => cells.join(FIELD))), texts(newRowRuns, newCells.map(cells => cells.join(FIELD))),
      alike(oldRowRuns, newRowRuns, (oldIndex, newIndex) => mostlyMatch(oldCells[oldIndex], newCells[newIndex]))), oldRowRuns, newRowRuns)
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

/** `numbers`, the lines a sheet fills in order, each after the run of empty lines before it. */
function runs(numbers: readonly number[]): Run[] {
  const found: Run[] = []
  let next = 1
  for (const number of numbers) {
    if (number > next) found.push({ number: next, gap: number - next })
    found.push({ number, gap: 0 })
    next = number + 1
  }
  return found
}

/** What each of `runs` aligns by: a gap by how many empty lines it holds, a filled line by `filled`. */
const texts = (runs: readonly Run[], filled: readonly string[]) => runs.map((run, index) => run.gap ? `${GAP}${run.gap}` : filled[index])

/** Whether the runs at two indexes pair as one changed: two gaps always, a gap and a filled line
 * never, and two filled lines when `filled` says so. */
const alike = (old: readonly Run[], next: readonly Run[], filled: (oldIndex: number, newIndex: number) => boolean) => (oldIndex: number, newIndex: number) =>
  old[oldIndex].gap || next[newIndex].gap ? !!old[oldIndex].gap && !!next[newIndex].gap : filled(oldIndex, newIndex)

/** What each of `runs`, the columns `sheet` fills and the gaps between them, types, top to bottom,
 * by row: nothing for a gap. */
function columnValues(sheet: BookSheet | null, runs: readonly Run[]): [number, string][][] {
  const at = new Map(runs.flatMap((run, index) => run.gap ? [] : [[run.number, index] as const]))
  const columns = runs.map((): [number, string][] => [])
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

/** What each of `runs`, the rows `sheet` fills and the gaps between them, types in `columns`, in
 * order: nothing for a gap. */
function rowCells(sheet: BookSheet | null, runs: readonly Run[], columns: readonly number[]): string[][] {
  return runs.map(({ number, gap }) => {
    const cells = gap ? undefined : sheet?.rows.get(number)
    return cells ? columns.map(column => cells.get(column)?.input ?? "") : []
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

/** Aligned indexes into `oldRuns` and `newRuns` as the lines they stand for. Two gaps paired share
 * as many empty lines as both hold, and the rest of the longer one stands deleted or inserted. */
function lines(pairs: Pair[], oldRuns: readonly Run[], newRuns: readonly Run[]): Line[] {
  return pairs.flatMap(pair => {
    const [before, after] = [pair.old === null ? null : oldRuns[pair.old], pair.new === null ? null : newRuns[pair.new]]
    const alone = (run: Run, side: "old" | "new"): Line => ({ old: side === "old" ? run.number : null, new: side === "new" ? run.number : null, ...run.gap ? { count: run.gap } : {} })
    if (!before) return [alone(after!, "new")]
    if (!after) return [alone(before, "old")]
    if (!before.gap && !after.gap) return [{ old: before.number, new: after.number }]
    if (!before.gap || !after.gap) return [alone(before, "old"), alone(after, "new")]
    const both = Math.min(before.gap, after.gap)
    return [
      { old: before.number, new: after.number, count: both },
      ...before.gap > both ? [{ old: before.number + both, new: null, count: before.gap - both }] : [],
      ...after.gap > both ? [{ old: null, new: after.number + both, count: after.gap - both }] : [],
    ]
  })
}

/** Each line any side holds, once, in order, the same number on every side the sheet is on. */
function byAddress(numbers: number[], hasOld: boolean, hasNew: boolean): Line[] {
  return [...new Set(numbers)].sort((a, b) => a - b).map(number => ({ old: hasOld ? number : null, new: hasNew ? number : null }))
}
