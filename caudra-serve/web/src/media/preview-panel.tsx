import { lazy, Suspense, useEffect, useMemo, useState } from "react"

import { isSignedIn } from "#web/lib/server-status"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import { EMPTY_TRANSCRIPT, itemsOf } from "@/chat/reducer"
import { useMediaTarget } from "./context"
import { mediaError, mediaRequest } from "./client"
import { previewKind, sessionMedia, type MediaItem } from "@/media/model"
import { mediaUrl } from "@/media/schema"
const Preview = lazy(() => import("./preview"))

export default function PreviewPanel() {
  const { search, sessionId } = usePanel()
  const { node, instance } = useMediaTarget(sessionId)
  const online = useApp((state) => state.connection === "online")
  const signedIn = useApp(isSignedIn)
  const entities = useApp((state) => ((sessionId ? state.sessions[sessionId] : null) ?? EMPTY_TRANSCRIPT).entities)
  const turns = useApp((state) => ((sessionId ? state.sessions[sessionId] : null) ?? EMPTY_TRANSCRIPT).turns)
  const known = useMemo(() => {
    const item = sessionMedia(itemsOf({ entities, turns })).find(
      (item) => item.source?.type === "media" && item.source.sha256 === search.media
    )
    if (item?.source?.type !== "media") return item
    return { ...item, source: { ...item.source, node: item.source.node ?? node, instance: item.source.instance ?? instance } }
  }, [entities, turns, search.media, node, instance])
  const [resolved, setResolved] = useState<{
    hash: string
    item?: MediaItem
    error?: string
  } | null>(null)
  useEffect(() => {
    if (!search.media || known || !online) return
    const hash = search.media
    const controller = new AbortController()
    void mediaRequest(mediaUrl(hash, node, instance), { method: "HEAD", signal: controller.signal })
      .then((response) => {
        const type = response.headers.get("content-type")?.split(";")[0]
        const source = {
          type: "media" as const,
          node,
          instance,
          sha256: hash,
          bytes: Number(response.headers.get("content-length")) || 0
        }
        const kind = previewKind({ contentType: type })
        if (!kind) throw new Error("This media format cannot be previewed.")
        const title = `${kind.toUpperCase()} preview`
        const item: MediaItem =
          kind === "pdf" ? { kind, title, source, pages: 0 } : { kind, title, source }
        if (!controller.signal.aborted) setResolved({ hash, item })
      })
      .catch((error) => {
        if (!controller.signal.aborted) setResolved({ hash, error: mediaError(error) })
      })
    return () => controller.abort()
  }, [search.media, known, online, node, instance])
  const result = resolved?.hash === search.media ? resolved : null
  const item = known ?? result?.item
  if (!signedIn) return <p className="media-placeholder">Sign in to view media.</p>
  if (!search.media)
    return <p className="media-placeholder">Open media from the conversation to preview it here.</p>
  if (!item)
    return (
      <p className="media-placeholder" role="status">
        {result?.error ?? "Loading preview…"}
      </p>
    )
  return (
    <div className="flex min-h-0 flex-1 flex-col" data-testid="media-panel">
      <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
        <Preview key={search.media} item={item} />
      </Suspense>
    </div>
  )
}
