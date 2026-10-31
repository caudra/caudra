import { lazy, Suspense, useEffect, useMemo, useState } from "react"

import { usePanel } from "@/router"
import { useApp } from "@/store"
import type { ChatItem } from "@/chat/types"
import { mediaError, mediaRequest } from "./client"
import { sessionMedia, type MediaItem } from "./model"
import { mediaUrl } from "./schema"
import HtmlPreview from "./html-preview"

const ImageViewer = lazy(() => import("./image-viewer"))
const PdfViewer = lazy(() => import("./pdf-viewer"))
const EMPTY_ITEMS: ChatItem[] = []

export default function PreviewPanel() {
  const { search, sessionId } = usePanel()
  const online = useApp((state) => state.connection === "online")
  const items = useApp(
    (state) => (sessionId ? state.sessions[sessionId]?.items : null) ?? EMPTY_ITEMS
  )
  const known = useMemo(
    () =>
      sessionMedia(items).find(
        (item) => item.source?.type === "media" && item.source.sha256 === search.media
      ),
    [items, search.media]
  )
  const [resolved, setResolved] = useState<{
    hash: string
    item?: MediaItem
    error?: string
  } | null>(null)
  useEffect(() => {
    if (!search.media || known || !online) return
    const hash = search.media
    const controller = new AbortController()
    void mediaRequest(mediaUrl(hash), { method: "HEAD", signal: controller.signal })
      .then((response) => {
        const type = response.headers.get("content-type")?.split(";")[0]
        const source = {
          type: "media" as const,
          sha256: hash,
          bytes: Number(response.headers.get("content-length")) || 0
        }
        let item: MediaItem
        if (type === "text/html") item = { kind: "html", title: "HTML preview", source }
        else if (type === "application/pdf")
          item = { kind: "pdf", title: "PDF document", source, pages: 0 }
        else if (type?.startsWith("image/")) item = { kind: "image", title: "Image", source }
        else throw new Error("This media format cannot be previewed.")
        if (!controller.signal.aborted) setResolved({ hash, item })
      })
      .catch((error) => {
        if (!controller.signal.aborted) setResolved({ hash, error: mediaError(error) })
      })
    return () => controller.abort()
  }, [search.media, known, online])
  const result = resolved?.hash === search.media ? resolved : null
  const item = known ?? result?.item
  if (!online) return <p className="media-placeholder">Sign in to view media.</p>
  if (!search.media)
    return (
      <p className="media-placeholder">
        Open an image, PDF, or HTML preview from the conversation.
      </p>
    )
  if (!item)
    return (
      <p className="media-placeholder" role="status">
        {result?.error ?? "Loading preview…"}
      </p>
    )
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="media-panel">
      <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
        {item.kind === "html" ? (
          <HtmlPreview key={search.media} item={item} panel />
        ) : item.kind === "pdf" ? (
          <PdfViewer key={search.media} item={item} />
        ) : (
          <ImageViewer key={search.media} item={item} />
        )}
      </Suspense>
    </div>
  )
}
