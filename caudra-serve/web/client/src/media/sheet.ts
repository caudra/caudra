import { Refused, type Send } from "@/lib/api"
import type { NodeId } from "@/lib/node"
import type { MediaSource, SheetMedia } from "./model"
import type { SheetPreview } from "./schema"
import { SESSION_FIELD, sourceUrl, type MediaWorktree } from "./source"

/** The sha256 of the `.xlsx` bytes a workbook reply converted. */
export const SHEET_HASH_HEADER = "x-caudra-sheet-hash"
/** The workbook's features the engine leaves out, such as `charts, pivot tables`, empty for none. */
export const SHEET_DROPPED_HEADER = "x-caudra-sheet-dropped"
const SHEET_ROUTE = "/sheet"
const READ_ROUTE = /\/read$/
const NOT_FOUND = 404
const NO_REVISION_SHEET = "A workbook in a revision does not open in the viewer."
const LETTERS = 26
const FIRST_LETTER = "A".charCodeAt(0)
const FIRST_CELL = /^\$?([A-Za-z]+)\$?(\d+)/
const PLAIN_SHEET_NAME = /^[A-Za-z_][\w.]*$/
const CELL_BREAKS = /[\t\r\n]+/g

/** Where a workbook is read from: the worktree its file paths resolve in, the node and instance,
 * and the root session that shows a stored version. */
export interface SheetTarget {
  tree: MediaWorktree | null
  node?: NodeId
  instance?: string
  session?: string
}

/** A workbook in the web engine's encoding, and the features the engine left out of it. */
export interface Workbook {
  bytes: Uint8Array
  dropped: string
}

/** Where the web engine reads the workbook `source` names: a stored version, or a worktree file. */
export function sheetUrl(source: MediaSource, { tree, node, instance, session }: SheetTarget): string {
  if (source.type === "revision") throw new Error(NO_REVISION_SHEET)
  const url = sourceUrl(source, tree, node, instance)
  const split = url.indexOf("?")
  const path = split < 0 ? url : url.slice(0, split)
  const query = new URLSearchParams(split < 0 ? "" : url.slice(split + 1))
  if (source.type === "media" && session) query.set(SESSION_FIELD, session)
  const route = source.type === "media" ? `${path}${SHEET_ROUTE}` : path.replace(READ_ROUTE, SHEET_ROUTE)
  const search = query.toString()
  return search ? `${route}?${search}` : route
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

async function workbookOf(response: Response): Promise<Workbook> {
  return { bytes: new Uint8Array(await response.arrayBuffer()), dropped: response.headers.get(SHEET_DROPPED_HEADER) ?? "" }
}

/** The letters of the 1-based `column`: `A`, `Z`, `AA`. */
export function columnName(column: number): string {
  let name = ""
  for (let rest = column; rest > 0; rest = Math.floor((rest - 1) / LETTERS))
    name = String.fromCharCode(FIRST_LETTER + ((rest - 1) % LETTERS)) + name
  return name
}

/** The column letters and row numbers of the cells `preview` holds, counted from its top left. */
export function previewAxes({ range, rows }: SheetPreview): { columns: string[]; rows: number[] } {
  const [, letters = "A", row = "1"] = FIRST_CELL.exec(range) ?? []
  const first = [...letters.toUpperCase()].reduce((total, letter) => total * LETTERS + letter.charCodeAt(0) - FIRST_LETTER + 1, 0)
  const width = Math.max(0, ...rows.map((cells) => cells.length))
  return {
    columns: Array.from({ length: width }, (_, offset) => columnName(first + offset)),
    rows: rows.map((_, offset) => Number(row) + offset),
  }
}

/** `preview`'s cells as an address, such as `Q1!A1:H20` or `'Q1 2026'!A1:C4`. */
export function previewRange({ sheet, range }: SheetPreview): string {
  return `${PLAIN_SHEET_NAME.test(sheet) ? sheet : `'${sheet.replaceAll("'", "''")}'`}!${range}`
}

/** The cells `item` shows, as tab-separated rows under a line naming the workbook and range, or
 * null for a workbook shown without them. */
export function previewText({ path, title, preview }: SheetMedia): string | null {
  if (!preview) return null
  const rows = preview.rows.map((cells) => cells.map((cell) => cell.replace(CELL_BREAKS, " ")).join("\t"))
  return [`${path ?? title} ${previewRange(preview)}`, ...rows].join("\n")
}
