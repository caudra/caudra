import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore
} from "react"
import { FileTextIcon, ImageIcon } from "lucide-react"

import { useNear } from "#web/chat/near"
import { COPY_MARKDOWN } from "#web/chat/selection-markdown"
import { parseImageCaption } from "./caption"
import { LOADING_IMAGE, mediaError } from "./client"
import { useMedia, useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { imageKey, images, readImage } from "./image-store"
import { MEDIA_CAPABILITIES, type ImageMedia, type MediaItem } from "@/media/model"

const HtmlPreview = lazy(() => import("./html-preview"))
const DEFAULT_ASPECT = 4 / 3
export const OPEN_IMAGE = "Open image: "

/** The width over height an image's box keeps before and after it loads. */
function aspectRatio(item: ImageMedia): number {
  const known = item.source.type === "media" ? item.source : parseImageCaption(item.title)
  return known?.width && known.height ? known.width / known.height : DEFAULT_ASPECT
}

/** An image in the timeline. One read before, by any view, shows in the
 * first frame; else it is read once it comes near the visible timeline. */
export function ImageThumbnail({ item }: { item: ImageMedia }) {
  const { ref, near } = useNear<HTMLSpanElement>()
  const media = useMedia()
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const treeKey = useMediaWorktreeKey()
  const key = imageKey(item.source, { treeKey, node })
  const url = useSyncExternalStore(
    useCallback((listener: () => void) => images.subscribe(key, listener), [key]),
    () => images.url(key),
    () => undefined
  )
  const [failure, setFailure] = useState<{ key: string; message: string } | null>(null)
  const source = useRef(item.source)
  source.current = item.source
  const cached = url !== undefined
  const read = useCallback(
    (signal?: AbortSignal) =>
      readImage(source.current, { tree: worktree(), treeKey, node, instance, session }, signal),
    [worktree, treeKey, node, instance, session]
  )
  useLayoutEffect(() => images.hold(key), [key])
  useEffect(() => {
    if (images.peek(key)) void read()
  }, [key, read])
  useEffect(() => {
    if (cached || !near) return
    const controller = new AbortController()
    read(controller.signal).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailure({ key, message: mediaError(error) })
    })
    return () => controller.abort()
  }, [key, cached, near, read])
  return (
    <span ref={ref} className="my-2 block" {...{ [COPY_MARKDOWN]: item.source.type === "file" ? `![${item.title}](${item.source.path})` : undefined }}>
      <button
        className="media-thumbnail focus-visible:outline-2 focus-visible:outline-ring"
        style={{ aspectRatio: aspectRatio(item) }}
        aria-label={`${OPEN_IMAGE}${item.title}`}
        onClick={() => media?.open(item)}
      >
        {url ? (
          <img src={url} alt={item.title} decoding="async" draggable={false} />
        ) : (
          <span className="media-placeholder">
            <ImageIcon className="mx-auto size-6" />
            {failure?.key === key ? failure.message : LOADING_IMAGE}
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
              : item.kind === "markdown" || item.kind === "sheet" || item.kind === "drawing"
                ? MEDIA_CAPABILITIES[item.kind].label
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
