import { useEffect, useMemo, useRef, useState } from "react"

import { useResolvedTheme } from "#web/components/theme"
import { byteLength } from "@/composer/draft"
import { readDrawing, type DrawingFile } from "@/drawing/file"
import { openDrawing, readOnlyReasons } from "@/drawing/scene"
import { mediaKey, type DrawingMedia } from "@/media/model"
import type { TextSnapshot } from "@/workbench/model"
import { mediaError, mediaRequest } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { drawingPicture, EmptyDrawing, NotDrawn, pictureKey, pictureLeftOut, usePicture, VIEW_PIXELS } from "./drawing-render"
import { EMPTY_DRAWING, LOADING_DRAWING, readOnlyText, RETRY, shownAsText, STORED_VERSION } from "./drawing-words"
import { images } from "./image-store"
import { TEXT_CUT, textStart } from "./resource"
import { ZoomControls } from "./zoom-controls"

type Failure = { key: string; error: string }

/** A drawing as a picture to zoom, with why the editor must leave it as it is, which names what the
 * picture shows as empty boxes; or, when it does not draw, its file's text and why. `snapshot` is
 * the worktree file a Files tab holds; without it the viewer reads the file or stored version
 * `item` names. */
export default function DrawingViewer({ item, snapshot }: { item: DrawingMedia; snapshot?: TextSnapshot }) {
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const [read, setRead] = useState<{ key: string; file: DrawingFile } | Failure | null>(null)
  const [failed, setFailed] = useState<{ key: string; error: unknown } | null>(null)
  const [attempt, setAttempt] = useState(0)
  const [zoom, setZoom] = useState(1)
  const key = mediaKey(item)
  const shown = useRef(item)
  shown.current = item
  useEffect(() => {
    if (snapshot) return
    const controller = new AbortController()
    readDrawing(shown.current, { tree: worktree(), node, instance, session }, mediaRequest, controller.signal).then(
      (file) => {
        if (!controller.signal.aborted) setRead({ key, file })
      },
      (error: unknown) => {
        if (!controller.signal.aborted) setRead({ key, error: mediaError(error) })
      }
    )
    return () => controller.abort()
  }, [key, snapshot, worktree, node, instance, session, attempt])
  const file = useMemo(
    () =>
      snapshot
        ? { text: snapshot.contents, bytes: byteLength(snapshot.contents), hash: snapshot.hash }
        : read?.key === key && "file" in read
          ? read.file
          : null,
    [snapshot, read, key]
  )
  const opened = useMemo(() => file && openDrawing(file.text, file.bytes), [file])
  const drawing = opened && "scene" in opened ? opened : null
  const picture = file && drawing ? pictureKey(file.hash, { theme, pixels: VIEW_PIXELS }) : null
  const url = usePicture(picture)
  useEffect(() => {
    if (picture === null || url !== undefined || !file || !drawing) return
    const controller = new AbortController()
    drawingPicture(file.hash, drawing, { theme, pixels: VIEW_PIXELS }, controller.signal).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailed({ key: picture, error })
    })
    return () => controller.abort()
  }, [picture, url, attempt])
  const failure = failed !== null && failed.key === picture ? failed.error : null
  const empty = failure instanceof EmptyDrawing
  const refusal = opened && "refused" in opened ? opened.refused : failure instanceof NotDrawn ? failure.message : null
  const error = read?.key === key && "error" in read ? read.error : failure !== null && !empty && refusal === null ? mediaError(failure) : null
  const drawn = picture === null || url === undefined ? null : pictureLeftOut(images.peek(picture))
  const readOnly = drawing ? [...(item.source.type === "media" ? [STORED_VERSION] : []), ...(drawn ? readOnlyReasons(drawing, drawn) : drawing.readOnly)] : []
  const status = error ?? (refusal !== null ? shownAsText(refusal) : readOnly.length > 0 ? readOnlyText(readOnly) : "")
  const retry = () => {
    setRead(null)
    setFailed(null)
    setAttempt((count) => count + 1)
  }
  return (
    <section className="flex min-h-0 flex-1 flex-col" aria-label={item.title} data-testid="drawing-viewer">
      <div className="media-toolbar">
        <span className="min-w-0 flex-1 px-1 text-xs break-words" role="status">
          {status}
        </span>
        {error !== null && (
          <button className="media-action" onClick={retry}>
            {RETRY}
          </button>
        )}
        {url !== undefined && <ZoomControls zoom={zoom} setZoom={setZoom} />}
      </div>
      {file && refusal !== null ? (
        <FileText text={file.text} />
      ) : url !== undefined ? (
        <div className="relative min-h-0 flex-1 overflow-auto bg-muted/30">
          <img
            className="absolute inset-0 h-full w-full origin-top-left object-contain"
            style={{ transform: `scale(${zoom})` }}
            alt={item.title}
            src={url}
            draggable={false}
          />
        </div>
      ) : (
        <p className="media-placeholder flex-1">{error !== null ? item.title : empty ? EMPTY_DRAWING : LOADING_DRAWING}</p>
      )}
    </section>
  )
}

/** A drawing file's text, its start alone when it is long. */
function FileText({ text }: { text: string }) {
  const start = useMemo(() => textStart(text), [text])
  return (
    <div className="min-h-0 flex-1 overflow-auto p-3" data-testid="drawing-text">
      <pre className="font-mono text-xs break-words whitespace-pre-wrap">{start.text}</pre>
      {start.truncated && <p className="mt-2 text-xs text-muted-foreground">{TEXT_CUT}</p>}
    </div>
  )
}
