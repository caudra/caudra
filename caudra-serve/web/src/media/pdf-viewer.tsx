import { useEffect, useRef, useState } from "react"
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
  type PDFDocumentProxy,
  type RenderTask
} from "pdfjs-dist"
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url"
import "pdfjs-dist/web/pdf_viewer.css"

import { useNear } from "#web/chat/near"
import { fromBase64 } from "@/lib/base64"
import { DEVICE_TOKEN } from "@/store/shell"
import { downloadBlob, mediaError, mediaRequest, UNAVAILABLE } from "./client"
import { sourceUrl } from "@/media/source"
import { useMediaTarget, useMediaWorktree } from "./context"
import type { PdfMedia } from "@/media/model"
import "./pdf.css"

GlobalWorkerOptions.workerSrc = workerUrl
const THUMBNAIL_WIDTH = 88
const MAX_PAGE_EDGE = 4096
const EMPTY_PAGES: number[] = []
const PDF_TYPE = "application/pdf"

function PdfPage({
  document,
  page,
  width,
  text = false
}: {
  document: PDFDocumentProxy
  page: number
  width: number
  text?: boolean
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const layer = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  const [ratio, setRatio] = useState(1.414)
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
        if (active) setError(mediaError(error))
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
  return (
    <div
      className="pdf-page"
      style={{ width, height: width * ratio }}
      data-testid={text ? "pdf-page" : undefined}
    >
      <canvas ref={canvas} aria-label={`Page ${page}`} />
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
  select
}: {
  document: PDFDocumentProxy
  page: number
  selected: boolean
  select: () => void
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
          <PdfPage document={document} page={page} width={THUMBNAIL_WIDTH} />
        ) : (
          <div style={{ width: THUMBNAIL_WIDTH, height: THUMBNAIL_WIDTH * 1.414 }} />
        )}
        <span>{page}</span>
      </button>
    </div>
  )
}

/** Shows `item`, or the PDF whose bytes `data` holds in base64. */
export default function PdfViewer({ item, data }: { item: PdfMedia; data?: string }) {
  const [document, setDocument] = useState<PDFDocumentProxy | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [downloading, setDownloading] = useState(false)
  const [page, setPage] = useState(1)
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
  let url: string | null = null
  let sourceError = UNAVAILABLE
  try {
    url = item.source ? sourceUrl(item.source, worktree(), node, instance) : null
  } catch (error) {
    sourceError = mediaError(error)
  }
  useEffect(() => {
    let active = true
    setDocument(null)
    setPage(1)
    setError(null)
    if (!url && !data) {
      setError(sourceError)
      return
    }
    const token = localStorage.getItem(DEVICE_TOKEN)
    const loading = getDocument({
      ...(data
        ? { data: fromBase64(data) }
        : { url: url!, httpHeaders: token ? { Authorization: `Bearer ${token}` } : {}, withCredentials: false }),
      disableStream: true,
      disableAutoFetch: true,
      rangeChunkSize: 64 * 1024,
      disableFontFace: true,
      useSystemFonts: true,
      useWasm: false
    })
    loading.onPassword = () => {
      if (active)
        setError("This PDF is password-protected. Download it to open it in a PDF reader.")
      active = false
      void loading.destroy()
    }
    void loading.promise
      .then((pdf) => {
        if (active) setDocument(pdf)
      })
      .catch((error) => {
        if (active) setError(mediaError(error))
      })
    return () => {
      active = false
      void loading.destroy()
    }
  }, [url, data, sourceError])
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
        if (active) setError(mediaError(error))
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
            if (data) return downloadBlob(new Blob([fromBase64(data)], { type: PDF_TYPE }), name)
            if (!url) return
            setDownloading(true)
            void mediaRequest(url)
              .then((response) => response.blob())
              .then((blob) => downloadBlob(blob, name))
              .catch((error) => setError(mediaError(error)))
              .finally(() => setDownloading(false))
          }}
        >
          <DownloadIcon className="size-4" />
        </button>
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
              text
            />
          )}
        </div>
      </div>
    </div>
  )
}
