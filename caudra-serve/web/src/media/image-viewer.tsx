import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import { CopyIcon, DownloadIcon, MinusIcon, PlusIcon, ScanIcon } from "lucide-react"

import type { Mark, Size } from "@/annotate/marks"
import { drawMarks } from "#web/annotate/render"
import { useCoarsePointer } from "#web/hooks/use-mobile"
import { copiedImage } from "#web/lib/clipboard"
import { useSwipePager } from "#web/lib/swipe-pager"
import { downloadBlob, imageNode, LOADING_IMAGE, mediaError } from "./client"
import { useMediaRetry, useMediaSession, useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { drawImage, imageCache, type DecodedImage, type ImageCache } from "./image-cache"
import { imageKey, images as shared, readImage } from "./image-store"
import type { ImageMedia } from "@/media/model"

const MIN_ZOOM = 1
const MAX_ZOOM = 8
const SWIPE_DISTANCE = 60
const NOOP = () => undefined
type Point = { x: number; y: number }
type Read = (signal: AbortSignal) => Promise<Blob>
/** The images a finger turns to from the one shown, on the sides that have one. */
export type Neighbours = { previous?: ImageMedia; next?: ImageMedia }
/** Marks drawn over the image, in the pixels of the image at `size`. Those at `faded` show faintly. */
export type MarksOverlay = { list: Mark[]; size: Size; faded?: number[] }
const distance = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y)
const clampZoom = (zoom: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom))

/** An image to zoom and pan. With `neighbours`, a finger drags it aside to
 * turn to one of them, which peeks in beside it. `images` keeps them decoded
 * across turns, read ahead on a touch screen; without it the viewer keeps its
 * own. `marks` draw over it, and `actions` join its toolbar. */
export default function ImageViewer({
  item,
  neighbours,
  move,
  images,
  marks,
  actions
}: {
  item: ImageMedia
  neighbours?: Neighbours
  move?: (direction: number) => void
  images?: ImageCache
  marks?: MarksOverlay
  actions?: ReactNode
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const worktree = useMediaWorktree()
  const { node } = useMediaTarget()
  const session = useMediaSession()
  const treeKey = useMediaWorktreeKey()
  const coarse = useCoarsePointer()
  const [own] = useState(imageCache)
  const cache = images ?? own
  const scope = { tree: worktree(), treeKey, node, session }
  const key = imageKey(item.source, scope)
  const [blob, setBlob] = useState<Blob | null>(() => cache.known(key)?.blob ?? null)
  const [error, setError] = useState<unknown>(null)
  const { attempt, button } = useMediaRetry(error, imageNode(item.source, scope), session)
  const [copyStatus, setCopyStatus] = useState("")
  const [transform, setTransform] = useState({ zoom: 1, x: 0, y: 0 })
  const pointers = useRef(new Map<number, Point>())
  const start = useRef<Point | null>(null)
  const shown = useRef({ item, neighbours })
  shown.current = { item, neighbours }
  const read = (image: ImageMedia): Read => (signal) =>
    readImage(image.source, scope, signal)
  const pager = useSwipePager({
    previous: !!neighbours?.previous,
    next: !!neighbours?.next,
    enabled: transform.zoom === MIN_ZOOM,
    onTurn: (to) => move?.(to === "previous" ? -1 : 1)
  })
  const previousKey = neighbours?.previous && imageKey(neighbours.previous.source, scope)
  const nextKey = neighbours?.next && imageKey(neighbours.next.source, scope)
  const overlay = useRef(marks)
  overlay.current = marks
  /** The marks the canvas shows now. */
  const painted = useRef<MarksOverlay | undefined>(undefined)
  /** Draws `image` and the marks over it while it is still the one kept for `key`, never one a newer read replaced. */
  const paint = (image: DecodedImage) => {
    if (!canvas.current || cache.known(key) !== image) return
    drawImage(canvas.current, image.bitmap)
    painted.current = overlay.current
    const context = canvas.current.getContext("2d")
    if (overlay.current?.list.length && context) {
      const { list, size, faded } = overlay.current
      context.save()
      context.scale(canvas.current.width / size.width, canvas.current.height / size.height)
      drawMarks(context, list, size, faded)
      context.restore()
    }
    setBlob(image.blob)
    setError(null)
  }
  useEffect(() => {
    const known = cache.known(key)
    if (known && painted.current !== marks) paint(known)
  }, [marks])
  useEffect(() => own.forget, [own])
  useLayoutEffect(() => {
    let live = true
    setTransform({ zoom: 1, x: 0, y: 0 })
    setCopyStatus("")
    const show = (image: DecodedImage) => {
      if (live) paint(image)
    }
    const known = cache.known(key)
    const kept = shared.peek(key)
    let awaitingRead = !known && !kept
    if (known) show(known)
    else {
      setBlob(kept ?? null)
      setError(null)
      cache.decoded(key, read(shown.current.item)).then(show, (error) => {
        awaitingRead = false
        if (live) setError(error)
      })
    }
    const unsubscribe = shared.subscribe(key, () => {
      const swapped = shared.peek(key)
      if (swapped && !awaitingRead) cache.replace(key, swapped).then(show, NOOP)
      awaitingRead = false
    })
    return () => {
      live = false
      unsubscribe()
      if (canvas.current) canvas.current.width = 0
    }
  }, [key, cache, worktree, treeKey, node, session, attempt])
  useEffect(() => {
    cache.keep([key, previousKey, nextKey].filter((kept) => kept !== undefined))
    const beside = shown.current.neighbours
    if (beside && coarse)
      for (const image of [beside.previous, beside.next].filter((image) => image !== undefined))
        cache.decoded(imageKey(image.source, scope), read(image)).catch(NOOP)
  }, [key, previousKey, nextKey, coarse, cache, worktree, treeKey, node, session])
  const zoom = (factor: number) =>
    setTransform((value) => ({ ...value, zoom: clampZoom(value.zoom * factor) }))
  return (
    <>
      <div className="media-toolbar">
        <button
          className="media-action"
          aria-label="Zoom out"
          disabled={transform.zoom <= MIN_ZOOM}
          onClick={() => zoom(1 / 1.25)}
        >
          <MinusIcon className="size-4" />
        </button>
        <span className="text-xs tabular-nums">{Math.round(transform.zoom * 100)}%</span>
        <button
          className="media-action"
          aria-label="Zoom in"
          disabled={transform.zoom >= MAX_ZOOM}
          onClick={() => zoom(1.25)}
        >
          <PlusIcon className="size-4" />
        </button>
        <button className="media-action" onClick={() => setTransform({ zoom: 1, x: 0, y: 0 })}>
          <ScanIcon className="size-4" />
          Fit
        </button>
        {typeof ClipboardItem !== "undefined" && navigator.clipboard?.write && (
          <button
            className="media-action"
            aria-label="Copy image"
            disabled={!blob}
            onClick={() => {
              const png = new Promise<Blob>((resolve, reject) =>
                canvas.current?.toBlob(
                  (value) =>
                    value ? resolve(value) : reject(new Error("Image could not be copied")),
                  "image/png"
                )
              )
              const { width, height } = canvas.current ?? { width: 0, height: 0 }
              void navigator.clipboard?.write([new ClipboardItem({ "image/png": png })]).then(
                () => setCopyStatus(copiedImage(width, height)),
                () => setCopyStatus("Copy unavailable. Use Download.")
              )
            }}
          >
            <CopyIcon className="size-4" />
          </button>
        )}
        {copyStatus && (
          <span className="text-xs" role="status">
            {copyStatus}
          </span>
        )}
        {actions}
        <button
          className="media-action ml-auto"
          disabled={!blob}
          onClick={() =>
            blob &&
            downloadBlob(
              blob,
              item.source.type === "file" || item.source.type === "revision"
                ? item.source.path.split("/").at(-1)!
                : `image.${blob.type.split("/")[1]}`
            )
          }
        >
          <DownloadIcon className="size-4" />
          Download
        </button>
      </div>
      <div
        className="media-image-stage"
        data-testid="image-stage"
        data-zoomed={transform.zoom > 1 || undefined}
        onWheel={(event) => zoom(event.deltaY < 0 ? 1.1 : 1 / 1.1)}
        onClickCapture={pager.surface.onClickCapture}
        onPointerDown={(event) => {
          pager.surface.onPointerDown(event)
          event.currentTarget.setPointerCapture(event.pointerId)
          const point = { x: event.clientX, y: event.clientY }
          pointers.current.set(event.pointerId, point)
          start.current = pointers.current.size === 1 ? point : null
        }}
        onPointerMove={(event) => {
          pager.surface.onPointerMove(event)
          const previous = pointers.current.get(event.pointerId)
          if (!previous) return
          const point = { x: event.clientX, y: event.clientY }
          const other = [...pointers.current.entries()].find(([id]) => id !== event.pointerId)?.[1]
          pointers.current.set(event.pointerId, point)
          setTransform((value) =>
            other
              ? {
                  ...value,
                  zoom: clampZoom(
                    (value.zoom * distance(point, other)) / Math.max(1, distance(previous, other))
                  )
                }
              : value.zoom > 1
                ? { ...value, x: value.x + point.x - previous.x, y: value.y + point.y - previous.y }
                : value
          )
        }}
        onPointerUp={(event) => {
          pager.surface.onPointerUp(event)
          if (
            event.pointerType !== "touch" &&
            start.current &&
            transform.zoom === 1 &&
            Math.abs(event.clientX - start.current.x) > SWIPE_DISTANCE &&
            Math.abs(event.clientY - start.current.y) < SWIPE_DISTANCE
          )
            move?.(event.clientX < start.current.x ? 1 : -1)
          pointers.current.delete(event.pointerId)
          start.current = null
        }}
        onPointerCancel={(event) => {
          pager.surface.onPointerCancel(event)
          pointers.current.clear()
          start.current = null
        }}
      >
        <div ref={pager.track} className="media-image-track">
          <canvas
            ref={canvas}
            role="img"
            aria-label={item.title}
            style={{
              transform: `translate(${transform.x}px, ${transform.y}px) scale(${transform.zoom})`
            }}
          />
          {(error != null || !blob) && (
            <p className="media-placeholder" role="status">
              {error != null ? mediaError(error) : LOADING_IMAGE}
              {button}
            </p>
          )}
          {pager.peeking && neighbours?.previous && previousKey && <ImagePeek image={previousKey} side="previous" cache={cache} read={read(neighbours.previous)} />}
          {pager.peeking && neighbours?.next && nextKey && <ImagePeek image={nextKey} side="next" cache={cache} read={read(neighbours.next)} />}
        </div>
      </div>
    </>
  )
}

/** An image beside the one shown while a finger drags it, drawn no larger
 * than the stage shows it. Until it is read, the stage's background shows. */
function ImagePeek({
  image: key,
  side,
  cache,
  read
}: {
  image: string
  side: "previous" | "next"
  cache: ImageCache
  read: Read
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  useLayoutEffect(() => {
    let live = true
    const element = canvas.current!
    const edge = Math.max(element.clientWidth, element.clientHeight) * devicePixelRatio
    const show = ({ bitmap }: DecodedImage) => {
      if (live) drawImage(element, bitmap, edge)
    }
    const known = cache.known(key)
    if (known) show(known)
    else cache.decoded(key, read).then(show, NOOP)
    return () => {
      live = false
      element.width = 0
    }
  }, [key, cache])
  return (
    <div className="media-image-peek" data-side={side} data-testid="image-peek" aria-hidden inert>
      <canvas ref={canvas} />
    </div>
  )
}
