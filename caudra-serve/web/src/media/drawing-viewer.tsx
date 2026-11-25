import { useEffect, useMemo, useRef, useState } from "react"

import { useResolvedTheme } from "#web/components/theme"
import { byteLength } from "@/composer/draft"
import { readDrawing, type DrawingFile } from "@/drawing/file"
import { emptyScene, openDrawing } from "@/drawing/scene"
import { mediaKey, type DrawingMedia } from "@/media/model"
import type { TextSnapshot } from "@/workbench/model"
import { mediaError, mediaRequest } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { drawingPicture, pictureKey, usePicture, VIEW_PIXELS } from "./drawing-render"
import { EMPTY_DRAWING, LOADING_DRAWING, readOnlyText, RETRY, shownAsText, STORED_VERSION } from "./drawing-words"
import { TEXT_CUT, textStart } from "./resource"
import { ZoomControls } from "./zoom-controls"

type Failure = { key: string; error: string }

/** A drawing as a picture to zoom, with why the editor must leave it as it is; or, when it does not
 * draw, its file's text and why. `snapshot` is the worktree file a Files tab holds; without it the
 * viewer reads the file or stored version `item` names. */
export default function DrawingViewer({ item, snapshot }: { item: DrawingMedia; snapshot?: TextSnapshot }) {
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const [read, setRead] = useState<{ key: string; file: DrawingFile } | Failure | null>(null)
  const [failed, setFailed] = useState<Failure | null>(null)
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
  const scene = opened && "scene" in opened && !emptyScene(opened.scene) ? opened.scene : null
  const picture = file && scene ? pictureKey(file.hash, { theme, pixels: VIEW_PIXELS }) : null
  const url = usePicture(picture)
  useEffect(() => {
    if (picture === null || url !== undefined || !file || !scene) return
    let live = true
    drawingPicture(file.hash, scene, { theme, pixels: VIEW_PIXELS }).catch((error: unknown) => {
      if (live) setFailed({ key: picture, error: mediaError(error) })
    })
    return () => {
      live = false
    }
  }, [picture, url, attempt])
  const error = read?.key === key && "error" in read ? read.error : failed !== null && failed.key === picture ? failed.error : null
  const readOnly = opened && "scene" in opened ? [...(item.source.type === "media" ? [STORED_VERSION] : []), ...opened.readOnly] : []
  const status = error ?? (opened && "refused" in opened ? shownAsText(opened.refused) : readOnly.length > 0 ? readOnlyText(readOnly) : "")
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
      {file && opened && "refused" in opened ? (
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
        <p className="media-placeholder flex-1">{error !== null ? item.title : opened && !scene ? EMPTY_DRAWING : LOADING_DRAWING}</p>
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
