import { useEffect, useRef, useState } from "react"
import { CopyIcon, DownloadIcon, MinusIcon, PlusIcon, ScanIcon } from "lucide-react"

import { downloadBlob, imageBlob, mediaError } from "./client"
import { useMediaNode, useMediaWorktree } from "./context"
import { mediaKey, type ImageMedia } from "./model"

const MAX_IMAGE_EDGE = 4096
const MIN_ZOOM = 1
const MAX_ZOOM = 8
const SWIPE_DISTANCE = 60
type Point = { x: number; y: number }
const distance = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y)
const clampZoom = (zoom: number) => Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom))

export default function ImageViewer({
  item,
  move
}: {
  item: ImageMedia
  move?: (direction: number) => void
}) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const worktree = useMediaWorktree()
  const node = useMediaNode()
  const [status, setStatus] = useState("Loading image…")
  const [blob, setBlob] = useState<Blob | null>(null)
  const [copyStatus, setCopyStatus] = useState("")
  const [transform, setTransform] = useState({ zoom: 1, x: 0, y: 0 })
  const pointers = useRef(new Map<number, Point>())
  const start = useRef<Point | null>(null)
  const key = mediaKey(item)
  const source = useRef(item.source)
  source.current = item.source
  useEffect(() => {
    const controller = new AbortController()
    setTransform({ zoom: 1, x: 0, y: 0 })
    setStatus("Loading image…")
    setBlob(null)
    setCopyStatus("")
    void imageBlob(source.current, controller.signal, worktree(), node)
      .then(async (blob) => {
        const bitmap = await createImageBitmap(blob)
        try {
          if (controller.signal.aborted || !canvas.current) return
          const scale = Math.min(1, MAX_IMAGE_EDGE / Math.max(bitmap.width, bitmap.height))
          canvas.current.width = Math.max(1, Math.round(bitmap.width * scale))
          canvas.current.height = Math.max(1, Math.round(bitmap.height * scale))
          canvas.current
            .getContext("2d")
            ?.drawImage(bitmap, 0, 0, canvas.current.width, canvas.current.height)
          setBlob(blob)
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
  }, [key, worktree, node])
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
              void navigator.clipboard?.write([new ClipboardItem({ "image/png": png })]).then(
                () => setCopyStatus("Copied"),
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
        <button
          className="media-action ml-auto"
          disabled={!blob}
          onClick={() =>
            blob &&
            downloadBlob(
              blob,
              item.source.type === "file"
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
        onPointerDown={(event) => {
          event.currentTarget.setPointerCapture(event.pointerId)
          const point = { x: event.clientX, y: event.clientY }
          pointers.current.set(event.pointerId, point)
          start.current = pointers.current.size === 1 ? point : null
        }}
        onPointerMove={(event) => {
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
          if (
            start.current &&
            transform.zoom === 1 &&
            Math.abs(event.clientX - start.current.x) > SWIPE_DISTANCE &&
            Math.abs(event.clientY - start.current.y) < SWIPE_DISTANCE
          )
            move?.(event.clientX < start.current.x ? 1 : -1)
          pointers.current.delete(event.pointerId)
          start.current = null
        }}
        onPointerCancel={() => {
          pointers.current.clear()
          start.current = null
        }}
      >
        <canvas
          ref={canvas}
          role="img"
          aria-label={item.title}
          style={{
            transform: `translate(${transform.x}px, ${transform.y}px) scale(${transform.zoom})`
          }}
        />
        {status && (
          <p className="media-placeholder" role="status">
            {status}
          </p>
        )}
      </div>
    </>
  )
}
