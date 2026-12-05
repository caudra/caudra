import { lazy, Suspense } from "react"

import type { MediaItem } from "@/media/model"
import type { LiveSheet } from "@/media/sheet"
import type { PreviewSync } from "./preview-sync"

const ImageViewer = lazy(() => import("./image-viewer"))
const PdfViewer = lazy(() => import("./pdf-viewer"))
const HtmlPreview = lazy(() => import("./html-preview"))
const TablePreview = lazy(() => import("./table-preview"))
const SvgPreview = lazy(() => import("./svg-preview"))
const MarkdownPreview = lazy(() => import("./markdown-preview"))
const PlaybackPreview = lazy(() => import("./playback-preview"))
const SheetViewer = lazy(() => import("./sheet-viewer"))
const DrawingViewer = lazy(() => import("./drawing-viewer"))

/** `item` in the viewer of its kind. A workbook that is `live` shows its file, which the person
 * may edit. `changed` hears when a worktree file whose source names a version has left it. A page
 * fills a `panel` unless it sits in the chat, and a page or Markdown keeps its scroll in step with
 * an editor through `sync` and opens the worktree files its links name through `onOpenFile`. */
export default function Preview({
  item,
  contents,
  live,
  changed,
  panel = true,
  sync,
  onOpenFile
}: {
  item: MediaItem
  contents?: string
  live?: LiveSheet | null
  changed?: () => void
  panel?: boolean
  sync?: PreviewSync
  onOpenFile?: (path: string, fragment: string | null) => void
}) {
  return (
    <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
      {item.kind === "image" ? (
        <ImageViewer item={item} />
      ) : item.kind === "pdf" ? (
        <PdfViewer item={item} changed={changed} />
      ) : item.kind === "html" ? (
        <HtmlPreview item={item} panel={panel} contents={contents} sync={sync} onOpenFile={onOpenFile} />
      ) : item.kind === "csv" || item.kind === "tsv" ? (
        <TablePreview item={item} contents={contents} />
      ) : item.kind === "svg" ? (
        <SvgPreview item={item} />
      ) : item.kind === "markdown" ? (
        <MarkdownPreview item={item} contents={contents} sync={sync} onOpenFile={onOpenFile} />
      ) : item.kind === "sheet" ? (
        <SheetViewer item={item} live={live} />
      ) : item.kind === "drawing" ? (
        <DrawingViewer item={item} />
      ) : (
        <PlaybackPreview item={item} changed={changed} />
      )}
    </Suspense>
  )
}
