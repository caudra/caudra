import { useEffect, useState, type ReactNode } from "react"

import { useNear } from "#web/chat/near"
import type { Fields } from "@/drawing/restore"
import type { Slide } from "@/drawing/slides"
import { NotDrawn, slidePicture, slidePictureKey, usePicture, type PictureOptions } from "../drawing-render"
import { notDrawn } from "../drawing-words"

/** How far past a scrolled list's visible part its pictures start drawing. */
const NEAR_MARGIN = "200px"

export type Turn = <T>(task: () => Promise<T>, signal: AbortSignal) => Promise<T>

/** The picture of `slide`, or why it does not draw, and the picture it showed last until the new one
 * is drawn. One not drawn yet is drawn once it is not `deferred`, after waiting its `turn` when given
 * one, so pictures that share a turn ask to be drawn one at a time; a `deferred` one keeps no picture
 * from the page's eviction. A `hidden` one draws and shows nothing. */
export function SlideImage({
  file,
  slide,
  options,
  alt,
  hidden,
  deferred,
  turn,
  testId = "slide-picture",
  className = "max-h-full max-w-full object-contain",
}: {
  file: Fields
  slide: Slide
  options: PictureOptions
  alt: string
  hidden?: boolean
  deferred?: boolean
  turn?: Turn
  testId?: string
  className?: string
}) {
  const key = slidePictureKey(file, slide, options)
  const url = usePicture(deferred ? null : key)
  const [shownKey, setShownKey] = useState<string | null>(null)
  const previous = usePicture(url === undefined && !deferred ? shownKey : null)
  const [refused, setRefused] = useState<{ key: string; reason: string } | null>(null)
  useEffect(() => {
    if (url !== undefined) setShownKey(key)
  }, [key, url])
  useEffect(() => {
    if (url !== undefined || deferred) return
    const controller = new AbortController()
    const draw = () => slidePicture(file, slide, options, controller.signal)
    const drawn = turn ? turn(draw, controller.signal) : draw()
    drawn.catch((error: unknown) => {
      if (!controller.signal.aborted && error instanceof NotDrawn) setRefused({ key, reason: error.message })
    })
    return () => controller.abort()
  }, [key, url, deferred])
  if (hidden) return null
  if (refused?.key === key) return <p className="max-w-prose p-4 text-center text-sm" role="status">{notDrawn(refused.reason)}</p>
  const src = url ?? previous
  return src === undefined ? null : <img src={src} alt={alt} draggable={false} className={className} data-testid={testId} />
}

/** A slide's button in a scrolled list, which draws its picture once the button comes near the
 * list's visible part, as the list's `NearRoot` measures it. */
export function NearSlide({ current, className, go, children }: { current: boolean; className: string; go: () => void; children: (near: boolean) => ReactNode }) {
  const { ref, near } = useNear<HTMLButtonElement>(NEAR_MARGIN)
  return (
    <button ref={ref} type="button" aria-current={current} className={className} onClick={go}>
      {children(near)}
    </button>
  )
}
