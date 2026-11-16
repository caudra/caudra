import { lazy, Suspense, useEffect, useRef, useState } from "react"
import { FileTextIcon, ImageIcon } from "lucide-react"

import { useNear } from "@/chat/near"
import { imageBlob, mediaError } from "./client"
import { useMedia, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { mediaKey, type ImageMedia, type MediaItem } from "./model"

const HtmlPreview = lazy(() => import("./html-preview"))
const THUMBNAIL_WIDTH = 640

export function ImageThumbnail({ item }: { item: ImageMedia }) {
  const { ref, near } = useNear<HTMLSpanElement>()
  const canvas = useRef<HTMLCanvasElement>(null)
  const [status, setStatus] = useState("Loading image…")
  const media = useMedia()
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const tree = useMediaWorktreeKey()
  const treeKey = item.source.type === "file" ? tree : ""
  const key = mediaKey(item)
  const source = useRef(item.source)
  source.current = item.source
  useEffect(() => {
    if (!near) return
    const controller = new AbortController()
    setStatus("Loading image…")
    void imageBlob(source.current, controller.signal, worktree(), node, instance)
      .then((blob) => createImageBitmap(blob, { resizeWidth: THUMBNAIL_WIDTH }))
      .then((bitmap) => {
        try {
          if (controller.signal.aborted || !canvas.current) return
          canvas.current.width = bitmap.width
          canvas.current.height = bitmap.height
          canvas.current.getContext("2d")?.drawImage(bitmap, 0, 0)
          setStatus("")
        } finally {
          bitmap.close()
        }
      })
      .catch((error) => {
        if (!controller.signal.aborted) setStatus(mediaError(error))
      })
    return () => {
      controller.abort()
      if (canvas.current) canvas.current.width = 0
    }
  }, [key, near, worktree, treeKey, node, instance])
  const dimensions = item.source.type === "media" ? item.source : null
  return (
    <span ref={ref} className="my-2 block">
      <button
        className="media-thumbnail focus-visible:outline-2 focus-visible:outline-ring"
        style={{
          aspectRatio:
            dimensions?.width && dimensions.height ? dimensions.width / dimensions.height : 4 / 3
        }}
        aria-label={`Open image: ${item.title}`}
        onClick={() => media?.open(item)}
      >
        {near && <canvas ref={canvas} role="img" aria-label={item.title} />}
        {status && (
          <span className="media-placeholder">
            <ImageIcon className="mx-auto size-6" />
            {status}
          </span>
        )}
      </button>
    </span>
  )
}

export function MediaRow({ item }: { item: MediaItem }) {
  const media = useMedia()
  const { ref, near } = useNear()
  if (item.kind === "image") return <ImageThumbnail item={item} />
  if (item.kind !== "html")
    return (
      <button
        className="media-action my-2 max-w-full border text-left"
        onClick={() => media?.open(item)}
      >
        <FileTextIcon className="size-5 shrink-0" />
        <span className="min-w-0 break-words">
          {item.title}
          <span className="block text-xs text-muted-foreground">
            {item.kind === "pdf"
              ? `PDF${item.pages > 0 ? ` · ${item.pages} pages` : ""}`
              : item.kind === "markdown"
                ? "Markdown"
                : item.kind.toUpperCase()}
          </span>
        </span>
      </button>
    )
  return (
    <div ref={ref} className="my-2 min-h-64 rounded-lg border">
      {near ? (
        <Suspense fallback={<p className="media-placeholder">Loading preview…</p>}>
          <HtmlPreview item={item} />
        </Suspense>
      ) : (
        <p className="media-placeholder">{item.title}</p>
      )}
    </div>
  )
}
