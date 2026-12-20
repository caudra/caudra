import {
  lazy,
  Suspense,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore
} from "react"
import { ExpandIcon, FileTextIcon, ImageIcon } from "lucide-react"

import { RecentVisuals, useNear } from "#web/chat/near"
import { COPY_MARKDOWN } from "#web/chat/selection-markdown"
import { useShowPanel } from "#web/router"
import { ARTIFACTS_PANEL, artifactFileName, shownChoice } from "@/media/artifacts"
import { parseImageCaption } from "./caption"
import { imageNode, LOADING_IMAGE, mediaError } from "./client"
import { useMedia, useMediaRetry, useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { Download } from "./download"
import { imageKey, images, readImage } from "./image-store"
import { MEDIA_CAPABILITIES, mediaKey, type ImageMedia, type InlineMedia, type MediaItem } from "@/media/model"

const HtmlPreview = lazy(() => import("./html-preview"))
const SvgPreview = lazy(() => import("./svg-preview"))
const DEFAULT_ASPECT = 4 / 3
const VISUAL_MARGIN = "120px"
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
  const { node } = useMediaTarget()
  const session = useMediaSession()
  const treeKey = useMediaWorktreeKey()
  const scope = { tree: worktree(), treeKey, node }
  const key = imageKey(item.source, scope)
  const url = useSyncExternalStore(
    useCallback((listener: () => void) => images.subscribe(key, listener), [key]),
    () => images.url(key),
    () => undefined
  )
  const [failure, setFailure] = useState<{ key: string; error: unknown } | null>(null)
  const error = !url && near && failure?.key === key ? failure.error : null
  const { attempt, button } = useMediaRetry(error, imageNode(item.source, scope), session)
  const source = useRef(item.source)
  source.current = item.source
  const cached = url !== undefined
  const read = useCallback(
    (signal?: AbortSignal) =>
      readImage(source.current, { tree: worktree(), treeKey, node, session }, signal),
    [worktree, treeKey, node, session]
  )
  useLayoutEffect(() => images.hold(key), [key])
  useEffect(() => {
    if (images.peek(key)) void read()
  }, [key, read])
  useEffect(() => {
    if (cached || !near) return
    const controller = new AbortController()
    setFailure(null)
    read(controller.signal).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailure({ key, error })
    })
    return () => controller.abort()
  }, [key, cached, near, read, attempt])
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
            {error ? mediaError(error) : LOADING_IMAGE}
          </span>
        )}
      </button>
      {button}
    </span>
  )
}

export function InlineVisual({ item, scope, rowKey }: { item: InlineMedia; scope: string; rowKey: string }) {
  const { ref, near } = useNear(VISUAL_MARGIN)
  const recent = useContext(RecentVisuals)
  const retain = recent?.retain
  const show = useShowPanel()
  const mounted = near || recent?.keys.includes(rowKey)
  useEffect(() => {
    if (near) retain?.(rowKey)
  }, [near, retain, rowKey])
  const actions = (
    <>
      <Download source={item.source} title={artifactFileName(item)} />
      <button className="media-action" aria-label="Expand" title="Expand" onClick={() => show(ARTIFACTS_PANEL, shownChoice(item, scope))}>
        <ExpandIcon className="size-4" />
      </button>
    </>
  )
  const placeholder = <p className="media-placeholder min-h-64" role="status">{item.title}</p>
  return (
    <div ref={ref} className="my-2 min-w-0 overflow-hidden rounded-lg border" data-testid="inline-visual">
      {mounted ? (
        <Suspense fallback={placeholder} key={mediaKey(item)}>
          {item.kind === "svg" ? <SvgPreview item={item} inlineActions={actions} /> : <HtmlPreview item={item} inlineActions={actions} />}
        </Suspense>
      ) : placeholder}
    </div>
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
