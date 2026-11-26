import { useEffect, useRef, useState } from "react"

import { useNear } from "#web/chat/near"
import { useResolvedTheme } from "#web/components/theme"
import type { DrawingMedia } from "@/media/model"
import { mediaError } from "./client"
import { useMediaSession, useMediaTarget, useMediaWorktree } from "./context"
import { CARD_PIXELS, itemPicture, NotDrawn, pictureKey, pictureOmissions, usePicture } from "./drawing-render"
import { LOADING_DRAWING, notDrawn } from "./drawing-words"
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
  const omitted = url === undefined ? [] : pictureOmissions(images.peek(key))
  const [failure, setFailure] = useState<{ key: string; message: string } | null>(null)
  const shown = useRef({ item, options })
  shown.current = { item, options }
  useEffect(() => {
    if (url !== undefined || !near) return
    const controller = new AbortController()
    itemPicture(shown.current.item, { tree: worktree(), node, instance, session }, shown.current.options, controller.signal).catch(
      (error: unknown) => {
        if (!controller.signal.aborted) setFailure({ key, message: error instanceof NotDrawn ? notDrawn(error.message) : mediaError(error) })
      }
    )
    return () => controller.abort()
  }, [key, url, near, worktree, node, instance, session])
  return (
    <span ref={ref} className="media-thumbnail" style={{ aspectRatio: ASPECT }} data-testid="drawing-thumbnail">
      {url !== undefined ? (
        <img src={url} alt={item.title} decoding="async" draggable={false} />
      ) : (
        <span className="media-placeholder">{failure?.key === key ? failure.message : LOADING_DRAWING}</span>
      )}
      {omitted.length > 0 && (
        <span className="self-end truncate bg-background/80 px-2 py-0.5 text-xs text-muted-foreground" title={omitted.join("\n")} data-testid="drawing-omitted">
          {omitted.join(OMISSIONS_JOINER)}
        </span>
      )}
    </span>
  )
}
