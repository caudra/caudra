import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import {
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ChevronUpIcon,
  DownloadIcon,
  ListIcon,
  MinusIcon,
  PlusIcon,
  PrinterIcon,
  SearchIcon,
  XIcon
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
import { scrollerOf } from "#web/lib/scroller"
import { choiceSetting } from "#web/lib/choice-setting"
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
import { findMatches, highlight } from "./pdf-find"
import {
  anchorAt,
  anchoredAt,
  mostShown,
  reveal,
  showsThumbnails,
  THUMBNAIL_CHOICES,
  type Anchor,
  type Pages
} from "./pdf-layout"
import "./pdf.css"

GlobalWorkerOptions.workerSrc = workerUrl
const THUMBNAIL_WIDTH = 88
const MAX_PAGE_EDGE = 4096
const EMPTY_COUNTS: number[] = []
/** An A4 page's height to its width, which a page is drawn at until its own is known. */
const A4_RATIO = 1.414
/** The room left above a page the view goes to, as wide as the gap between pages. */
const PAGE_GAP = 16
const SEARCH_DELAY_MS = 200
/** How far below the view's top edge a match the view goes to shows. */
const MATCH_MARGIN = 48
const thumbnailSetting = choiceSetting("caudra-pdf-thumbnails", THUMBNAIL_CHOICES, "auto")
const PDF_TYPE = "application/pdf"
const RANGE_CHUNK_BYTES = 64 * 1024
/** A worktree file's ranges are larger, since each pays for an admission and a path check on the
 * server. */
const FILE_RANGE_CHUNK_BYTES = 256 * 1024
const FILE_CHANGED = "This PDF changed on disk. Open it again to see the new version."

/** Marks over a page, in its own units, and the indexes of those drawn faintly. */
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

/** The pages in the scroller `view`, each its child in order. */
function pagesIn(view: HTMLElement): Pages {
  const slot = (index: number) => view.children[index] as HTMLElement
  return {
    count: view.children.length,
    top: (index) => slot(index).offsetTop,
    bottom: (index) => slot(index).offsetTop + slot(index).offsetHeight
  }
}

/** What a page marks of a search: every match of `term`, the `selected` one apart, and the
 * `revision` of the step that selected it. */
type PageFind = { term: string; selected?: number; revision: number }

export function PdfPage({
  document,
  page,
  width,
  ratio,
  measured,
  changed,
  text = false,
  marks,
  find
}: {
  document: PDFDocumentProxy
  page: number
  width: number
  /** The page's height to its width, as far as it is known. */
  ratio: number
  /** Hears the page's own height to its width once it loads. */
  measured: (page: number, ratio: number) => void
  /** Hears when the page's bytes were refused because the file changed. */
  changed: () => void
  text?: boolean
  marks?: PageMarks
  find?: PageFind
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const overlay = useRef<HTMLCanvasElement>(null)
  const layer = useRef<HTMLDivElement>(null)
  const [error, setError] = useState<string | null>(null)
  /** The page at the editor's scale, which marks are sized against wherever they show. */
  const [view, setView] = useState<PageView | null>(null)
  /** The text layer's spans, and the text items each shows. */
  const [spans, setSpans] = useState<{ list: HTMLElement[]; items: string[] } | null>(null)
  /** The step whose match the view last went to. */
  const shownStep = useRef<string | null>(null)
  useEffect(() => {
    let active = true
    let render: RenderTask | undefined
    let textLayer: TextLayer | undefined
    setError(null)
    setSpans(null)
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
        measured(page, original.height / original.width)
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
        const drawn = new TextLayer({
          textContentSource: pdfPage.streamTextContent(),
          container: layer.current,
          viewport
        })
        textLayer = drawn
        await drawn.render()
        if (active) setSpans({ list: drawn.textDivs, items: drawn.textContentItemsStr })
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
    if (!spans) return
    const selected = highlight(spans.list, spans.items, find?.term ?? "", find?.selected)
    const step = find?.selected === undefined ? null : `${find.revision}`
    const scroller = selected && scrollerOf(selected)
    if (scroller && step !== shownStep.current) reveal(scroller, selected, MATCH_MARGIN)
    shownStep.current = step
  }, [spans, find?.term, find?.selected, find?.revision])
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
    <div className="pdf-page" style={{ width, height: width * ratio }}>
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

/** A page in the viewer's column, sized to it, and drawn while it is near the view. */
function PdfSlot({
  current,
  ...props
}: Omit<Parameters<typeof PdfPage>[0], "text"> & { current: boolean }) {
  const { ref, near } = useNear()
  return (
    <div
      ref={ref}
      className="pdf-slot"
      data-testid="pdf-page"
      data-page={props.page}
      data-current={current ? "" : undefined}
      style={{ width: props.width, height: props.width * props.ratio }}
    >
      {near && <PdfPage {...props} text />}
    </div>
  )
}

function PdfThumbnail({
  document,
  page,
  ratio,
  measured,
  selected,
  select,
  changed
}: {
  document: PDFDocumentProxy
  page: number
  ratio: number
  measured: (page: number, ratio: number) => void
  selected: boolean
  select: () => void
  changed: () => void
}) {
  const { ref, element, near } = useNear()
  useEffect(() => {
    const strip = element?.parentElement
    if (selected && strip) reveal(strip, element)
  }, [element, selected])
  return (
    <div ref={ref}>
      <button
        className={`pdf-thumbnail ${selected ? "pdf-selected" : ""}`}
        aria-label={`Go to page ${page}`}
        aria-current={selected ? "page" : undefined}
        onClick={select}
      >
        {near ? (
          <PdfPage
            document={document}
            page={page}
            width={THUMBNAIL_WIDTH}
            ratio={ratio}
            measured={measured}
            changed={changed}
          />
        ) : (
          <div style={{ width: THUMBNAIL_WIDTH, height: THUMBNAIL_WIDTH * ratio }} />
        )}
        <span>{page}</span>
      </button>
    </div>
  )
}

/** Shows `item`, or the PDF whose bytes `data` holds, as they are or in base64, as one column of
 * pages that draws the pages near the view. A worktree file is read in ranges of one version: the
 * one its source names, after which `changed` hears when the file has left it, or else the one a
 * probe finds, read again once the file has left it. An owner that keeps the page shown passes it
 * as `page` and hears each move through `onPage`, draws `marks` over the pages they are keyed by,
 * adds `actions` to the toolbar, and reaches the PDF through `onLoad`. With `keepPage`, the pages
 * shown stay until new bytes load, which then keep the place read, where it still exists, rather
 * than going to page 1. */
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
  marks?: ReadonlyMap<number, PageMarks>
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
  const [width, setWidth] = useState(600)
  /** The size of the room the thumbnail strip and the pages share. */
  const [room, setRoom] = useState({ width: 0, height: 0 })
  /** Each page's height to its width, once the page has loaded. */
  const [ratios, setRatios] = useState<ReadonlyMap<number, number>>(new Map())
  const [finding, setFinding] = useState(false)
  const [query, setQuery] = useState("")
  /** How many matches each page holds, by page. */
  const [found, setFound] = useState({ counts: EMPTY_COUNTS, scanning: false })
  const [match, setMatch] = useState(0)
  /** Counts each step to a match, so the view goes to it even when it was the match before. */
  const [revision, setRevision] = useState(0)
  const body = useRef<HTMLDivElement>(null)
  const stage = useRef<HTMLDivElement>(null)
  const findInput = useRef<HTMLInputElement>(null)
  const findButton = useRef<HTMLButtonElement>(null)
  /** What had focus before the find bar opened, which gets it back once it closes. */
  const findOrigin = useRef<HTMLElement | null>(null)
  /** The page the view shows, or was sent to. */
  const shownPage = useRef(1)
  /** Where the view was sent, until the reader scrolls it elsewhere. */
  const sentTo = useRef<number | null>(null)
  /** Where the view's top edge sits, which it keeps while pages change size. */
  const anchor = useRef<Anchor | null>(null)
  /** With `keepPage`, the loading task of the document shown, kept until another replaces it. */
  const shownTask = useRef<PDFDocumentLoadingTask | null>(null)
  /** The task of the document just replaced, destroyed once its pages let go of it. */
  const retired = useRef<PDFDocumentLoadingTask | null>(null)
  const thumbnailChoice = thumbnailSetting.use()
  const thumbnails = showsThumbnails(thumbnailChoice, document?.numPages ?? 0, room)
  const pageWidth = Math.min(width, 1000) * zoom
  const estimate = ratios.get(1) ?? A4_RATIO
  const term = finding ? query.trim() : ""
  const matches = useMemo(
    () => found.counts.flatMap((count, index) => Array.from({ length: count }, (_, at) => ({ page: index + 1, at }))),
    [found.counts]
  )
  const selected = matches[match]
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
  const measured = (number: number, ratio: number) =>
    setRatios((known) => (known.get(number) === ratio ? known : new Map(known).set(number, ratio)))
  useEffect(() => {
    const controller = new AbortController()
    let loading: PDFDocumentLoadingTask | undefined
    if (!keepPage) {
      setDocument(null)
      setRatios(new Map())
      sentTo.current = null
      anchor.current = null
      shownPage.current = 1
      setPage(1)
    }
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
      if (keepPage) {
        retired.current = shownTask.current
        shownTask.current = task
      }
      setDocument(pdf)
      if (keepPage && page > pdf.numPages) setPage(pdf.numPages)
      onLoad?.({ pages: pdf.numPages, draw: (number) => drawPage(pdf, number) })
    })().catch((error) => {
      if (!controller.signal.aborted) failed(error)
    })
    return () => {
      controller.abort()
      onLoad?.(null)
      if (loading !== shownTask.current) void loading?.destroy()
    }
  }, [url, version, data, sourceError, reloads])
  useEffect(() => {
    void retired.current?.destroy()
    retired.current = null
  }, [document])
  useEffect(() => () => void shownTask.current?.destroy(), [])
  useEffect(() => {
    if (!stage.current || !body.current) return
    const observer = new ResizeObserver((entries) => {
      for (const { target, contentRect } of entries) {
        if (target === stage.current) setWidth(Math.max(120, contentRect.width - 32))
        else setRoom({ width: target.clientWidth, height: target.clientHeight })
      }
    })
    observer.observe(stage.current)
    observer.observe(body.current)
    return () => observer.disconnect()
  }, [document])
  useLayoutEffect(() => {
    const view = stage.current
    if (!view?.children.length || !anchor.current) return
    view.scrollTop = anchoredAt(pagesIn(view), anchor.current)
    if (sentTo.current !== null) sentTo.current = view.scrollTop
  }, [pageWidth, ratios])
  useLayoutEffect(() => {
    const view = stage.current
    const slot = view?.children[page - 1]
    if (!view || !(slot instanceof HTMLElement) || page === shownPage.current) return
    shownPage.current = page
    view.scrollTop = slot.offsetTop - PAGE_GAP
    sentTo.current = view.scrollTop
    anchor.current = anchorAt(pagesIn(view), view.scrollTop)
  }, [page, document])
  useEffect(() => {
    let active = true
    if (!document || !term) {
      setFound({ counts: EMPTY_COUNTS, scanning: false })
      return
    }
    setFound({ counts: EMPTY_COUNTS, scanning: true })
    const timer = setTimeout(() => {
      void (async () => {
        const counts: number[] = []
        for (let number = 1; number <= document.numPages && active; number++) {
          const text = await (await document.getPage(number)).getTextContent()
          if (!active) return
          counts.push(findMatches(text.items.flatMap((item) => ("str" in item ? [item.str] : [])), term).length)
        }
        if (!active) return
        const pages = counts.flatMap((count, index) => Array<number>(count).fill(index + 1))
        const first = Math.max(0, pages.findIndex((number) => number >= shownPage.current))
        setFound({ counts, scanning: false })
        setMatch(first)
        setRevision((count) => count + 1)
        if (pages[first]) setPage(pages[first])
      })().catch((error) => {
        if (active) failed(error)
      })
    }, SEARCH_DELAY_MS)
    return () => {
      active = false
      clearTimeout(timer)
    }
  }, [document, term])
  const goTo = (value: number) => {
    if (document && Number.isFinite(value))
      setPage(Math.max(1, Math.min(document.numPages, Math.floor(value))))
  }
  const scrolled = () => {
    const view = stage.current
    if (!view?.children.length) return
    const pages = pagesIn(view)
    anchor.current = anchorAt(pages, view.scrollTop)
    if (sentTo.current !== null && Math.abs(view.scrollTop - sentTo.current) < 1) return
    sentTo.current = null
    const shown = mostShown(pages, view.scrollTop, view.scrollTop + view.clientHeight) + 1
    if (shown === shownPage.current) return
    shownPage.current = shown
    setPage(shown)
  }
  const openFind = (origin: EventTarget | null) => {
    if (!finding) findOrigin.current = origin instanceof HTMLElement ? origin : null
    setFinding(true)
    findInput.current?.focus()
    findInput.current?.select()
  }
  const closeFind = () => {
    setFinding(false)
    ;(findOrigin.current?.isConnected ? findOrigin.current : findButton.current)?.focus()
  }
  const step = (direction: number) => {
    if (!matches.length) return
    const next = (match + direction + matches.length) % matches.length
    setMatch(next)
    setRevision((count) => count + 1)
    goTo(matches[next]!.page)
  }
  const keyDown = (event: KeyboardEvent) => {
    if (!(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== "f") return
    event.preventDefault()
    openFind(event.target)
  }
  const findKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Enter") step(event.shiftKey ? -1 : 1)
    else if (event.key === "Escape") closeFind()
    else return
    event.preventDefault()
    event.stopPropagation()
  }
  useEffect(() => {
    if (!finding) return
    findInput.current?.focus()
    findInput.current?.select()
  }, [finding])
  return (
    <div className="pdf-viewer" data-testid="pdf-viewer" onKeyDown={keyDown}>
      <div className="media-toolbar">
        <button
          className="media-action"
          aria-label="Page thumbnails"
          aria-pressed={thumbnails}
          onClick={() => thumbnailSetting.set(thumbnails ? "closed" : "open")}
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
          ref={findButton}
          className="media-action"
          aria-label="Find in PDF"
          aria-expanded={finding}
          disabled={!document}
          onClick={(event) => (finding ? closeFind() : openFind(event.currentTarget))}
        >
          <SearchIcon className="size-4" />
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
      {finding && (
        <div role="search" aria-label="Find in PDF" className="media-toolbar">
          <input
            ref={findInput}
            aria-label="Find in PDF"
            placeholder="Find in PDF"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={findKeyDown}
            className="min-w-0 flex-1 rounded border bg-background px-2 py-1"
          />
          {term && (
            <span className="text-xs whitespace-nowrap" role="status" aria-live="polite">
              {found.scanning
                ? "Searching…"
                : matches.length
                  ? `${match + 1} of ${matches.length}`
                  : "No matches"}
            </span>
          )}
          <button
            className="media-action"
            aria-label="Previous match"
            title="Previous match (Shift+Enter)"
            disabled={!matches.length}
            onClick={() => step(-1)}
          >
            <ChevronUpIcon className="size-4" />
          </button>
          <button
            className="media-action"
            aria-label="Next match"
            title="Next match (Enter)"
            disabled={!matches.length}
            onClick={() => step(1)}
          >
            <ChevronDownIcon className="size-4" />
          </button>
          <button className="media-action" aria-label="Close find" title="Close find (Escape)" onClick={closeFind}>
            <XIcon className="size-4" />
          </button>
        </div>
      )}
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
      <div ref={body} className="pdf-body">
        {document && thumbnails && (
          <nav className="pdf-thumbnails" aria-label="PDF pages">
            {Array.from({ length: document.numPages }, (_, index) => (
              <PdfThumbnail
                key={index}
                document={document}
                page={index + 1}
                ratio={ratios.get(index + 1) ?? estimate}
                measured={measured}
                selected={page === index + 1}
                select={() => goTo(index + 1)}
                changed={stale}
              />
            ))}
          </nav>
        )}
        <div ref={stage} className="pdf-stage" tabIndex={0} onScroll={scrolled}>
          {document &&
            Array.from({ length: document.numPages }, (_, index) => (
              <PdfSlot
                key={index}
                document={document}
                page={index + 1}
                current={page === index + 1}
                width={pageWidth}
                ratio={ratios.get(index + 1) ?? estimate}
                measured={measured}
                changed={stale}
                marks={marks?.get(index + 1)}
                find={
                  term
                    ? {
                        term,
                        selected: selected?.page === index + 1 ? selected.at : undefined,
                        revision
                      }
                    : undefined
                }
              />
            ))}
        </div>
      </div>
    </div>
  )
}
