import { useEffect, useRef, useState } from "react"

import { useNear } from "#web/chat/near"
import { useResolvedTheme } from "#web/components/theme"
import { omissions } from "@/drawing/scene"
import type { DrawingMedia } from "@/media/model"
import { mediaError } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { CARD_PIXELS, EmptyDrawing, itemPicture, NotDrawn, pictureKey, pictureLeftOut, usePicture } from "./drawing-render"
import { LOADING_DRAWING, notDrawn, RETRY } from "./drawing-words"
import { images } from "./image-store"

const ASPECT = 4 / 3
const OMISSIONS_JOINER = "; "

/** A card's picture of the drawing version whose file hashes to `hash`, framed on the area
 * `item.camera` names when it names one, with what it shows as empty boxes. One drawn before shows
 * at once; else it is drawn once it comes near the visible timeline. */
export default function DrawingThumbnail({ item, hash }: { item: DrawingMedia; hash: string }) {
  const { ref, near } = useNear<HTMLSpanElement>()
  const worktree = useMediaWorktree()
  const { node, instance } = useMediaTarget()
  const session = useMediaSession()
  const theme = useResolvedTheme()
  const options = { theme, pixels: CARD_PIXELS, camera: item.camera }
  const key = pictureKey(hash, options)
  const url = usePicture(key)
  const omitted = url === undefined ? [] : omissions(pictureLeftOut(images.peek(key)))
  const [failure, setFailure] = useState<{ key: string; error: unknown } | null>(null)
  const [attempt, setAttempt] = useState(0)
  const shown = useRef({ item, options })
  shown.current = { item, options }
  useEffect(() => {
    if (url !== undefined || !near) return
    const controller = new AbortController()
    itemPicture(shown.current.item, { tree: worktree(), node, instance, session }, shown.current.options, controller.signal).catch(
      (error: unknown) => {
        if (!controller.signal.aborted) setFailure({ key, error })
      }
    )
    return () => controller.abort()
  }, [key, url, near, worktree, node, instance, session, attempt])
  const error = failure?.key === key ? failure.error : null
  const retry = () => {
    setFailure(null)
    setAttempt((count) => count + 1)
  }
  return (
    <span ref={ref} className="media-thumbnail" style={{ aspectRatio: ASPECT }} data-testid="drawing-thumbnail">
      {url !== undefined ? (
        <img src={url} alt={item.title} decoding="async" draggable={false} />
      ) : (
        <span className="media-placeholder">
          {error === null ? LOADING_DRAWING : error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error)}
          {error !== null && !(error instanceof NotDrawn || error instanceof EmptyDrawing) && (
            <button className="media-action" onClick={retry}>
              {RETRY}
            </button>
          )}
        </span>
      )}
      {omitted.length > 0 && (
        <span className="self-end truncate bg-background/80 px-2 py-0.5 text-xs text-muted-foreground" title={omitted.join("\n")} data-testid="drawing-omitted">
          {omitted.join(OMISSIONS_JOINER)}
        </span>
      )}
    </span>
  )
}
