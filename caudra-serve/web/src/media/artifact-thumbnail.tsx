import { useEffect, useRef, useState } from "react"
import { AppWindowIcon, FileTextIcon, FilmIcon, ImageIcon, MusicIcon, PenLineIcon, ShapesIcon, TableIcon, type LucideIcon } from "lucide-react"

import { useNear, useNearOf } from "#web/chat/near"
import { useResolvedTheme } from "#web/components/theme"
import { turns } from "#web/lib/turns"
import { mediaKey, type DrawingMedia, type FileMedia, type HtmlMedia, type ImageSource, type MediaItem, type MediaSource, type PreviewKind } from "@/media/model"
import { randomId } from "@/lib/random-id"
import type { SheetPreview } from "@/media/schema"
import { sourceUrl } from "@/media/source"
import { frameTicket, mediaRequest, svgDataUrl } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { CARD_PIXELS, itemPicture, pictureKey, usePicture } from "./drawing-render"
import { frameTheme } from "./frame-messages"
import { images } from "./image-store"
import { mintPage, pageFile, releasePage, type PageSource } from "./page-client"
import { usePreviewText } from "./resource"
import { SheetGrid } from "./sheet-grid"
import { useImageUrl } from "./use-image-url"

const KIND_ICONS: Record<PreviewKind, LucideIcon> = {
  image: ImageIcon,
  svg: ShapesIcon,
  html: AppWindowIcon,
  pdf: FileTextIcon,
  markdown: FileTextIcon,
  csv: TableIcon,
  tsv: TableIcon,
  sheet: TableIcon,
  drawing: PenLineIcon,
  audio: MusicIcon,
  video: FilmIcon
}
/** How much of a text file its picture shows. */
const TEXT_BYTES = 4 * 1024
const PDF_WIDTH = 480
/** Pages run only this close to the part of the gallery in view, and stop once they leave it. */
const PAGE_MARGIN = "60px"
const PICTURE = "absolute inset-0 size-full object-contain"

/** Pictures that take the page's own thread to draw, one at a time. */
const pictures = turns(Infinity, "")

/** A small still picture of `item`, or a live one of a page, over an icon of its kind, which shows
 * until the picture does and where there is none. It takes no clicks, keys or focus. */
export function ArtifactThumbnail({ item, className }: { item: MediaItem; className: string }) {
  const { ref, element, near } = useNear<HTMLDivElement>()
  const [seen, setSeen] = useState(false)
  if (near && !seen) setSeen(true)
  const Icon = KIND_ICONS[item.kind]
  return (
    <div ref={ref} aria-hidden inert className={`artifact-thumbnail ${className}`} data-kind={item.kind}>
      <Icon className="artifact-thumbnail-icon" />
      {seen && <Picture item={item} near={near} element={element} />}
    </div>
  )
}

function Picture({ item, near, element }: { item: MediaItem; near: boolean; element: Element | null }) {
  switch (item.kind) {
    case "image":
      return <StoredImage source={item.source} near={near} />
    case "svg":
      return <SvgPicture item={item} />
    case "html":
      return <PagePicture item={item} element={element} />
    case "pdf":
      return item.source && <PdfPicture source={item.source} near={near} />
    case "drawing":
      return item.source.type === "media" ? <DrawingPicture item={item} hash={item.source.sha256} near={near} /> : null
    case "sheet":
      return item.preview ? <Cells preview={item.preview} /> : null
    case "csv":
    case "tsv":
    case "markdown":
      return <Text item={item} />
    default:
      return null
  }
}

function Shown({ url }: { url: string | undefined }) {
  return url === undefined ? null : <img className={PICTURE} src={url} alt="" decoding="async" draggable={false} />
}

function StoredImage({ source, near }: { source: ImageSource; near: boolean }) {
  return <Shown url={useImageUrl(source, near).url} />
}

function SvgPicture({ item }: { item: FileMedia }) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const [url, setUrl] = useState<string>()
  const source = useRef(item.source)
  source.current = item.source
  const key = mediaKey(item)
  useEffect(() => {
    const controller = new AbortController()
    void mediaRequest(sourceUrl(source.current, worktree(), node), { signal: controller.signal })
      .then((response) => response.blob())
      .then(svgDataUrl)
      .then((next) => {
        if (!controller.signal.aborted) setUrl(next)
      })
      .catch(() => {})
    return () => controller.abort()
  }, [key, worktree, node])
  return <Shown url={url} />
}

/** The picture kept under `key`, drawn by `draw` in its turn once `near`. */
function useDrawn(key: string, near: boolean, draw: (signal: AbortSignal) => Promise<Blob>): string | undefined {
  const url = usePicture(key)
  const latest = useRef(draw)
  latest.current = draw
  const missing = url === undefined
  useEffect(() => {
    if (!missing || !near) return
    const controller = new AbortController()
    void pictures.run(() => latest.current(controller.signal), controller.signal).catch(() => {})
    return () => controller.abort()
  }, [key, missing, near])
  return url
}

function DrawingPicture({ item, hash, near }: { item: DrawingMedia; hash: string; near: boolean }) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const session = useMediaSession()
  const options = { theme: useResolvedTheme(), pixels: CARD_PIXELS, camera: item.camera }
  return <Shown url={useDrawn(pictureKey(hash, options), near, (signal) => itemPicture(item, { tree: worktree(), node, session }, options, signal))} />
}

function PdfPicture({ source, near }: { source: MediaSource; near: boolean }) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  // A file may change under its name, so each time the picture mounts it is drawn again.
  const [mounted] = useState(() => (source.type === "media" ? source.sha256 : randomId()))
  const key = `pdf:${mounted}`
  const url = useDrawn(key, near, (signal) =>
    images.read(key, async (reading) => {
      const { firstPagePicture } = await import("./pdf-document")
      return { blob: await firstPagePicture(source, { tree: worktree(), node }, PDF_WIDTH, reading), etag: null }
    }, { signal })
  )
  return <Shown url={url} />
}

function Cells({ preview }: { preview: SheetPreview }) {
  return (
    <div className="artifact-thumbnail-text">
      <SheetGrid preview={preview} />
    </div>
  )
}

function Text({ item }: { item: FileMedia }) {
  const { text } = usePreviewText(item, undefined, TEXT_BYTES)
  return text ? <pre className="artifact-thumbnail-text p-4 text-xs whitespace-pre-wrap">{text}</pre> : null
}

function PagePicture({ item, element }: { item: HtmlMedia; element: Element | null }) {
  const inView = useNearOf(element, PAGE_MARGIN)
  return inView && <LivePage item={item} />
}

/** The page of `item`, drawn at a desktop's width and shrunk. */
function LivePage({ item }: { item: HtmlMedia }) {
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const frame = useRef<HTMLIFrameElement>(null)
  const [url, setUrl] = useState<string | null>(null)
  const [loaded, setLoaded] = useState(false)
  const source = useRef(item.source)
  source.current = item.source
  const key = mediaKey(item)
  useEffect(() => {
    const controller = new AbortController()
    const { signal } = controller
    let release = () => {}
    setLoaded(false)
    const shown = source.current
    const opened =
      shown.type === "media"
        ? frameTicket(shown.sha256, signal, mediaRequest, shown.node ?? node, session)
        : worktreePage(shown)
    async function worktreePage(shown: PageSource) {
      const page = await mintPage(pageFile(shown, worktree(), node), { remote: "default" }, signal)
      release = () => releasePage(page)
      if (signal.aborted) release()
      return page.url
    }
    opened.then(
      (next) => {
        if (!signal.aborted) setUrl(next)
      },
      () => {}
    )
    return () => {
      controller.abort()
      release()
    }
  }, [key, worktree, node, session])
  useEffect(() => {
    if (loaded && item.source.type === "media") frame.current?.contentWindow?.postMessage(frameTheme(), "*")
  }, [loaded, theme])
  return url === null ? null : (
    <iframe
      ref={frame}
      src={url}
      title=""
      tabIndex={-1}
      sandbox="allow-scripts"
      referrerPolicy="no-referrer"
      className="artifact-thumbnail-page"
      data-loaded={loaded || undefined}
      onLoad={() => setLoaded(true)}
    />
  )
}
