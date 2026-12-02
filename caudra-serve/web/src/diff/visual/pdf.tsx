import { useEffect, useRef, useState } from "react"
import { getDocument, type PDFDocumentProxy } from "pdfjs-dist"

import { SIDE_LABELS } from "#web/binary/diff"
import { sideBytes, SIDES, type BinarySideName } from "#web/binary/source"
import { useNear } from "#web/chat/near"
import { mediaRequest } from "#web/media/client"
import { PdfPage } from "#web/media/pdf-viewer"
import type { VisualKind, VisualProps } from "./kind"
import { visualPane } from "./pane"
import { GAP_LABELS, PDF_CHANGES, PDF_PAGES } from "./pdf-words"
import {
  boxPlacement, changedShare, comparePdfs, MAX_PDF_PAGES, MAX_PDF_SIDE_BYTES, MAX_PDF_SIDE_MIB, moreChanges, NO_TEXT_CHANGES, oneSidedRows, pdfRows,
  pdfSummary, rowName, type PageSize, type PdfRow, type RowChange,
} from "./pdf-diff"

const sideNote = (side: BinarySideName, note: string) => `${SIDE_LABELS[side]}: ${note}`
export const PASSWORD_PROTECTED = "the PDF is protected by a password."
export const tooLargeToCompare = (side: BinarySideName) => sideNote(side, `Caudra compares PDFs of up to ${MAX_PDF_SIDE_MIB} MiB, and this one is larger.`)
export const tooManyPages = (side: BinarySideName, pages: number) =>
  sideNote(side, `Caudra compares PDFs of up to ${MAX_PDF_PAGES} pages, and this one has ${pages.toLocaleString("en-US")}.`)
/** The text changes a page lists before it counts the rest. */
const LISTED_CHANGES = 20
/** An A4 page in points, which a page is drawn at until its own size is known. */
const A4: PageSize = { width: 595, height: 842 }
const MAX_PAGE_WIDTH = 600
const MIN_PAGE_WIDTH = 80
/** The room between and around the two columns, in pixels: `gap-3` and `p-3`. */
const GUTTERS = 36
/** The room a row shown from the change list keeps above it, as wide as the gap between rows. */
const ROW_MARGIN = 12
const BOX_STYLES: Record<Exclude<RowChange, "same">, string> = {
  changed: "outline-2 outline-(--git-modified) bg-(--git-modified)/10",
  added: "outline-2 outline-(--git-added)",
  removed: "outline-2 outline-dashed outline-destructive",
}
const NOTE = "px-3 py-1 text-xs text-muted-foreground"

/** A side's bytes, which the server compares, and the document pdf.js opened from them. */
export type PdfSide = { bytes: Uint8Array<ArrayBuffer>; document: PDFDocumentProxy }

const noop = () => {}

function tooLarge(size: number | null | undefined) {
  return size != null && size > MAX_PDF_SIDE_BYTES
}

export const pdfKind: VisualKind<PdfSide, PdfRow[]> = {
  async load(source, side, signal) {
    if (tooLarge(source.side(side)?.size)) throw new Error(tooLargeToCompare(side))
    const bytes = await sideBytes(source, side, signal)
    if (tooLarge(bytes.length)) throw new Error(tooLargeToCompare(side))
    const task = getDocument({ data: bytes.slice(), disableFontFace: true, useSystemFonts: true, useWasm: false })
    const stop = () => void task.destroy()
    signal.addEventListener("abort", stop, { once: true })
    try {
      const document = await new Promise<PDFDocumentProxy>((resolve, reject) => {
        task.onPassword = () => {
          reject(new Error(sideNote(side, PASSWORD_PROTECTED)))
          stop()
        }
        task.promise.then(resolve, reject)
      })
      return { bytes, document }
    } finally {
      signal.removeEventListener("abort", stop)
    }
  },
  release(side) {
    void side.document.loadingTask.destroy()
  },
  options: undefined,
  async compare({ old, new: next }, _options, signal) {
    if (old && next) return pdfRows(await comparePdfs(old.bytes, next.bytes, mediaRequest, signal))
    const side: BinarySideName = old ? "old" : "new"
    const pages = (old ?? next!).document.numPages
    if (pages > MAX_PDF_PAGES) throw new Error(tooManyPages(side, pages))
    return oneSidedRows(side, pages)
  },
  View: PdfDiffView,
}

export const PdfDiff = visualPane(pdfKind)

/** The pages of both sides in rows, each beside the page it aligns with or a gap, with the changed
 * areas boxed, and the changes listed by page. */
function PdfDiffView({ sides, changes: rows }: VisualProps<PdfSide, PdfRow[], undefined>) {
  const scroller = useRef<HTMLDivElement>(null)
  const [room, setRoom] = useState(0)
  useEffect(() => {
    const element = scroller.current
    if (!element) return
    const observer = new ResizeObserver(() => setRoom(element.clientWidth))
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  const width = Math.max(MIN_PAGE_WIDTH, Math.min(MAX_PAGE_WIDTH, Math.floor((room - GUTTERS) / 2)))
  const header = useRef<HTMLDivElement>(null)
  const reveal = (index: number) => {
    const row = scroller.current?.querySelector<HTMLElement>(`[data-row="${index}"]`)
    if (row && scroller.current) scroller.current.scrollTop = row.offsetTop - (header.current?.offsetHeight ?? 0) - ROW_MARGIN
  }
  return (
    <div className="@container flex min-w-0 flex-col" data-testid="pdf-diff">
      <div className="grid gap-3 p-3 @3xl:grid-cols-[minmax(0,1fr)_minmax(14rem,20rem)]">
        <div ref={scroller} role="region" aria-label={PDF_PAGES} tabIndex={0} className="relative max-h-[80dvh] min-w-0 overflow-auto rounded-md border bg-muted focus-visible:outline-2 focus-visible:outline-ring">
          <div ref={header} className="sticky top-0 z-10 grid grid-cols-2 gap-3 border-b bg-muted px-3 py-1 text-xs font-medium text-muted-foreground">
            {SIDES.map(side => <span key={side}>{SIDE_LABELS[side]}</span>)}
          </div>
          <div className="flex flex-col gap-3 p-3">
            {rows.map((row, index) => <PageRow key={index} index={index} row={row} sides={sides} width={width} />)}
          </div>
        </div>
        <PageChanges rows={rows} reveal={reveal} />
      </div>
    </div>
  )
}

/** A row's two pages, drawn while near the view. */
function PageRow({ index, row, sides, width }: { index: number; row: PdfRow; sides: VisualProps<PdfSide, PdfRow[], undefined>["sides"]; width: number }) {
  const { ref, near } = useNear()
  const measured = { old: usePageSize(sides.old?.document, row.old, near), new: usePageSize(sides.new?.document, row.new, near) }
  const shapes = { old: measured.old ?? row.points.old ?? A4, new: measured.new ?? row.points.new ?? A4 }
  const tallest = Math.max(...SIDES.map(side => shapes[side].height / shapes[side].width))
  return (
    <div ref={ref} data-row={index} data-change={row.change} data-testid="pdf-diff-row" className="grid grid-cols-2 items-start gap-3">
      {SIDES.map(side => {
        const page = row[side]
        const document = sides[side]?.document
        if (page === null || !document) return <div key={side} role="note" className={`${NOTE} flex items-center justify-center rounded-sm border border-dashed`}
          style={{ width, height: width * tallest }}>{GAP_LABELS[side]}</div>
        const ratio = shapes[side].height / shapes[side].width
        const shown = { width, height: width * ratio }
        const points = row.points[side] ?? measured[side]
        const whole = row.change === "added" || row.change === "removed"
        return (
          <figure key={side} aria-label={`${SIDE_LABELS[side]}, page ${page}`} className={`relative bg-white shadow-sm ${whole ? BOX_STYLES[row.change as "added" | "removed"] : ""}`}
            data-change={whole ? row.change : undefined} style={shown}>
            {near && <PdfPage document={document} page={page} width={width} ratio={ratio} measured={noop} changed={noop} />}
            {row.change === "changed" && points && row.page?.boxes.map((box, at) => {
              const placed = boxPlacement(box, points, shown)
              return placed && <span key={at} aria-hidden data-change="changed" className={`pointer-events-none absolute rounded-sm ${BOX_STYLES.changed}`} style={placed} />
            })}
          </figure>
        )
      })}
    </div>
  )
}

/** The size in points of page `page` of `document`, once `wanted` and it has loaded. */
function usePageSize(document: PDFDocumentProxy | undefined, page: number | null, wanted: boolean): PageSize | null {
  const [size, setSize] = useState<{ document: PDFDocumentProxy; page: number; size: PageSize } | null>(null)
  useEffect(() => {
    if (!document || page === null || !wanted) return
    let active = true
    document.getPage(page).then(
      loaded => {
        const { width, height } = loaded.getViewport({ scale: 1 })
        if (active) setSize({ document, page, size: { width, height } })
      },
      noop,
    )
    return () => { active = false }
  }, [document, page, wanted])
  return size && size.document === document && size.page === page ? size.size : null
}

/** How many pages changed, then each changed page's text changes, which shows the page when picked. */
function PageChanges({ rows, reveal }: { rows: readonly PdfRow[]; reveal: (index: number) => void }) {
  const changed = rows.flatMap((row, index) => row.change === "same" ? [] : [{ row, index }])
  return (
    <section aria-label={PDF_CHANGES} className="flex min-w-0 flex-col gap-2 text-xs">
      <p role="status" className="font-medium">{pdfSummary(rows)}</p>
      {changed.length > 0 && <ul className="flex max-h-[80dvh] flex-col gap-1 overflow-auto">
        {changed.map(({ row, index }) => {
          const listed = row.page?.text_changes.slice(0, LISTED_CHANGES) ?? []
          const more = (row.page?.text_changes.length ?? 0) - listed.length + (row.page?.omitted_text_changes ?? 0)
          return <li key={index}>
            <button type="button" onClick={() => reveal(index)}
              className="flex w-full min-w-0 flex-col items-start gap-0.5 rounded-md border px-2 py-1.5 text-left hover:bg-muted focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11">
              <span className="flex w-full items-center justify-between gap-2">
                <span className="font-medium">{rowName(row)}</span>
                {row.change === "changed" && row.page && (row.page.changed_ratio > 0 || row.page.boxes.length > 0) && <span className="text-muted-foreground tabular-nums">{changedShare(row.page.changed_ratio)}</span>}
              </span>
              {row.change === "changed" && (listed.length === 0 && more === 0 ? <span className="text-muted-foreground">{NO_TEXT_CHANGES}</span>
                : listed.map((change, at) => <span key={at} className="break-words">
                  {change.removed && <del className="bg-destructive/10 text-destructive">{change.removed}</del>}
                  {change.removed && change.added && " "}
                  {change.added && <ins className="bg-(--git-added)/15 no-underline">{change.added}</ins>}
                </span>))}
              {more > 0 && <span className="text-muted-foreground">{moreChanges(more)}</span>}
            </button>
          </li>
        })}
      </ul>}
    </section>
  )
}
