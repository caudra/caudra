import { z } from "zod"

import type { BinarySideName } from "#web/binary/source"
import type { Send } from "@/lib/api"
import { nodePrefix } from "@/lib/node"

/** Where a node compares two PDFs the page holds, under its prefix. */
export const PDF_DIFF_ROUTE = "/pdf/diff"
/** The query field saying how many of the body's bytes are the old PDF. */
const OLD_BYTES_FIELD = "old_bytes"
/** The most mebibytes, and so bytes, the server compares of either side. */
export const MAX_PDF_SIDE_MIB = 64
export const MAX_PDF_SIDE_BYTES = MAX_PDF_SIDE_MIB * 1024 * 1024
/** The most pages the server compares of either side, as `caudra_pdf::MAX_DIFF_PAGES`. */
export const MAX_PDF_PAGES = 200
const POST = "POST"
const BYTES_TYPE = "application/octet-stream"
const PERCENT = 100

const pairSchema = z.object({ a: z.number().nullable(), b: z.number().nullable() })
const sizeSchema = z.object({ width: z.number().positive(), height: z.number().positive() })
/** An aligned pair and each page's size in points as the engine measured it, after its rotation
 * and user unit: null on a missing side, and absent from servers that do not send it. */
const alignedSchema = pairSchema.extend({ a_size: sizeSchema.nullish(), b_size: sizeSchema.nullish() })
const boxSchema = z.object({ x: z.number(), y: z.number(), w: z.number(), h: z.number() })
const pageSchema = pairSchema.extend({
  text_changes: z.array(z.object({ removed: z.string(), added: z.string() })),
  omitted_text_changes: z.number(),
  boxes: z.array(boxSchema),
  changed_ratio: z.number(),
})
/** What changed between two PDFs: every page of both in order, paired where they align by their
 * text, and for each pair that changed its text changes and boxes around the changed areas, in
 * points from the page's top-left corner. */
export const pdfDiffSchema = z.object({ alignment: z.array(alignedSchema), pages: z.array(pageSchema), changed_ratio: z.number() })
export type PdfDiff = z.infer<typeof pdfDiffSchema>
export type PageChange = z.infer<typeof pageSchema>
export type PdfBox = z.infer<typeof boxSchema>

export type RowChange = "same" | "changed" | "added" | "removed"
/** A page's size, in points or pixels. */
export type PageSize = { width: number; height: number }
/** A row of the aligned pages: the old page and the new one beside it, either missing where a page
 * is on one side only, what changed between them, and each page's size in the points its boxes are
 * in, where the engine measured it. */
export type PdfRow = { old: number | null; new: number | null; change: RowChange; page: PageChange | null; points: Record<BinarySideName, PageSize | null> }
export type Placement = { left: number; top: number; width: number; height: number }

export const NO_PAGE_CHANGES = "No pages changed"
export const NO_TEXT_CHANGES = "No text changed"
export const moreChanges = (count: number) => `${count.toLocaleString("en-US")} more ${count === 1 ? "change" : "changes"}`
export const changedShare = (ratio: number) => `${Math.max(1, Math.round(ratio * PERCENT))}% of the page changed`

/** What changed from `old` to `next`, as this page's node compares them. */
export async function comparePdfs(old: Uint8Array, next: Uint8Array, send: Send, signal: AbortSignal): Promise<PdfDiff> {
  const body = new Uint8Array(old.length + next.length)
  body.set(old)
  body.set(next, old.length)
  const response = await send(`${nodePrefix()}${PDF_DIFF_ROUTE}?${OLD_BYTES_FIELD}=${old.length}`, { method: POST, headers: { "Content-Type": BYTES_TYPE }, body, signal })
  return pdfDiffSchema.parse(await response.json())
}

/** The rows `diff` lays its pages out in: each aligned pair side by side, and a page on one side
 * only beside a gap. */
export function pdfRows({ alignment, pages }: PdfDiff): PdfRow[] {
  const changes = new Map(pages.map(page => [`${page.a}:${page.b}`, page]))
  return alignment.map(({ a, b, a_size, b_size }) => {
    const page = changes.get(`${a}:${b}`) ?? null
    const change: RowChange = a === null ? "added" : b === null ? "removed" : page ? "changed" : "same"
    return { old: a, new: b, change, page, points: { old: a_size ?? null, new: b_size ?? null } }
  })
}

/** The rows of a PDF that is on `side` only, as when the file was added or deleted. */
export function oneSidedRows(side: BinarySideName, pages: number): PdfRow[] {
  const points = { old: null, new: null }
  return Array.from({ length: pages }, (_, index) => side === "old"
    ? { old: index + 1, new: null, change: "removed", page: null, points }
    : { old: null, new: index + 1, change: "added", page: null, points })
}

const counted = (count: number, how: string) => `${count.toLocaleString("en-US")} ${count === 1 ? "page" : "pages"} ${how}`

/** "3 pages changed, 1 page added", or that none did. */
export function pdfSummary(rows: readonly PdfRow[]): string {
  const said = (["changed", "added", "removed"] as const).flatMap(change => {
    const count = rows.filter(row => row.change === change).length
    return count ? [counted(count, change)] : []
  })
  return said.length ? said.join(", ") : NO_PAGE_CHANGES
}

/** The row's pages as the change list names them: "Page 2", "Page 2 → 3", "Page 4 added". */
export function rowName(row: PdfRow): string {
  if (row.old === null) return `Page ${row.new} added`
  if (row.new === null) return `Page ${row.old} removed`
  return row.old === row.new ? `Page ${row.old}` : `Page ${row.old} → ${row.new}`
}

/** Where `box`, in points from the top-left corner of a page `page` points in size, sits on that
 * page drawn `shown` pixels in size, in pixels and cut to the page, or null where none of it is on
 * the page, as a box from the larger of two pages of different sizes can be. */
export function boxPlacement(box: PdfBox, page: PageSize, shown: PageSize): Placement | null {
  const across = shown.width / page.width
  const down = shown.height / page.height
  const left = Math.max(0, box.x * across)
  const top = Math.max(0, box.y * down)
  const width = Math.min(shown.width, (box.x + box.w) * across) - left
  const height = Math.min(shown.height, (box.y + box.h) * down) - top
  return width > 0 && height > 0 ? { left, top, width, height } : null
}
