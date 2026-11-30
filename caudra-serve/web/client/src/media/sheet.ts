import { z } from "zod"

import { Refused, type Send } from "@/lib/api"
import { nodePrefix, type NodeId } from "@/lib/node"
import { resolvePath, within } from "@/lib/paths"
import { treeSchema } from "@/workbench/schema"
import type { FileSource, MediaSource, SheetMedia } from "./model"
import type { SheetPreview } from "./schema"
import { SESSION_FIELD, sourceUrl, type MediaWorktree } from "./source"

/** The sha256 of the `.xlsx` bytes a workbook reply converted. */
export const SHEET_HASH_HEADER = "x-caudra-sheet-hash"
/** The workbook's features the engine leaves out, such as `charts, pivot tables`, empty for none. */
export const SHEET_DROPPED_HEADER = "x-caudra-sheet-dropped"
/** Why a save of the workbook would be refused, form-encoded, empty when it would not. */
export const SHEET_SAVE_REFUSED_HEADER = "x-caudra-sheet-save-refused"
/** Why the workbook is a read-only copy, form-encoded, empty when it is not: what the copy holds as
 * values in place of formulas past what the browser's engine takes. */
export const SHEET_READ_ONLY_HEADER = "x-caudra-sheet-read-only"
/** How many cells' exact numbers follow the encoding in a converted workbook's body, each a record
 * of `NUMBER_RECORD_BYTES`: its sheet's index, row and column as little-endian 32-bit integers,
 * then the number's 64 bits. */
export const SHEET_NUMBERS_HEADER = "x-caudra-sheet-numbers"
export const NUMBER_RECORD_BYTES = 20
const NUMBERS_QUERY = "?numbers=true"
/** The query field naming the version a save replaces. Without it, a save makes a new file. */
export const EXPECTED_HASH_FIELD = "expected_hash"
/** A save refused because the file is no longer the version it replaces, or because the file holds
 * features the save would drop. */
export const SAVE_CONFLICTS: ReadonlySet<number> = new Set([412, 409])
const PATH_FIELD = "path"
/** The last part of the paths that read and save a workbook. */
export const SHEET_ROUTE = "/sheet"
/** Where a node converts `.xlsx` bytes the page holds, under its prefix. */
export const CONVERT_ROUTE = "/sheet/convert"
const TREE_ROUTE = "/tree"
const WRITE_ROUTE = "/write-bytes"
const READ_ROUTE = /\/read$/
const ENGINE_TYPE = "application/octet-stream"
const PUT = "PUT"
const POST = "POST"
const COPY = "copy"
const FOLDER_SEPARATOR = "/"
const EXTENSION_SEPARATOR = "."
const savedSchema = z.object({ hash: z.string() })
const NOT_FOUND = 404
const NO_REVISION_SHEET = "A workbook in a revision does not open in the viewer."
const LETTERS = 26
const FIRST_LETTER = "A".charCodeAt(0)
const FIRST_CELL = /^\$?([A-Za-z]+)\$?(\d+)/
const ONE_CELL = /^\$?([A-Za-z]{1,3})\$?([1-9]\d{0,6})$/
const PLAIN_SHEET_NAME = /^[A-Za-z_][\w.]*$/
const SHEET_RANGE = /^(?:(?:([A-Za-z_][\w.]*)|'((?:[^']|'')+)')!)?([^:]+)(?::([^:]+))?$/
const CELL_BREAKS = /[\t\r\n]+/g
/** What a form-encoded value writes for a space. */
const FORM_SPACE = "+"

/** Where a workbook is read from: the worktree its file paths resolve in, the node and instance,
 * and the root session that shows a stored version. */
export interface SheetTarget {
  tree: MediaWorktree | null
  node?: NodeId
  instance?: string
  session?: string
}

/** A workbook in the web engine's encoding, the hash of the `.xlsx` file it converted, the features
 * the engine left out of it, why a save of it would be refused, why it is a read-only copy, and the
 * records of the exact number each cell holds that a conversion asked for, each empty when it does
 * not apply. */
export interface Workbook {
  bytes: Uint8Array
  hash: string
  dropped: string
  saveRefused: string
  readOnly: string
  numbers: Uint8Array
}

/** A workbook file a view shows as it is on disk, which the view may save over. */
export interface LiveSheet {
  /** The worktree file the view loads and saves. */
  file: FileSource
  /** Its absolute path, which the agent's calls name. */
  path: string
  /** The hash of the file as the page last saw it, which changes whenever the file does; null
   * while the page has not seen it. */
  hash: string | null
}

/** Where the web engine reads the workbook `source` names: a stored version, or a worktree file. */
export function sheetUrl(source: MediaSource, target: SheetTarget): string {
  if (source.type === "revision") throw new Error(NO_REVISION_SHEET)
  if (source.type === "file") return fileRoute(source, target, SHEET_ROUTE)
  const { tree, node, instance, session } = target
  return rerouted(sourceUrl(source, tree, node, instance), (path) => `${path}${SHEET_ROUTE}`, session ? { [SESSION_FIELD]: session } : {})
}

/** The `route` of the worktree that holds `file`, with `fields` set beside the file's own query. */
function fileRoute(file: FileSource, { tree, node, instance }: SheetTarget, route: string, fields: Record<string, string> = {}): string {
  return rerouted(sourceUrl(file, tree, node, instance), (path) => path.replace(READ_ROUTE, route), fields)
}

/** `url` with its path changed by `route` and `fields` set in its query. */
function rerouted(url: string, route: (path: string) => string, fields: Record<string, string>): string {
  const split = url.indexOf("?")
  const query = new URLSearchParams(split < 0 ? "" : url.slice(split + 1))
  for (const [name, value] of Object.entries(fields)) query.set(name, value)
  const search = query.toString()
  const path = route(split < 0 ? url : url.slice(0, split))
  return search ? `${path}?${search}` : path
}

/** The file a stored version of a workbook was written to, as it is now, when it lies in `tree`. */
export function liveSheet({ source, path }: SheetMedia, tree: MediaWorktree | null): LiveSheet | null {
  if (source.type !== "media" || path === undefined || !tree?.root || path === tree.root || !within(tree.root, path)) return null
  const file: FileSource = { type: "file", path: path.slice(tree.root.length).replace(/^\/+/, ""), worktreeId: tree.id, node: tree.node, instance: tree.instance }
  return { file, path, hash: source.sha256 }
}

/** The worktree file `item` shows, in the worktree at `root`, as the page last read it: the version
 * whose hash is `hash`. Null when `item` shows no worktree file. */
export function fileSheet({ source }: SheetMedia, root: string, hash: string): LiveSheet | null {
  if (source.type !== "file") return null
  const path = resolvePath(source.path, root)
  return path === null ? null : { file: source, path, hash }
}

/** Saves `bytes`, a workbook in the engine's encoding, as `file`: over the version whose hash is
 * `base`, or, with null, as a new file, never replacing one. Answers the hash of the file it wrote. */
export async function saveWorkbook(file: FileSource, target: SheetTarget, bytes: Uint8Array<ArrayBuffer>, base: string | null, send: Send): Promise<string> {
  const url = fileRoute(file, target, SHEET_ROUTE, base === null ? {} : { [EXPECTED_HASH_FIELD]: base })
  const response = await send(url, { method: PUT, headers: { "Content-Type": ENGINE_TYPE }, body: bytes })
  return savedSchema.parse(await response.json()).hash
}

/** Writes `bytes` as they are over `file` while it holds the version whose hash is `expected`, or,
 * with null, as a new file, never replacing one. Answers the hash of the file it wrote. */
export async function writeFileBytes(file: FileSource, target: SheetTarget, bytes: Uint8Array<ArrayBuffer>, expected: string | null, send: Send): Promise<{ hash: string }> {
  const response = await send(fileRoute(file, target, WRITE_ROUTE, expected === null ? {} : { [EXPECTED_HASH_FIELD]: expected }), { method: PUT, body: bytes })
  return savedSchema.parse(await response.json())
}

/** Whether a save failed because of what the file holds now, so a later save would fail too. */
export function saveConflict(error: unknown): boolean {
  return error instanceof Refused && SAVE_CONFLICTS.has(error.status)
}

/** A path beside `file` that its folder lacks, for a copy of it: `budget (copy).xlsx`, else
 * `budget (copy 2).xlsx`, and on. */
export async function freeCopyPath(file: FileSource, target: SheetTarget, send: Send): Promise<string> {
  const folder = file.path.slice(0, Math.max(0, file.path.lastIndexOf(FOLDER_SEPARATOR)))
  const listing = treeSchema.parse(await (await send(fileRoute(file, target, TREE_ROUTE, { [PATH_FIELD]: folder }))).json())
  return copyPath(file.path, new Set(listing.entries.map((entry) => entry.path)))
}

/** The first of `budget (copy).xlsx`, `budget (copy 2).xlsx`, … beside `path` that `taken` lacks. */
export function copyPath(path: string, taken: ReadonlySet<string>): string {
  const dot = path.lastIndexOf(EXTENSION_SEPARATOR)
  const split = dot > path.lastIndexOf(FOLDER_SEPARATOR) + 1 ? dot : path.length
  for (let count = 1; ; count++) {
    const candidate = `${path.slice(0, split)} (${count === 1 ? COPY : `${COPY} ${count}`})${path.slice(split)}`
    if (!taken.has(candidate)) return candidate
  }
}

/** The workbook `item` shows. A stored version no saved session names yet, as while the snippet
 * that wrote it still runs, loads from its file instead, while the file still holds that version. */
export async function loadWorkbook(item: SheetMedia, target: SheetTarget, send: Send, signal: AbortSignal): Promise<Workbook> {
  try {
    return await workbookOf(await send(sheetUrl(item.source, target), { signal }))
  } catch (error) {
    const file = error instanceof Refused && error.status === NOT_FOUND ? await fileVersion(item, target, send, signal).catch(() => null) : null
    if (file === null) throw error
    return file
  }
}

/** The workbook file of the stored version `item` names, or null once the file holds another. */
async function fileVersion({ source, path }: SheetMedia, target: SheetTarget, send: Send, signal: AbortSignal): Promise<Workbook | null> {
  if (source.type !== "media" || path === undefined) return null
  const response = await send(sheetUrl({ type: "file", path, node: source.node, instance: source.instance }, target), { signal })
  if (response.headers.get(SHEET_HASH_HEADER) === source.sha256) return workbookOf(response)
  await response.body?.cancel()
  return null
}

/** `xlsx`, workbook bytes the page holds, such as a side of a diff, as this page's node converts
 * them for the web engine. */
export async function convertWorkbook(xlsx: Uint8Array<ArrayBuffer>, send: Send, signal: AbortSignal, numbers = false): Promise<Workbook> {
  return workbookOf(await send(`${nodePrefix()}${CONVERT_ROUTE}${numbers ? NUMBERS_QUERY : ""}`, { method: POST, headers: { "Content-Type": ENGINE_TYPE }, body: xlsx, signal }))
}

async function workbookOf(response: Response): Promise<Workbook> {
  const { headers } = response
  const body = new Uint8Array(await response.arrayBuffer())
  const encoded = body.length - Number(headers.get(SHEET_NUMBERS_HEADER) ?? 0) * NUMBER_RECORD_BYTES
  return {
    bytes: body.subarray(0, encoded),
    numbers: body.subarray(encoded),
    hash: headers.get(SHEET_HASH_HEADER) ?? "",
    dropped: headers.get(SHEET_DROPPED_HEADER) ?? "",
    saveRefused: formDecoded(headers.get(SHEET_SAVE_REFUSED_HEADER)),
    readOnly: formDecoded(headers.get(SHEET_READ_ONLY_HEADER)),
  }
}

/** Where `cellNumbers` keeps the number of the cell at `row`, `column` of the sheet at `sheet`. */
export const cellKey = (sheet: number, row: number, column: number) => `${sheet}:${row}:${column}`

/** The numbers `records` hold, by `cellKey`. */
export function cellNumbers(records: Uint8Array): ReadonlyMap<string, number> {
  const view = new DataView(records.buffer, records.byteOffset, records.byteLength)
  const numbers = new Map<string, number>()
  for (let at = 0; at + NUMBER_RECORD_BYTES <= records.length; at += NUMBER_RECORD_BYTES)
    numbers.set(cellKey(view.getUint32(at, true), view.getInt32(at + 4, true), view.getInt32(at + 8, true)), view.getFloat64(at + 12, true))
  return numbers
}

function formDecoded(value: string | null): string {
  return decodeURIComponent((value ?? "").replaceAll(FORM_SPACE, " "))
}

/** The letters of the 1-based `column`: `A`, `Z`, `AA`. */
export function columnName(column: number): string {
  let name = ""
  for (let rest = column; rest > 0; rest = Math.floor((rest - 1) / LETTERS))
    name = String.fromCharCode(FIRST_LETTER + ((rest - 1) % LETTERS)) + name
  return name
}

function columnNumber(letters: string): number {
  return [...letters.toUpperCase()].reduce((total, letter) => total * LETTERS + letter.charCodeAt(0) - FIRST_LETTER + 1, 0)
}

/** The 1-based row and column of a cell's A1 address, such as `B3` or `$B$3`, or null for any other
 * text. */
export function cellAt(address: string): { row: number; column: number } | null {
  const [, letters, row] = ONE_CELL.exec(address) ?? []
  return letters === undefined ? null : { row: Number(row), column: columnNumber(letters) }
}

/** A block of cells by its 1-based edges, each edge inside it. */
export interface CellRect {
  top: number
  left: number
  bottom: number
  right: number
}

/** `rect` in A1 notation: `B3` for one cell, else `B3:D9`. */
export function rectAddress({ top, left, bottom, right }: CellRect): string {
  const first = `${columnName(left)}${top}`
  return top === bottom && left === right ? first : `${first}:${columnName(right)}${bottom}`
}

/** `range` on the sheet `sheet`, such as `Q1!A1:H20` or `'Q1 2026'!A1:C4`. */
export function sheetAddress(sheet: string, range: string): string {
  return `${PLAIN_SHEET_NAME.test(sheet) ? sheet : `'${sheet.replaceAll("'", "''")}'`}!${range}`
}

/** The sheet and the block of cells an A1 range names, such as `Q1!B2:D9`, `'Q1 2026'!A1` or `B2`,
 * with the sheet null when the range names none. Null for any other text. */
export function rangeAt(range: string): { sheet: string | null; rect: CellRect } | null {
  const [, bare, quoted, first = "", last = first] = SHEET_RANGE.exec(range) ?? []
  const start = cellAt(first)
  const end = cellAt(last)
  if (start === null || end === null) return null
  return {
    sheet: bare ?? quoted?.replaceAll("''", "'") ?? null,
    rect: { top: Math.min(start.row, end.row), left: Math.min(start.column, end.column), bottom: Math.max(start.row, end.row), right: Math.max(start.column, end.column) },
  }
}

/** The column letters and row numbers of the cells `preview` holds, counted from its top left. */
export function previewAxes({ range, rows }: SheetPreview): { columns: string[]; rows: number[] } {
  const [, letters = "A", row = "1"] = FIRST_CELL.exec(range) ?? []
  const first = columnNumber(letters)
  const width = Math.max(0, ...rows.map((cells) => cells.length))
  return {
    columns: Array.from({ length: width }, (_, offset) => columnName(first + offset)),
    rows: rows.map((_, offset) => Number(row) + offset),
  }
}

/** `preview`'s cells as an address, such as `Q1!A1:H20` or `'Q1 2026'!A1:C4`. */
export function previewRange({ sheet, range }: SheetPreview): string {
  return sheetAddress(sheet, range)
}

/** The cells `item` shows, as tab-separated rows under a line naming the workbook and range, or
 * null for a workbook shown without them. */
export function previewText({ path, title, preview }: SheetMedia): string | null {
  if (!preview) return null
  const rows = preview.rows.map((cells) => cells.map((cell) => cell.replace(CELL_BREAKS, " ")).join("\t"))
  return [`${path ?? title} ${previewRange(preview)}`, ...rows].join("\n")
}
