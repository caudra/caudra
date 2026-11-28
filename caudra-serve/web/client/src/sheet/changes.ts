import { toolOutputSchema, type ToolOutput } from "@/acp/structured"
import type { Turn } from "@/chat/turns"
import type { ChatSession, ToolItem } from "@/chat/types"
import { nodeOf } from "@/lib/node"
import type { SheetCell, SheetOutput } from "@/media/schema"
import { cellAt, rectAddress, type CellRect } from "@/media/sheet"
import type { SheetFile } from "./editing"

/** The most changed cells a turn's list names one by one. It counts the rest. */
export const MAX_CHANGE_ROWS = 200
const MAX_DEPTH = 8
const FORMULA = "="
const PERCENT = "%"
const PERCENT_SCALE = 100
const NOT_NUMERIC = /[^\d.eE+-]/g
const NEGATIVE = /^\s*\(.*\)\s*$/
const DECIMALS = /\.(\d+)/
const KEY_SEPARATOR = "\n"
const NO_OUTPUTS: readonly SheetOutput[] = []
const READS: ReadonlySet<SheetOutput["action"]> = new Set(["open", "read"])
const RECOMPUTING: ReadonlySet<SheetCell["kind"]> = new Set(["content", "value"])
const EMPTY_CELL: CellBefore = { input: "", shown: "" }

/** The workbook writes each tool call reported, read once per version of the call. */
const reported = new WeakMap<ToolItem, readonly SheetOutput[]>()
/** The turn of each session that wrote a workbook, by path and version, read once per version of
 * the session, so a store change in one session leaves the others unread. */
const sessionTurns = new WeakMap<ChatSession, Map<string, TurnWrites | null>>()

export type CellBefore = NonNullable<SheetCell["before"]>
export type CellAfter = Pick<SheetCell, "input" | "value" | "error">

/** One turn's writes to a workbook: the session and turn, when the turn ended, or started while it
 * runs, where this page saw it, and what each `sheet` call of the turn that wrote the workbook
 * reported, in the order they ran. */
export interface TurnWrites {
  session: string
  turn: string
  at: number | null
  outputs: readonly SheetOutput[]
}

/** One cell a turn changed, as it was before the turn first changed it and after the turn last did.
 * `values` holds the value a formula involved showed before and computes after, where they differ. */
export interface ChangedCell {
  sheet: string
  cell: string
  kind: "content" | "value"
  before: CellBefore
  after: CellAfter
  values: { before: string; after: string } | null
}

/** The cells of one sheet whose formatting alone changed: how many, and the block around them. */
export interface FormatChange {
  sheet: string
  count: number
  range: string
}

/** What a turn did to a workbook, cell by cell: the cells whose content or value changed, in the
 * order it first changed them, at most a limit, the formatting changes per sheet, and how many
 * changed cells the list leaves out. */
export interface TurnChanges {
  cells: ChangedCell[]
  formats: FormatChange[]
  more: number
}

/** The turn whose writes a view of `file` lists. With `version`, the turn of the call that left
 * that version, up to that call. Else the latest turn of the session `preferred` that wrote the
 * file, or, while it wrote none, the latest of any session on the file's node. Null when no loaded
 * turn wrote it. */
export function writingTurn(
  sessions: Readonly<Record<string, ChatSession>>,
  file: SheetFile,
  preferred: string | null,
  version: string | null
): TurnWrites | null {
  const node = nodeOf(file)
  const own = preferred === null ? undefined : sessions[preferred]
  const mine = own?.node === node ? [own] : []
  const others = Object.values(sessions).filter((session) => session !== own && session.node === node)
  if (version !== null) {
    for (const session of [...mine, ...others]) {
      const found = sessionTurn(session, file.path, version)
      if (found !== null) return found
    }
    return null
  }
  const ownLatest = mine.length ? sessionTurn(mine[0], file.path, null) : null
  if (ownLatest !== null) return ownLatest
  let latest: TurnWrites | null = null
  for (const session of others) {
    const found = sessionTurn(session, file.path, null)
    if (found !== null && (latest === null || (found.at ?? 0) > (latest.at ?? 0))) latest = found
  }
  return latest
}

/** The turn of `session` that wrote `path` and left `version`, or, with null, its latest that wrote it. */
function sessionTurn(session: ChatSession, path: string, version: string | null): TurnWrites | null {
  const key = `${path}${KEY_SEPARATOR}${version ?? ""}`
  let known = sessionTurns.get(session)
  if (known === undefined) sessionTurns.set(session, (known = new Map()))
  if (!known.has(key)) known.set(key, version === null ? latestTurn(session, path) : versionTurn(session, path, version))
  return known.get(key) ?? null
}

function latestTurn(session: ChatSession, path: string): TurnWrites | null {
  const { order, byId } = session.turns
  for (let index = order.length - 1; index >= 0; index--) {
    const turn = byId[order[index]]
    const outputs = turnOutputs(session, turn, path)
    if (outputs.length) return turnWrites(session, turn, outputs)
  }
  return null
}

function versionTurn(session: ChatSession, path: string, version: string): TurnWrites | null {
  const { order, byId } = session.turns
  for (let index = order.length - 1; index >= 0; index--) {
    const turn = byId[order[index]]
    const outputs = turnOutputs(session, turn, path)
    const call = outputs.findLastIndex((output) => output.media.sha256 === version)
    if (call >= 0) return turnWrites(session, turn, outputs.slice(0, call + 1))
  }
  return null
}

function turnWrites(session: ChatSession, turn: Turn, outputs: SheetOutput[]): TurnWrites {
  return { session: session.id, turn: turn.id, at: turn.endedAt ?? turn.startedAt, outputs }
}

function turnOutputs({ entities }: ChatSession, turn: Turn, path: string): SheetOutput[] {
  return turn.items.flatMap((key) => {
    const item = entities[key]
    return item?.type === "tool" ? itemWrites(item).filter((output) => output.path === path) : []
  })
}

function itemWrites(item: ToolItem): readonly SheetOutput[] {
  const known = reported.get(item)
  if (known !== undefined) return known
  const output = item.call.structured?.output
  const writes = output === undefined || "deferred" in output ? NO_OUTPUTS : writesIn(output, 0)
  reported.set(item, writes)
  return writes
}

/** The `sheet` outputs in `output` that wrote a workbook, in the order their calls ran, inside `code`
 * snippets and batches. */
function writesIn(output: ToolOutput, depth: number): SheetOutput[] {
  if (depth > MAX_DEPTH) return []
  const nested = (value: unknown) => {
    const parsed = toolOutputSchema.safeParse(value)
    return parsed.success ? writesIn(parsed.data, depth + 1) : []
  }
  if ("Sheet" in output) return READS.has(output.Sheet.action) ? [] : [output.Sheet]
  if ("Code" in output) return (output.Code.calls ?? []).flatMap((call) => nested(call.hosted?.output))
  if ("Batch" in output) return output.Batch.entries.flatMap((entry) => nested(entry.output))
  return []
}

/** What `outputs` did, folded cell by cell: each cell from what it held before its first change to
 * what it held after its last. A cell that ends as it started is left out, and one whose formatting
 * alone changed counts toward its sheet's formatting change. The list holds at most `limit` cells,
 * and `more` counts the rest with the changes the outputs counted without listing. */
export function foldChanges(outputs: readonly SheetOutput[], limit = MAX_CHANGE_ROWS): TurnChanges {
  const folded = new Map<string, { first: SheetCell; last: SheetCell; kinds: Set<SheetCell["kind"]> }>()
  let unlisted = 0
  for (const output of outputs) {
    unlisted += output.more ?? 0
    for (const cell of output.changed ?? []) {
      const key = `${cell.sheet}${KEY_SEPARATOR}${cell.cell}`
      const known = folded.get(key)
      if (known === undefined) folded.set(key, { first: cell, last: cell, kinds: new Set([cell.kind]) })
      else {
        known.last = cell
        known.kinds.add(cell.kind)
      }
    }
  }
  const cells: ChangedCell[] = []
  const formats = new Map<string, { count: number; rect: CellRect }>()
  for (const { first, last, kinds } of folded.values()) {
    const before = first.before ?? EMPTY_CELL
    const { input, value, error } = last
    const after: CellAfter = error === undefined ? { input, value } : { input, value, error }
    const retyped = before.input !== after.input
    const formula = before.input.startsWith(FORMULA) || after.input.startsWith(FORMULA)
    const recomputed = formula && [...kinds].some((kind) => RECOMPUTING.has(kind)) && !sameValue(before.shown, after)
    if (retyped || recomputed)
      cells.push({ sheet: last.sheet, cell: last.cell, kind: retyped ? "content" : "value", before, after, values: recomputed ? { before: before.shown, after: valueText(after) } : null })
    else if (kinds.has("format")) addFormat(formats, last)
  }
  return {
    cells: cells.slice(0, limit),
    formats: [...formats].map(([sheet, { count, rect }]) => ({ sheet, count, range: rectAddress(rect) })),
    more: Math.max(0, cells.length - limit) + unlisted,
  }
}

function addFormat(formats: Map<string, { count: number; rect: CellRect }>, { sheet, cell }: SheetCell) {
  const at = cellAt(cell)
  if (at === null) return
  const { row, column } = at
  const known = formats.get(sheet)
  if (known === undefined) {
    formats.set(sheet, { count: 1, rect: { top: row, left: column, bottom: row, right: column } })
    return
  }
  const { rect } = known
  known.count++
  known.rect = { top: Math.min(rect.top, row), left: Math.min(rect.left, column), bottom: Math.max(rect.bottom, row), right: Math.max(rect.right, column) }
}

/** What a cell computes to, as text: its error code, its number, `TRUE` or `FALSE`, its text, or
 * nothing for an empty value. */
export function valueText({ value, error }: Pick<SheetCell, "value" | "error">): string {
  if (error !== undefined) return error
  if (value === null) return ""
  if (typeof value === "boolean") return value ? "TRUE" : "FALSE"
  return String(value)
}

/** Whether the value `after` computes is the one `shown` showed in its format: the same text, or a
 * number that rounds to the one shown, read past grouping, currency, parentheses and percent signs. */
function sameValue(shown: string, after: CellAfter): boolean {
  const text = valueText(after)
  if (shown === text) return true
  if (typeof after.value !== "number" || after.error !== undefined) return false
  const digits = shown.replace(NOT_NUMERIC, "")
  const number = Number(digits)
  if (digits === "" || !Number.isFinite(number)) return false
  const scale = shown.includes(PERCENT) ? PERCENT_SCALE : 1
  const read = (NEGATIVE.test(shown) ? -number : number) / scale
  const places = DECIMALS.exec(digits)?.[1].length ?? 0
  return Math.abs(read - after.value) <= 10 ** -places / 2 / scale
}
