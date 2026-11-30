import { useMemo, useState } from "react"

import { sideBytes, SIDES } from "#web/binary/source"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { mediaRequest } from "#web/media/client"
import { CellRow } from "#web/media/sheet-changes"
import { compiledEngine } from "#web/media/sheet-instance"
import { EMPTY_CELL, formatLine, moreCells, SHOWN_WITHOUT, VALUE } from "#web/media/sheet-words"
import { columnName, convertWorkbook, sheetAddress } from "@/media/sheet"
import { MAX_CHANGE_ROWS } from "@/sheet/changes"
import { COMPARE_MODES, insertedAndDeleted, narrowed, sheetName, type BookCell, type CellChange, type CompareMode, type DiffCell, type Line, type SheetDiff } from "@/sheet/compare"
import type { Sides, VisualKind, VisualProps } from "./kind"
import { visualPane } from "./pane"
import type { SheetCompareRequest } from "./sheet.worker"

export const COMPARE_LABELS: Record<CompareMode, string> = { both: "Both", formulas: "Formulas", values: "Values" }
export const LAYOUT_LABELS = { grid: "Grid", list: "Changes only" }
export const CHANGE_LABELS: Record<CellChange, string> = { added: "Added", removed: "Removed", changed: "Changed" }
export const BY_ADDRESS = "This sheet is too large to line up moved rows and columns, so its cells compare by address."
export const NO_CELL_CHANGES = "No cells changed."
export const SHEET_ADDED = "added"
export const SHEET_REMOVED = "removed"
export const renamedFrom = (name: string) => `renamed from ${name}`
export const EARLIER_ROWS = "Earlier rows"
export const LATER_ROWS = "Later rows"
export const EARLIER_COLUMNS = "Earlier columns"
export const LATER_COLUMNS = "Later columns"
export const BEFORE = "Before"
export const AFTER = "After"
export const shownRows = (first: number, last: number, total: number) => `Rows ${first}–${last} of ${total}`
export const shownColumns = (first: number, last: number, total: number) => `Columns ${first}–${last} of ${total}`
/** What a sheet in both workbooks gained and lost of `noun`s, or nothing when it kept them all. */
export function linesChanged(noun: string, { inserted, deleted }: { inserted: number; deleted: number }): string | null {
  const said = [[inserted, "inserted"], [deleted, "deleted"]].flatMap(([count, how]) => count ? [`${count.toLocaleString("en-US")} ${noun}${count === 1 ? "" : "s"} ${how}`] : [])
  return said.length ? said.join(", ") : null
}
export const NOT_COMPARED = "The workbooks could not be compared."
/** How long a comparison runs before its worker is ended. */
export const COMPARE_DEADLINE_MS = 60_000
export const COMPARED_TOO_LONG = `Comparing the workbooks took longer than ${COMPARE_DEADLINE_MS / 1000} seconds.`
/** The rows and columns of the aligned grid drawn at once. */
const WINDOW_ROWS = 200
const WINDOW_COLUMNS = 50
/** The rows above a cell picked from the list that the grid keeps in view. */
const ROWS_ABOVE = 5
const COLUMNS_BEFORE = 2
const LANGUAGE = "en"
const MARKS: Record<CellChange, string> = { added: "+", removed: "−", changed: "~" }
const CHANGE_STYLES: Record<CellChange, string> = {
  added: "bg-emerald-500/15",
  removed: "bg-red-500/15 line-through",
  changed: "bg-amber-500/20",
}
const INSERTED = "bg-emerald-500/10"
const DELETED = "bg-red-500/10 text-muted-foreground line-through"
/** Toolbar-sized options whose hit area still reaches 44px on a coarse pointer. */
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"
const HEADING = "sticky bg-muted px-2 py-0.5 text-center font-normal text-muted-foreground"
const CELL = "max-w-48 truncate border px-1.5 py-0.5 text-left font-normal whitespace-pre focus-visible:outline-2 focus-visible:outline-ring"
const NOTE = "px-3 py-1 text-xs text-muted-foreground"

type Layout = keyof typeof LAYOUT_LABELS
/** A workbook side as the server converted it: the engine's encoding of it, and why the engine
 * reads a copy, or what it leaves out, each empty when it does not apply. */
export type SheetSide = { bytes: Uint8Array; readOnly: string; dropped: string }

const compared = new WeakMap<Sides<SheetSide>, Promise<SheetDiff[]>>()

/** Every change between `sides`, read and compared in a worker of its own so the page never waits
 * on the engine, once for each pair of sides. `signal` ends the worker while it runs. */
function comparedSides(sides: Sides<SheetSide>, signal: AbortSignal): Promise<SheetDiff[]> {
  const known = compared.get(sides)
  if (known) return known
  const running = (async () => {
    const module = await compiledEngine()
    signal.throwIfAborted()
    const request: SheetCompareRequest = { module, old: sides.old?.bytes ?? null, next: sides.new?.bytes ?? null, language: LANGUAGE }
    return answered(new Worker(new URL("./sheet.worker.ts", import.meta.url), { type: "module" }), request, signal)
  })()
  const forget = () => {
    if (compared.get(sides) === running) compared.delete(sides)
  }
  compared.set(sides, running)
  signal.addEventListener("abort", forget, { once: true })
  running.then(() => signal.removeEventListener("abort", forget), forget)
  return running
}

/** What `worker` answers `request`, ended once it answers, `signal` aborts, or
 * `COMPARE_DEADLINE_MS` passes. */
export async function answered(worker: Worker, request: SheetCompareRequest, signal: AbortSignal): Promise<SheetDiff[]> {
  let deadline: ReturnType<typeof setTimeout> | undefined
  try {
    return await new Promise<SheetDiff[]>((resolve, reject) => {
      signal.addEventListener("abort", () => reject(signal.reason), { once: true })
      deadline = setTimeout(() => reject(new Error(COMPARED_TOO_LONG)), COMPARE_DEADLINE_MS)
      worker.onmessage = ({ data }: MessageEvent<{ diffs: SheetDiff[] } | { error: string }>) => "diffs" in data ? resolve(data.diffs) : reject(new Error(data.error))
      worker.onerror = event => reject(new Error(event.message || NOT_COMPARED))
      worker.postMessage(request)
    })
  } finally {
    clearTimeout(deadline)
    worker.terminate()
  }
}

export const sheetKind: VisualKind<SheetSide, SheetDiff[], CompareMode> = {
  async load(source, side, signal) {
    return convertWorkbook(await sideBytes(source, side, signal), mediaRequest, signal)
  },
  options: "both",
  async compare(sides, mode, signal) {
    return narrowed(await comparedSides(sides, signal), mode)
  },
  View: SheetDiffView,
}

export const WorkbookDiff = visualPane(sheetKind)

/** The rows and columns a sheet in both workbooks gained and lost. */
function lineChanges(diff: SheetDiff): string[] {
  if (!diff.old || !diff.new) return []
  return [linesChanged("row", insertedAndDeleted(diff.rows)), linesChanged("column", insertedAndDeleted(diff.columns))].filter(said => said !== null)
}
/** How many empty lines a sheet in both workbooks gained or lost, which no changed cell counts. */
const emptyLines = (diff: SheetDiff) => !diff.old || !diff.new ? 0
  : [...diff.rows, ...diff.columns].reduce((sum, line) => sum + (line.count !== undefined && (line.old === null || line.new === null) ? line.count : 0), 0)
const changeCount = (diff: SheetDiff) => diff.cells.length + (diff.formats?.count ?? 0) + emptyLines(diff)
/** Where a changed cell sits in the aligned grid: unlike its address, which an old and a new cell
 * may share, no two changes share it. */
const place = (row: number, column: number) => `${row}:${column}`
const placeOf = (cell: DiffCell) => place(cell.row, cell.column)

/** What became of a sheet as a whole, or nothing for one in both workbooks under one name. */
function sheetChange(diff: SheetDiff): string | null {
  if (!diff.old) return SHEET_ADDED
  if (!diff.new) return SHEET_REMOVED
  return diff.old.name === diff.new.name ? null : renamedFrom(diff.old.name)
}

/** The sheets compared, one at a time: the new sheet's grid, or the old one's for a removed sheet,
 * with added, removed and changed cells marked, inserted and deleted rows and columns as bands, and
 * the cell in focus before and after; or its changes alone, as a list. */
export function SheetDiffView({ sides, changes, options: mode, setOptions }: VisualProps<SheetSide, SheetDiff[], CompareMode>) {
  const [tab, setTab] = useState(0)
  const [layout, setLayout] = useState<Layout>("grid")
  const [focused, setFocused] = useState<string | null>(null)
  const [start, setStart] = useState({ row: 0, column: 0 })
  const index = Math.min(tab, changes.length - 1)
  const diff = changes[index]
  const notices = [...new Set(SIDES.flatMap(side => {
    const read = sides[side]
    return read ? [read.readOnly, read.dropped && `${SHOWN_WITHOUT} ${read.dropped}`] : []
  }).filter(notice => !!notice))]
  const byPlace = useMemo(() => new Map(diff?.cells.map(cell => [placeOf(cell), cell]) ?? []), [diff])
  if (!diff) return <p role="status" className={NOTE}>{NO_CELL_CHANGES}</p>
  const shown = focused === null ? null : byPlace.get(focused) ?? null

  const pick = (cell: DiffCell) => {
    setStart({ row: Math.max(0, cell.row - ROWS_ABOVE), column: Math.max(0, cell.column - COLUMNS_BEFORE) })
    setFocused(placeOf(cell))
    setLayout("grid")
  }
  const open = (next: number) => {
    setTab(next)
    setFocused(null)
    setStart({ row: 0, column: 0 })
  }

  return <div className="flex min-h-0 flex-1 flex-col" data-testid="sheet-diff">
    <div className="flex flex-wrap items-center gap-2 border-b px-3 py-1">
      <ToggleGroup type="single" role="radiogroup" aria-label="Cell changes" variant="outline" size="sm" spacing={0} value={mode}
        onValueChange={value => { if (value) setOptions(value as CompareMode) }}>
        {COMPARE_MODES.map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{COMPARE_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>
      <ToggleGroup type="single" role="radiogroup" aria-label="Sheet layout" variant="outline" size="sm" spacing={0} value={layout}
        onValueChange={value => { if (value) setLayout(value as Layout) }}>
        {(Object.keys(LAYOUT_LABELS) as Layout[]).map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{LAYOUT_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>
    </div>
    {notices.map(notice => <p key={notice} className={NOTE}>{notice}</p>)}
    <div role="tablist" aria-label="Sheets" className="flex flex-wrap gap-1 border-b px-2 py-1">
      {changes.map((sheet, at) => {
        const change = sheetChange(sheet)
        return <button key={`${sheet.old?.name}\n${sheet.new?.name}`} type="button" role="tab" aria-selected={at === index} onClick={() => open(at)}
          className={`media-action ${at === index ? "bg-accent" : ""} ${!sheet.new ? "line-through" : ""}`}>
          {sheetName(sheet)}{change && <span className="text-muted-foreground"> ({change})</span>} <span className="tabular-nums text-muted-foreground">{changeCount(sheet)}</span>
        </button>
      })}
    </div>
    {!diff.aligned && <p className={NOTE}>{BY_ADDRESS}</p>}
    {lineChanges(diff).map(said => <p key={said} className={NOTE}>{said}</p>)}
    {diff.formats && <p className={NOTE}>{formatLine(diff.formats.count, sheetAddress(diff.formats.sheet, diff.formats.range))}</p>}
    {layout === "list" ? <ChangeList diff={diff} pick={pick} /> : <div className="flex min-h-0 flex-1 flex-col gap-2 md:flex-row">
      <Grid diff={diff} start={start} setStart={setStart} focus={cell => setFocused(placeOf(cell))} />
      <CellPanel cell={shown} />
    </div>}
  </div>
}

function ChangeList({ diff, pick }: { diff: SheetDiff; pick: (cell: DiffCell) => void }) {
  const listed = diff.cells.slice(0, MAX_CHANGE_ROWS)
  return <ol aria-label={LAYOUT_LABELS.list} className="flex flex-col overflow-auto p-1 text-xs">
    {listed.map(cell => <CellRow key={placeOf(cell)} cell={cell} select={() => pick(cell)} />)}
    {diff.cells.length > listed.length && <li className="px-2 py-1 text-muted-foreground">{moreCells(diff.cells.length - listed.length)}</li>}
    {diff.cells.length === 0 && <li className="px-2 py-1 text-muted-foreground">{NO_CELL_CHANGES}</li>}
  </ol>
}

/** A line's number, or the first and last of a run of empty ones, on the new side, else the old
 * one, after its old number when it moved. */
function lineName(line: Line, name: (number: number) => string): string {
  const named = (first: number) => line.count && line.count > 1 ? `${name(first)}–${name(first + line.count - 1)}` : name(first)
  if (line.new === null) return named(line.old!)
  return line.old === null || line.old === line.new ? named(line.new) : `${named(line.old)}→${named(line.new)}`
}
const lineStyle = (line: Line) => line.old === null ? INSERTED : line.new === null ? DELETED : ""
const lineMark = (line: Line) => line.old === null ? MARKS.added : line.new === null ? MARKS.removed : ""

/** A window of the aligned grid, `start` at its top left. */
function Grid({ diff, start, setStart, focus }: { diff: SheetDiff; start: { row: number; column: number }; setStart: (start: { row: number; column: number }) => void; focus: (cell: DiffCell) => void }) {
  const changed = useMemo(() => new Map(diff.cells.map(cell => [placeOf(cell), cell])), [diff])
  const rows = diff.rows.slice(start.row, start.row + WINDOW_ROWS)
  const columns = diff.columns.slice(start.column, start.column + WINDOW_COLUMNS)
  const shownCell = (row: Line, column: Line): BookCell | undefined =>
    row.new !== null && column.new !== null ? diff.new?.rows.get(row.new)?.get(column.new) : row.old !== null && column.old !== null ? diff.old?.rows.get(row.old)?.get(column.old) : undefined
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col">
    <div className="min-h-0 flex-1 overflow-auto">
      <table className="border-collapse text-xs" aria-label={sheetName(diff)}>
        <thead><tr>
          <th className={`${HEADING} top-0 left-0 z-20`} />
          {columns.map((column, offset) => <th key={offset} scope="col" className={`${HEADING} top-0 z-10 ${lineStyle(column)}`}>{lineMark(column)}{lineName(column, columnName)}</th>)}
        </tr></thead>
        <tbody>
          {rows.map((row, rowOffset) => <tr key={rowOffset} className={lineStyle(row)}>
            <th scope="row" className={`${HEADING} left-0 z-10 tabular-nums ${lineStyle(row)}`}>{lineMark(row)}{lineName(row, String)}</th>
            {columns.map((column, columnOffset) => {
              const cell = changed.get(place(start.row + rowOffset, start.column + columnOffset))
              const text = cell ? (cell.change === "removed" ? cell.before.shown : String(cell.after.value)) : shownCell(row, column)?.shown ?? ""
              return <td key={columnOffset} tabIndex={cell ? 0 : undefined} onFocus={() => cell && focus(cell)} onMouseEnter={() => cell && focus(cell)}
                aria-label={cell ? `${cell.cell} ${CHANGE_LABELS[cell.change]}: ${text}` : undefined}
                className={`${CELL} ${cell ? CHANGE_STYLES[cell.change] : lineStyle(column)}`}>
                {cell && <span aria-hidden className="mr-0.5 font-mono text-muted-foreground">{MARKS[cell.change]}</span>}{text}
              </td>
            })}
          </tr>)}
        </tbody>
      </table>
    </div>
    <Pager at={start.row} total={diff.rows.length} size={WINDOW_ROWS} earlier={EARLIER_ROWS} later={LATER_ROWS} shown={shownRows}
      move={row => setStart({ ...start, row })} />
    <Pager at={start.column} total={diff.columns.length} size={WINDOW_COLUMNS} earlier={EARLIER_COLUMNS} later={LATER_COLUMNS} shown={shownColumns}
      move={column => setStart({ ...start, column })} />
  </div>
}

type PagerProps = {
  at: number
  total: number
  size: number
  earlier: string
  later: string
  shown: (first: number, last: number, total: number) => string
  move: (at: number) => void
}

/** Steps a window of `size` lines starting `at` through `total`, when they do not all fit in one. */
function Pager({ at, total, size, earlier, later, shown, move }: PagerProps) {
  if (total <= size) return null
  return <div className="flex items-center gap-2 border-t px-2 py-1 text-xs">
    <button type="button" className="media-action" disabled={at === 0} onClick={() => move(Math.max(0, at - size))}>{earlier}</button>
    <span className="text-muted-foreground">{shown(at + 1, Math.min(at + size, total), total)}</span>
    <button type="button" className="media-action" disabled={at + size >= total} onClick={() => move(at + size)}>{later}</button>
  </div>
}

/** The cell in focus as it was and as it is: what was typed in it, and what it showed. */
function CellPanel({ cell }: { cell: DiffCell | null }) {
  if (!cell) return null
  return <aside aria-label={cell.cell} className="flex shrink-0 flex-col gap-1 border-t p-2 text-xs md:w-64 md:border-t-0 md:border-l">
    <p className="font-mono">{sheetAddress(cell.sheet, cell.cell)} <span className="text-muted-foreground">{CHANGE_LABELS[cell.change]}</span></p>
    <CellSide label={BEFORE} input={cell.before.input} shown={cell.before.shown} />
    <CellSide label={AFTER} input={cell.after.input} shown={String(cell.after.value)} />
  </aside>
}

function CellSide({ label, input, shown }: { label: string; input: string; shown: string }) {
  return <dl className="grid grid-cols-[auto_1fr] gap-x-2">
    <dt className="text-muted-foreground">{label}</dt>
    <dd className="font-mono break-words">{input || <em className="text-muted-foreground">{EMPTY_CELL}</em>}</dd>
    {input !== shown && <>
      <dt className="text-muted-foreground">{VALUE}</dt>
      <dd className="break-words">{shown || <em className="text-muted-foreground">{EMPTY_CELL}</em>}</dd>
    </>}
  </dl>
}
