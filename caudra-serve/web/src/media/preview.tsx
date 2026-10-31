import { lazy, Suspense } from "react"

import type { MediaItem } from "./model"

const ImageViewer = lazy(() => import("./image-viewer"))
const PdfViewer = lazy(() => import("./pdf-viewer"))
const HtmlPreview = lazy(() => import("./html-preview"))
const TablePreview = lazy(() => import("./table-preview"))
const SvgPreview = lazy(() => import("./svg-preview"))
const MarkdownPreview = lazy(() => import("./markdown-preview"))
const PlaybackPreview = lazy(() => import("./playback-preview"))

export default function Preview({ item, contents }: { item: MediaItem; contents?: string }) {
  return (
    <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
      {item.kind === "image" ? (
        <ImageViewer item={item} />
      ) : item.kind === "pdf" ? (
        <PdfViewer item={item} />
      ) : item.kind === "html" ? (
        <HtmlPreview item={item} panel />
      ) : item.kind === "csv" || item.kind === "tsv" ? (
        <TablePreview item={item} contents={contents} />
      ) : item.kind === "svg" ? (
        <SvgPreview item={item} contents={contents} />
      ) : item.kind === "markdown" ? (
        <MarkdownPreview item={item} contents={contents} />
      ) : (
        <PlaybackPreview item={item} />
      )}
    </Suspense>
  )
}
