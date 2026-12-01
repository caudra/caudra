import { useEffect, useRef, useState, type ReactNode } from "react"
import {
  ChevronLeftIcon,
  ChevronRightIcon,
  DownloadIcon,
  ListIcon,
  MinusIcon,
  PlusIcon,
  PrinterIcon
} from "lucide-react"
import {
  getDocument,
  GlobalWorkerOptions,
  TextLayer,
  type PDFDocumentLoadingTask,
  type PDFDocumentProxy,
  type RenderTask
} from "pdfjs-dist"
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url"
import "pdfjs-dist/web/pdf_viewer.css"

import type { Mark } from "@/annotate/marks"
import { editScale, shownMarks, type PageView } from "@/annotate/pdf"
import { drawMarks } from "#web/annotate/render"
import { useNear } from "#web/chat/near"
import { fromBase64 } from "@/lib/base64"
import { DEVICE_TOKEN } from "@/store/shell"
import {
  changedSince,
  downloadBlob,
  downloadFile,
  mediaError,
  mediaRequest,
  rangedUrl,
  UNAVAILABLE
} from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaTarget, useMediaWorktree } from "./context"
import type { PdfMedia } from "@/media/model"
import "./pdf.css"

GlobalWorkerOptions.workerSrc = workerUrl
const THUMBNAIL_WIDTH = 88
const MAX_PAGE_EDGE = 4096
const EMPTY_PAGES: number[] = []
const PDF_TYPE = "application/pdf"
const RANGE_CHUNK_BYTES = 64 * 1024
/** A worktree file's ranges are larger, since each pays for an admission and a path check on the
 * server. */
const FILE_RANGE_CHUNK_BYTES = 256 * 1024
const FILE_CHANGED = "This PDF changed on disk. Open it again to see the new version."

/** Marks over the page shown, in its own units, and the indexes of those drawn faintly. */
export type PageMarks = { list: Mark[]; faded?: number[] }
/** A page drawn whole at the scale the annotation editor uses, and the view it was drawn at. */
export type DrawnPage = { canvas: HTMLCanvasElement; view: PageView }
/** A loaded PDF as the viewer's owner reaches it: how many pages it has, and any of them drawn. */
export type LoadedPdf = { pages: number; draw: (page: number) => Promise<DrawnPage> }

/** A copy of `data`'s bytes, which pdf.js may take from this thread. */
function pdfBytes(data: string | Uint8Array<ArrayBuffer>) {
  return typeof data === "string" ? fromBase64(data) : data.slice()
}

async function drawPage(pdf: PDFDocumentProxy, number: number): Promise<DrawnPage> {
  const page = await pdf.getPage(number)
  const view = page.getViewport({ scale: editScale(page.getViewport({ scale: 1 })) })
  const canvas = document.createElement("canvas")
  canvas.width = Math.floor(view.width)
  canvas.height = Math.floor(view.height)
  await page.render({ canvas, viewport: view }).promise
  return { canvas, view }
}

function PdfPage({
  document,
  page,
  width,
  changed,
  text = false,
  marks
}: {
  document: PDFDocumentProxy
  page: number
  width: number
  /** Hears when the page's bytes were refused because the file changed. */
  changed: () => void
  text?: boolean
  marks?: PageMarks
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const overlay = useRef<HTMLCanvasElement>(null)
  const layer = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  const [ratio, setRatio] = useState(1.414)
  /** The page at the editor's scale, which marks are sized against wherever they show. */
  const [view, setView] = useState<PageView | null>(null)
  useEffect(() => {
    let active = true
    let render: RenderTask | undefined
    let textLayer: TextLayer | undefined
    setError(null)
    void document
      .getPage(page)
      .then(async (pdfPage) => {
        if (!active || !canvas.current) return
        const original = pdfPage.getViewport({ scale: 1 })
        const scale = width / original.width
        const viewport = pdfPage.getViewport({ scale })
        const resolution = Math.min(
          devicePixelRatio || 1,
          MAX_PAGE_EDGE / Math.max(viewport.width, viewport.height)
        )
        setRatio(original.height / original.width)
        canvas.current.width = Math.floor(viewport.width * resolution)
        canvas.current.height = Math.floor(viewport.height * resolution)
        setView(pdfPage.getViewport({ scale: editScale(original) }))
        render = pdfPage.render({
          canvas: canvas.current,
          viewport,
          transform: [resolution, 0, 0, resolution, 0, 0]
        })
        await render.promise
        if (active && canvas.current) canvas.current.dataset.ready = "true"
        if (!active || !text || !layer.current) return
        layer.current.replaceChildren()
        layer.current.style.setProperty("--total-scale-factor", String(scale))
        textLayer = new TextLayer({
          textContentSource: pdfPage.streamTextContent(),
          container: layer.current,
          viewport
        })
        await textLayer.render()
      })
      .catch((error) => {
        if (!active) return
        if (changedSince(error)) changed()
        else setError(mediaError(error))
      })
    return () => {
      active = false
      render?.cancel()
      textLayer?.cancel()
      if (canvas.current) {
        canvas.current.width = 0
        delete canvas.current.dataset.ready
      }
      layer.current?.replaceChildren()
    }
  }, [document, page, width, text])
  useEffect(() => {
    const target = overlay.current
    const context = target?.getContext("2d")
    if (!target || !context || !canvas.current || !view || !marks) return
    target.width = canvas.current.width
    target.height = canvas.current.height
    context.setTransform(target.width / view.width, 0, 0, target.height / view.height, 0, 0)
    drawMarks(context, shownMarks(view, marks.list), view, marks.faded)
  }, [view, marks])
  return (
    <div
      className="pdf-page"
      style={{ width, height: width * ratio }}
      data-testid={text ? "pdf-page" : undefined}
    >
      <canvas ref={canvas} aria-label={`Page ${page}`} />
      {marks && <canvas ref={overlay} className="pdf-marks" data-testid="pdf-marks" aria-hidden />}
      {text && <div ref={layer} className="textLayer" />}
      {error && (
        <p className="media-placeholder" role="status">
          {error}
        </p>
      )}
    </div>
  )
}

function PdfThumbnail({
  document,
  page,
  selected,
  select,
  changed
}: {
  document: PDFDocumentProxy
  page: number
  selected: boolean
  select: () => void
  changed: () => void
}) {
  const { ref, near } = useNear()
  return (
    <div ref={ref}>
      <button
        className={`pdf-thumbnail ${selected ? "pdf-selected" : ""}`}
        aria-label={`Go to page ${page}`}
        aria-current={selected ? "page" : undefined}
        onClick={select}
      >
        {near ? (
          <PdfPage document={document} page={page} width={THUMBNAIL_WIDTH} changed={changed} />
        ) : (
          <div style={{ width: THUMBNAIL_WIDTH, height: THUMBNAIL_WIDTH * 1.414 }} />
        )}
        <span>{page}</span>
      </button>
    </div>
  )
}

/** Shows `item`, or the PDF whose bytes `data` holds, as they are or in base64. A worktree file
 * is read in ranges of one version: the one its source names, after which `changed` hears when the file
 * has left it, or else the one a probe finds, read again once the file has left it. An owner
 * that keeps the page shown passes it as `page` and hears each move through `onPage`, draws
 * `marks` over it, adds `actions` to the toolbar, and reaches the PDF through `onLoad`. With
 * `keepPage`, new bytes keep the page shown, where it still exists, rather than going to page 1. */
export default function PdfViewer({
  item,
  data,
  changed,
  page: ownerPage,
  onPage,
  marks,
  actions,
  onLoad,
  keepPage = false
}: {
  item: PdfMedia
  data?: string | Uint8Array<ArrayBuffer>
  changed?: () => void
  page?: number
  onPage?: (page: number) => void
  marks?: PageMarks
  actions?: ReactNode
  /** Hears the PDF once it loads, and null once it goes. */
  onLoad?: (pdf: LoadedPdf | null) => void
  keepPage?: boolean
}) {
  const [document, setDocument] = useState<PDFDocumentProxy | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [downloading, setDownloading] = useState(false)
  const [reloads, setReloads] = useState(0)
  const [ownPage, setOwnPage] = useState(1)
  const page = ownerPage ?? ownPage
  const setPage = onPage ?? setOwnPage
  const [zoom, setZoom] = useState(1)
  const [thumbnails, setThumbnails] = useState(false)
  const [width, setWidth] = useState(600)
  const [query, setQuery] = useState("")
  const [search, setSearch] = useState<{ pages: number[]; scanning: boolean }>({
    pages: EMPTY_PAGES,
    scanning: false
  })
  const stage = useRef<HTMLDivElement>(null)
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const source = item.source
  const version = source?.type === "file" ? source.version : undefined
  let url: string | null = null
  let sourceError = UNAVAILABLE
  try {
    url = source ? sourceUrl(source, worktree(), node, instance) : null
  } catch (error) {
    sourceError = mediaError(error)
  }
  const stale = () => {
    if (source?.type === "file" && version === undefined) setReloads((count) => count + 1)
    else if (changed) changed()
    else setError(FILE_CHANGED)
  }
  const failed = (error: unknown) => (changedSince(error) ? stale() : setError(mediaError(error)))
  useEffect(() => {
    const controller = new AbortController()
    let loading: PDFDocumentLoadingTask | undefined
    setDocument(null)
    if (!keepPage) setPage(1)
    setError(null)
    if (!url && !data) {
      setError(sourceError)
      return
    }
    void (async () => {
      const token = localStorage.getItem(DEVICE_TOKEN)
      const bytes = data
        ? { data: pdfBytes(data) }
        : {
            url: await rangedUrl(source!, controller.signal, worktree(), node, instance),
            httpHeaders: token ? { Authorization: `Bearer ${token}` } : {},
            withCredentials: false
          }
      if (controller.signal.aborted) return
      const task = getDocument({
        ...bytes,
        disableStream: true,
        disableAutoFetch: true,
        rangeChunkSize: source?.type === "file" ? FILE_RANGE_CHUNK_BYTES : RANGE_CHUNK_BYTES,
        disableFontFace: true,
        useSystemFonts: true,
        useWasm: false
      })
      loading = task
      task.onPassword = () => {
        if (!controller.signal.aborted)
          setError("This PDF is password-protected. Download it to open it in a PDF reader.")
        controller.abort()
        void task.destroy()
      }
      const pdf = await task.promise
      if (controller.signal.aborted) return
      setDocument(pdf)
      if (keepPage && page > pdf.numPages) setPage(pdf.numPages)
      onLoad?.({ pages: pdf.numPages, draw: (number) => drawPage(pdf, number) })
    })().catch((error) => {
      if (!controller.signal.aborted) failed(error)
    })
    return () => {
      controller.abort()
      onLoad?.(null)
      void loading?.destroy()
    }
  }, [url, version, data, sourceError, reloads])
  useEffect(() => {
    if (!stage.current) return
    const observer = new ResizeObserver(([entry]) =>
      setWidth(Math.max(120, entry.contentRect.width - 32))
    )
    observer.observe(stage.current)
    return () => observer.disconnect()
  }, [document])
  useEffect(() => {
    let active = true
    const term = query.trim().toLocaleLowerCase()
    if (!document || !term) {
      setSearch({ pages: EMPTY_PAGES, scanning: false })
      return
    }
    setSearch({ pages: EMPTY_PAGES, scanning: true })
    const timer = setTimeout(() => {
      void (async () => {
        const pages: number[] = []
        for (let page = 1; page <= document.numPages && active; page++) {
          const text = await (await document.getPage(page)).getTextContent()
          if (!active) return
          if (
            text.items
              .map((item) => ("str" in item ? item.str : ""))
              .join(" ")
              .toLocaleLowerCase()
              .includes(term)
          )
            pages.push(page)
        }
        if (active) {
          setSearch({ pages, scanning: false })
          if (pages[0]) setPage(pages[0])
        }
      })().catch((error) => {
        if (active) failed(error)
      })
    }, 200)
    return () => {
      active = false
      clearTimeout(timer)
    }
  }, [document, query])
  const goTo = (value: number) => {
    if (document && Number.isFinite(value))
      setPage(Math.max(1, Math.min(document.numPages, Math.floor(value))))
  }
  return (
    <div className="pdf-viewer" data-testid="pdf-viewer">
      <div className="media-toolbar">
        <button
          className="media-action"
          aria-label="Page thumbnails"
          aria-pressed={thumbnails}
          onClick={() => setThumbnails(!thumbnails)}
        >
          <ListIcon className="size-4" />
        </button>
        <button
          className="media-action"
          aria-label="Previous page"
          disabled={page === 1}
          onClick={() => goTo(page - 1)}
        >
          <ChevronLeftIcon className="size-4" />
        </button>
        <input
          aria-label="Page number"
          type="number"
          min={1}
          max={document?.numPages ?? 1}
          value={page}
          onChange={(event) => goTo(event.currentTarget.valueAsNumber)}
          className="w-14 rounded border bg-background p-1 text-center"
        />
        <span className="text-xs">/ {document?.numPages ?? item.pages}</span>
        <button
          className="media-action"
          aria-label="Next page"
          disabled={!document || page >= document.numPages}
          onClick={() => goTo(page + 1)}
        >
          <ChevronRightIcon className="size-4" />
        </button>
        <button
          className="media-action"
          aria-label="Zoom out"
          disabled={zoom <= 0.5}
          onClick={() => setZoom((value) => Math.max(0.5, value - 0.25))}
        >
          <MinusIcon className="size-4" />
        </button>
        <button className="media-action" onClick={() => setZoom(1)}>
          Fit
        </button>
        <button
          className="media-action"
          aria-label="Zoom in"
          disabled={zoom >= 3}
          onClick={() => setZoom((value) => Math.min(3, value + 0.25))}
        >
          <PlusIcon className="size-4" />
        </button>
        <button
          className="media-action"
          aria-label="Print current page"
          disabled={!document}
          onClick={() => window.print()}
        >
          <PrinterIcon className="size-4" />
        </button>
        <button
          className="media-action"
          aria-label="Download PDF"
          disabled={(!url && !data) || downloading}
          onClick={() => {
            const name = item.title.endsWith(".pdf") ? item.title : `${item.title}.pdf`
            if (data) return downloadBlob(new Blob([pdfBytes(data)], { type: PDF_TYPE }), name)
            if (!url || !source) return
            setDownloading(true)
            void (
              source.type === "file"
                ? downloadFile(source, worktree(), node, instance)
                : mediaRequest(url)
                    .then((response) => response.blob())
                    .then((blob) => downloadBlob(blob, name))
            )
              .catch((error) => setError(mediaError(error)))
              .finally(() => setDownloading(false))
          }}
        >
          <DownloadIcon className="size-4" />
        </button>
        {actions}
      </div>
      <div className="media-toolbar">
        <input
          aria-label="Find in PDF"
          placeholder="Find in PDF"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          className="min-w-0 flex-1 rounded border bg-background px-2 py-1"
        />
        {query && (
          <>
            <span className="text-xs" role="status">
              {search.scanning ? "Searching…" : `${search.pages.length} matching pages`}
            </span>
            <button
              className="media-action"
              disabled={!search.pages.length || search.scanning}
              onClick={() =>
                goTo(search.pages[(search.pages.indexOf(page) + 1) % search.pages.length])
              }
            >
              Next match
            </button>
          </>
        )}
      </div>
      {error && (
        <p className="media-placeholder" role="status">
          {error}
        </p>
      )}
      {!document && !error && (
        <p className="media-placeholder" role="status">
          Loading PDF…
        </p>
      )}
      <div className="pdf-body">
        {document && thumbnails && (
          <nav className="pdf-thumbnails" aria-label="PDF pages">
            {Array.from({ length: document.numPages }, (_, index) => (
              <PdfThumbnail
                key={index}
                document={document}
                page={index + 1}
                selected={page === index + 1}
                select={() => goTo(index + 1)}
                changed={stale}
              />
            ))}
          </nav>
        )}
        <div ref={stage} className="pdf-stage">
          {document && (
            <PdfPage
              key={page}
              document={document}
              page={page}
              width={Math.min(width, 1000) * zoom}
              changed={stale}
              text
              marks={marks}
            />
          )}
        </div>
      </div>
    </div>
  )
}
