import { useEffect, useRef, useState, type PointerEvent as ReactPointerEvent, type ReactNode } from "react"
import { createPortal } from "react-dom"
import { AtSignIcon, ChevronLeftIcon, ChevronRightIcon, GalleryHorizontalIcon, XIcon } from "lucide-react"

import { NearRoot, useNear } from "#web/chat/near"
import { useResolvedTheme } from "#web/components/theme"
import { turns } from "#web/lib/turns"
import { isFields, type Fields } from "@/drawing/restore"
import { shownOnSlide, slidesOf, visibleSlides, type Slide } from "@/drawing/slides"
import { downloadBlob } from "./client"
import { DrawingExportMenu, slidePngName, type DeckExport, type Exports } from "./drawing-export-menu"
import { NotDrawn, pictureKey, slideCamera, slidePicture, usePicture, VIEW_PIXELS, type PictureOptions } from "./drawing-render"
import { ADD_SLIDE, BUSY, LEAVE_PRESENTING, NEXT_SLIDE, notDrawn, PRESENTING, PREVIOUS_SLIDE, slidePosition, SLIDES, slideTitle } from "./drawing-words"

/** How long the slide's place and name stay before they fade. */
const CAPTION_MS = 2_000
/** A strip picture's pixels. */
const STRIP_PIXELS = 40_000
/** How far past the strip's visible part its pictures start drawing. */
const STRIP_NEAR = "200px"
/** A horizontal drag at least this long, in CSS pixels, swipes to the next or previous slide. */
const SWIPE = 50
/** A tap within this share of the width from either edge goes back or on. */
const EDGE = 0.25
/** A pointer held this long without moving far points the laser instead of tapping or swiping. */
const LASER_HOLD_MS = 250
/** How long each point of the laser's trail lasts. */
const TRAIL_MS = 700
const LASER_WIDTH = 6
const LASER_COLOR = "rgb(239 68 68)"
const NEXT_KEYS: ReadonlySet<string> = new Set(["ArrowRight", "ArrowDown", " ", "PageDown"])
const PREVIOUS_KEYS: ReadonlySet<string> = new Set(["ArrowLeft", "ArrowUp", "PageUp"])
/** An open menu, whose keys move between its items rather than between slides. */
const MENU = '[role="menu"]'

/** The frames of the drawing file `text` as the slides Present shows, hidden ones left out, or
 * none when it does not parse. */
export function deckOf(text: string): { file: Fields; slides: Slide[] } | null {
  try {
    const file: unknown = JSON.parse(text)
    if (!isFields(file) || !Array.isArray(file.elements)) return null
    return { file, slides: visibleSlides(slidesOf(file.elements.filter(isFields))) }
  } catch {
    return null
  }
}

/** Shows `deck`, the drawing file that hashes to `hash`, a slide at a time over the whole page:
 * keys, swipes and taps move between slides, a held pointer draws a fading laser trail that only
 * the screen shows, and `addSlide`, when given, adds the slide shown to the chat. The Export menu
 * downloads the slide shown as a PNG, and with `exportDeck` the whole deck too, one export at a time
 * with the drawing's other menus through `exports`. */
export function DrawingPresent({
  hash,
  deck,
  close,
  addSlide,
  exports,
  exportDeck,
}: {
  hash: string
  deck: { file: Fields; slides: Slide[] }
  close: () => void
  addSlide?: (slide: Slide, title: string, ids: string[]) => void
  exports: Exports
  exportDeck?: (kind: DeckExport) => Promise<unknown>
}) {
  const { file, slides } = deck
  const theme = useResolvedTheme()
  const [at, setAt] = useState(0)
  const [captioned, setCaptioned] = useState(true)
  const [strip, setStrip] = useState(false)
  const [stripView, setStripView] = useState<HTMLElement | null>(null)
  const [stripTurns] = useState(() => turns(slides.length, BUSY))
  const last = slides.length - 1
  const go = (to: number) => setAt(Math.max(0, Math.min(last, to)))
  const step = useRef(go)
  step.current = go
  const options: PictureOptions = { theme, pixels: VIEW_PIXELS }

  useEffect(() => {
    setCaptioned(true)
    const timer = setTimeout(() => setCaptioned(false), CAPTION_MS)
    return () => clearTimeout(timer)
  }, [at])
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.target instanceof Element && event.target.closest(MENU)) return
      const move = NEXT_KEYS.has(event.key) ? 1 : PREVIOUS_KEYS.has(event.key) ? -1 : 0
      if (event.key === "Escape") close()
      else if (event.key === "Home") setAt(0)
      else if (event.key === "End") setAt(last)
      else if (move !== 0) setAt((current) => Math.max(0, Math.min(last, current + move)))
      else return
      event.preventDefault()
      event.stopPropagation()
    }
    window.addEventListener("keydown", onKey, true)
    return () => window.removeEventListener("keydown", onKey, true)
  }, [close, last])

  const slide = slides[at]!
  const title = slideTitle(slide.name, at)
  return createPortal(
    <div role="dialog" aria-modal="true" aria-label={PRESENTING} className="fixed inset-0 z-50 flex flex-col bg-black text-white select-none" data-testid="drawing-present">
      <div className="flex shrink-0 items-center gap-1 p-1">
        <button type="button" className="media-action text-white" onClick={close} aria-label={LEAVE_PRESENTING} title={LEAVE_PRESENTING}>
          <XIcon className="size-4" />
        </button>
        <span className={`min-w-0 flex-1 truncate px-1 text-sm transition-opacity duration-500 ${captioned ? "opacity-100" : "opacity-0"}`} data-testid="slide-caption">
          {`${slidePosition(at, slides.length)} ${title}`}
        </span>
        <button type="button" className="media-action text-white" aria-pressed={strip} onClick={() => setStrip(!strip)}>
          <GalleryHorizontalIcon className="size-4" />
          {SLIDES}
        </button>
        {addSlide && (
          <button type="button" className="media-action text-white" onClick={() => addSlide(slide, title, shownOnSlide(file.elements as Fields[], slide).flatMap(({ id }) => (typeof id === "string" ? [id] : [])))}>
            <AtSignIcon className="size-4" />
            {ADD_SLIDE}
          </button>
        )}
        <DrawingExportMenu className="media-action text-white" exports={exports} exportDeck={exportDeck} slidePng={() => slidePicture(hash, file, slide, options).then((png) => downloadBlob(png, slidePngName(at + 1, title)))} />
      </div>
      <Stage step={(by) => step.current(at + by)}>
        <SlideImage hash={hash} file={file} slide={slide} options={options} alt={title} />
        {at < last && <SlideImage hash={hash} file={file} slide={slides[at + 1]!} options={options} alt="" hidden />}
      </Stage>
      <div className="flex shrink-0 justify-center gap-2 p-1 pointer-fine:hidden">
        <button type="button" className="media-action text-white" disabled={at === 0} onClick={() => go(at - 1)} aria-label={PREVIOUS_SLIDE}>
          <ChevronLeftIcon className="size-5" />
        </button>
        <button type="button" className="media-action text-white" disabled={at === last} onClick={() => go(at + 1)} aria-label={NEXT_SLIDE}>
          <ChevronRightIcon className="size-5" />
        </button>
      </div>
      {strip && (
        <nav ref={setStripView} aria-label={SLIDES} className="flex shrink-0 gap-2 overflow-x-auto p-2" data-testid="slide-strip">
          <NearRoot.Provider value={stripView}>
            {slides.map((each, index) => (
              <StripSlide key={each.id} index={index} count={slides.length} current={index === at} go={() => go(index)}>
                {(near) => <SlideImage hash={hash} file={file} slide={each} options={{ theme, pixels: STRIP_PIXELS }} alt="" className="min-h-0 flex-1 object-contain" deferred={!near} turn={stripTurns.run} />}
              </StripSlide>
            ))}
          </NearRoot.Provider>
        </nav>
      )}
    </div>,
    document.body
  )
}

/** The slide area: swipes and edge taps move by a slide, and a held pointer draws the laser. */
function Stage({ step, children }: { step: (by: number) => void; children: ReactNode }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const press = useRef<{ x: number; y: number; laser: boolean; timer: ReturnType<typeof setTimeout> } | null>(null)
  const trail = useRef<{ x: number; y: number; at: number }[]>([])
  const frame = useRef(0)

  const draw = () => {
    const surface = canvas.current
    const context = surface?.getContext("2d")
    if (!surface || !context) return
    const now = performance.now()
    trail.current = trail.current.filter((point) => now - point.at < TRAIL_MS)
    context.clearRect(0, 0, surface.width, surface.height)
    context.lineCap = "round"
    context.lineWidth = LASER_WIDTH * devicePixelRatio
    context.strokeStyle = LASER_COLOR
    for (let index = 1; index < trail.current.length; index++) {
      const [from, to] = [trail.current[index - 1]!, trail.current[index]!]
      context.globalAlpha = 1 - (now - to.at) / TRAIL_MS
      context.beginPath()
      context.moveTo(from.x * devicePixelRatio, from.y * devicePixelRatio)
      context.lineTo(to.x * devicePixelRatio, to.y * devicePixelRatio)
      context.stroke()
    }
    frame.current = trail.current.length > 0 ? requestAnimationFrame(draw) : 0
  }
  const point = (event: ReactPointerEvent) => {
    const bounds = event.currentTarget.getBoundingClientRect()
    trail.current.push({ x: event.clientX - bounds.left, y: event.clientY - bounds.top, at: performance.now() })
    if (frame.current === 0) frame.current = requestAnimationFrame(draw)
  }
  useEffect(() => () => cancelAnimationFrame(frame.current), [])
  useEffect(() => {
    const surface = canvas.current!
    const fit = () => {
      surface.width = surface.clientWidth * devicePixelRatio
      surface.height = surface.clientHeight * devicePixelRatio
    }
    fit()
    const observer = new ResizeObserver(fit)
    observer.observe(surface)
    return () => observer.disconnect()
  }, [])

  return (
    <div
      className="relative flex min-h-0 flex-1 touch-none items-center justify-center"
      data-testid="slide-stage"
      onPointerDown={(event) => {
        event.currentTarget.setPointerCapture(event.pointerId)
        const timer = setTimeout(() => {
          if (press.current) press.current.laser = true
        }, LASER_HOLD_MS)
        press.current = { x: event.clientX, y: event.clientY, laser: false, timer }
      }}
      onPointerMove={(event) => {
        const held = press.current
        if (!held) return
        if (!held.laser && Math.hypot(event.clientX - held.x, event.clientY - held.y) > SWIPE / 2) clearTimeout(held.timer)
        if (held.laser) point(event)
      }}
      onPointerUp={(event) => {
        const held = press.current
        press.current = null
        if (!held) return
        clearTimeout(held.timer)
        if (held.laser) return
        const moved = event.clientX - held.x
        if (Math.abs(moved) >= SWIPE) return step(moved < 0 ? 1 : -1)
        const bounds = event.currentTarget.getBoundingClientRect()
        const across = (event.clientX - bounds.left) / bounds.width
        if (across < EDGE) step(-1)
        else if (across > 1 - EDGE) step(1)
      }}
      onPointerCancel={() => {
        if (press.current) clearTimeout(press.current.timer)
        press.current = null
      }}
    >
      {children}
      <canvas ref={canvas} className="pointer-events-none absolute inset-0 size-full" aria-hidden data-testid="laser" />
    </div>
  )
}

/** A slide's button in the strip, which draws its picture once the button comes near the strip's
 * visible part. */
function StripSlide({ index, count, current, go, children }: { index: number; count: number; current: boolean; go: () => void; children: (near: boolean) => ReactNode }) {
  const { ref, near } = useNear<HTMLButtonElement>(STRIP_NEAR)
  return (
    <button ref={ref} type="button" aria-current={current} className="flex h-20 shrink-0 flex-col items-center rounded border border-white/30 p-1 text-xs aria-[current=true]:border-white" onClick={go}>
      {children(near)}
      {slidePosition(index, count)}
    </button>
  )
}

type Turn = <T>(task: () => Promise<T>, signal: AbortSignal) => Promise<T>

/** The picture of `slide`, or why it does not draw. One not drawn yet is drawn once it is not
 * `deferred`, after waiting its `turn` when given one, so pictures that share a turn ask to be drawn
 * one at a time. */
function SlideImage({ hash, file, slide, options, alt, hidden, deferred, turn, className = "max-h-full max-w-full object-contain" }: { hash: string; file: Fields; slide: Slide; options: PictureOptions; alt: string; hidden?: boolean; deferred?: boolean; turn?: Turn; className?: string }) {
  const key = pictureKey(hash, { ...options, camera: slideCamera(slide), frame: slide.id })
  const url = usePicture(key)
  const [refused, setRefused] = useState<{ key: string; reason: string } | null>(null)
  useEffect(() => {
    if (url !== undefined || deferred) return
    const controller = new AbortController()
    const draw = () => slidePicture(hash, file, slide, options, controller.signal)
    const drawn = turn ? turn(draw, controller.signal) : draw()
    drawn.catch((error: unknown) => {
      if (!controller.signal.aborted && error instanceof NotDrawn) setRefused({ key, reason: error.message })
    })
    return () => controller.abort()
  }, [key, url, deferred])
  if (hidden) return null
  if (refused?.key === key) return <p className="max-w-prose p-4 text-center text-sm" role="status">{notDrawn(refused.reason)}</p>
  return url === undefined ? null : <img src={url} alt={alt} draggable={false} className={className} data-testid="slide-picture" />
}
