import { useEffect, useRef, useState, type CSSProperties } from "react"

import { ABSENT, SIDE_LABELS } from "#web/binary/diff"
import { alignedFrame, type Alignment, type Frame, type Highlight, type Rect, type Size } from "#web/binary/highlight"
import { highlightImages, highlightRefusal, pixelRefusal } from "#web/binary/highlight-run"
import { imageSize, MAX_IMAGE_PIXELS, svgSize } from "#web/binary/image-size"
import { sideBytes, SIDES, type BinarySideName, type BinarySource } from "#web/binary/source"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { formatBytes } from "#web/lib/bytes"
import { svgDataUrl } from "#web/media/client"
import { errorMessage } from "@/lib/error-message"
import { previewKind } from "@/media/model"
import type { Sides, VisualKind, VisualProps } from "./kind"
import { visualPane } from "./pane"

export const IMAGE_MODE_LABELS = { highlight: "Highlight", "2-up": "2-up", swipe: "Swipe", onion: "Onion skin", difference: "Difference" }
export const ALIGNMENT_LABELS: Record<Alignment, string> = { "top-left": "Top left", scale: "Scale to fit" }
export const NO_PIXELS_CHANGED = "No pixels changed"
export const UNDRAWABLE = "The image could not be drawn."
export const sizeUnread = (side: BinarySideName) => `${SIDE_LABELS[side]}: Visual draws an image only once it reads the size the image declares, and it could not read this one's.`
export const tooLargeToDraw = (side: BinarySideName, { width, height }: Size) =>
  `${SIDE_LABELS[side]}: ${width.toLocaleString("en-US")} × ${height.toLocaleString("en-US")} pixels, past the ${MAX_IMAGE_PIXELS.toLocaleString("en-US")} pixels Visual draws of a side.`
export const largestOutlined = (shown: number) => `Outlining the ${shown} largest.`
const PERCENT = 100
const SMALLEST_PERCENT = 0.1
const FULL = 100
const HALF = 50
const CHECKERBOARD = "bg-[repeating-conic-gradient(var(--color-muted)_0_25%,transparent_0_50%)] bg-size-[16px_16px]"
/** Toolbar-sized options whose hit area still reaches 44px on a coarse pointer. */
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"
const SLIDER = "w-full max-w-md accent-primary pointer-coarse:h-11"
const NOTE = "px-3 py-6 text-center text-xs text-muted-foreground"

export type ImageMode = keyof typeof IMAGE_MODE_LABELS
/** A side drawn: its URL, its decoded image, and its size. */
export type ImageSide = { url: string; image: HTMLImageElement; width: number; height: number }
/** What Highlight found with the sides aligned so, or why it compares nothing. */
export type ImageChanges = { highlight: Highlight; alignment: Alignment } | { refused: string | null }

/** The modes a diff of images offers: Highlight first while both sides are there and comparable,
 * then each side alone or both laid over each other, and Difference while it draws them aligned so. */
export function imageModes({ old, new: next }: Sides<ImageSide>, changes: ImageChanges, alignment: Alignment): ImageMode[] {
  if (!old || !next) return ["2-up"]
  return [...("highlight" in changes ? ["highlight"] as const : []), "2-up", "swipe", "onion", ...pixelRefusal(old, next, alignment) === null ? ["difference"] as const : []]
}

const sameSize = ({ old, new: next }: Sides<ImageSide>) => !!old && !!next && old.width === next.width && old.height === next.height

/** "3 regions, 2.5% of pixels changed", or that none did. */
export function highlightText({ count, changed, total }: Highlight): string {
  if (changed === 0) return NO_PIXELS_CHANGED
  const share = (changed / total) * PERCENT
  const percent = share < SMALLEST_PERCENT ? `<${SMALLEST_PERCENT}%` : `${share.toLocaleString("en-US", { maximumFractionDigits: 1 })}%`
  return `${count.toLocaleString("en-US")} ${count === 1 ? "region" : "regions"}, ${percent} of pixels changed`
}

function decoded(url: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const image = new Image()
    image.onload = () => resolve(image)
    image.onerror = () => reject(new Error(UNDRAWABLE))
    image.src = url
  })
}

/** Why the browser's decoder must not see a side whose bytes declare `size`: it is past what Visual
 * draws, or null for a size they do not declare; null when it may draw them. */
export function drawRefusal(side: BinarySideName, size: Size | null): string | null {
  if (!size) return sizeUnread(side)
  return size.width * size.height > MAX_IMAGE_PIXELS ? tooLargeToDraw(side, size) : null
}

export const imageKind: VisualKind<ImageSide, ImageChanges, Alignment> = {
  async load(source, side, signal) {
    const svg = [source.path, source.side(side)?.kind].some(name => name && (previewKind({ filename: name }) === "svg" || previewKind({ contentType: name }) === "svg"))
    const bytes = await sideBytes(source, side, signal)
    const refused = drawRefusal(side, svg ? svgSize(new TextDecoder().decode(bytes)) : imageSize(bytes))
    if (refused) throw new Error(refused)
    const url = svg ? await svgDataUrl(new Blob([bytes])) : URL.createObjectURL(new Blob([bytes], { type: source.side(side)?.kind }))
    try {
      const image = await decoded(url)
      return { url, image, width: image.naturalWidth, height: image.naturalHeight }
    } catch (error) {
      if (url.startsWith("blob:")) URL.revokeObjectURL(url)
      throw error
    }
  },
  release({ url }) {
    if (url.startsWith("blob:")) URL.revokeObjectURL(url)
  },
  options: "top-left",
  async compare({ old, new: next }, alignment, signal) {
    if (!old || !next) return { refused: null }
    const refused = highlightRefusal(old, next, alignment)
    if (refused !== null) return { refused }
    try {
      return { highlight: await highlightImages(old.image, next.image, alignment, signal), alignment }
    } catch (error) {
      signal.throwIfAborted()
      return { refused: errorMessage(error) }
    }
  },
  View: ImageView,
}

export const ImageDiff = visualPane(imageKind)

function ImageView({ source, sides, changes, options: alignment, setOptions }: VisualProps<ImageSide, ImageChanges, Alignment>) {
  const modes = imageModes(sides, changes, alignment)
  const [chosen, setChosen] = useState<ImageMode | null>(null)
  const fallback = sameSize(sides) && modes.includes("highlight") ? "highlight" : "2-up"
  const mode = chosen && modes.includes(chosen) ? chosen : fallback
  const refused = "refused" in changes ? changes.refused : null
  const aligned = (mode === "highlight" || mode === "difference" || refused !== null) && !!sides.old && !!sides.new && !sameSize(sides)
  return <div className="flex min-w-0 flex-col">
    {(modes.length > 1 || aligned) && <div className="flex flex-wrap items-center gap-2 px-3 pt-2">
      {modes.length > 1 && <ToggleGroup type="single" role="radiogroup" aria-label="Image view" variant="outline" size="sm" spacing={0} value={mode}
        onValueChange={value => { if (value) setChosen(value as ImageMode) }}>
        {modes.map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{IMAGE_MODE_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>}
      {aligned && <ToggleGroup type="single" role="radiogroup" aria-label="Alignment" variant="outline" size="sm" spacing={0} value={alignment}
        onValueChange={value => { if (value) setOptions(value as Alignment) }}>
        {(Object.keys(ALIGNMENT_LABELS) as Alignment[]).map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{ALIGNMENT_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>}
      {refused && <p role="status" className="text-xs text-muted-foreground">{refused}</p>}
    </div>}
    {mode === "highlight" && "highlight" in changes && sides.old && sides.new ? <HighlightView next={sides.new} frame={alignedFrame(sides.old, sides.new, changes.alignment)} highlight={changes.highlight} />
      : mode === "swipe" || mode === "onion" ? <Overlay mode={mode} sides={sides} />
      : mode === "difference" && sides.old && sides.new ? <Difference old={sides.old} next={sides.new} frame={alignedFrame(sides.old, sides.new, alignment)} />
      : <SideBySide source={source} sides={sides} />}
  </div>
}

/** Where `rect` sits in `frame`, as percentages a positioned element takes. */
function placed(rect: Rect, frame: Frame): CSSProperties {
  return { left: `${(rect.x / frame.width) * PERCENT}%`, top: `${(rect.y / frame.height) * PERCENT}%`, width: `${(rect.width / frame.width) * PERCENT}%`, height: `${(rect.height / frame.height) * PERCENT}%` }
}

/** The new side with each region of changed pixels outlined, and how much changed. */
function HighlightView({ next, frame, highlight }: { next: ImageSide; frame: Frame; highlight: Highlight }) {
  const summary = highlightText(highlight)
  return <figure className="flex flex-col items-center gap-2 p-3" aria-label="Highlight">
    <figcaption role="status" className="text-xs font-medium">{summary}{highlight.count > highlight.regions.length && ` ${largestOutlined(highlight.regions.length)}`}</figcaption>
    <div className={`relative max-w-full rounded-md border ${CHECKERBOARD}`} style={{ width: frame.width, aspectRatio: `${frame.width} / ${frame.height}` }}>
      <img src={next.url} alt={`${SIDE_LABELS.new}, ${summary}`} draggable={false} className="absolute max-w-none" style={placed(frame.new, frame)} />
      {highlight.regions.map((region, index) => <span key={index} data-region="" aria-hidden
        className="pointer-events-none absolute outline-2 outline-offset-1 outline-dashed outline-(--git-modified)" style={placed(region, frame)} />)}
    </div>
  </figure>
}

function SideImage({ side, alt, className, style }: { side: Pick<ImageSide, "url">; alt: string; className?: string; style?: CSSProperties }) {
  return <img src={side.url} alt={alt} draggable={false} className={className} style={style} />
}

/** Old and new beside each other, stacked where the pane is narrow. */
function SideBySide({ source, sides }: { source: BinarySource; sides: Sides<ImageSide> }) {
  return <div className="@container">
    <div className="grid gap-3 p-3 @lg:grid-cols-2">
      {SIDES.map(name => {
        const side = sides[name]
        const bytes = source.side(name)?.size
        return <figure key={name} aria-label={SIDE_LABELS[name]} className="flex min-w-0 flex-col gap-1">
          <figcaption className="text-xs font-medium text-muted-foreground">{SIDE_LABELS[name]}</figcaption>
          {!side ? <p className={`${NOTE} rounded-md border border-dashed`}>{ABSENT[name]}</p>
            : <div className={`flex min-h-24 items-center justify-center overflow-auto rounded-md border ${CHECKERBOARD}`}>
              <SideImage side={side} alt={`${SIDE_LABELS[name]}: ${source.path}`} className="max-w-full" />
            </div>}
          {side && <span className="text-xs tabular-nums text-muted-foreground">{[`${side.width} × ${side.height}`, bytes != null && formatBytes(bytes)].filter(Boolean).join(" · ")}</span>}
        </figure>
      })}
    </div>
  </div>
}

/** The new side over the old one: revealed from the left up to a slider, or faded in by it. */
export function Overlay({ mode, sides }: { mode: "swipe" | "onion"; sides: Sides<Pick<ImageSide, "url">> }) {
  const [amount, setAmount] = useState(HALF)
  const style = mode === "swipe" ? { clipPath: `inset(0 ${FULL - amount}% 0 0)` } : { opacity: amount / FULL }
  return <div className="flex flex-col items-center gap-2 p-3">
    <div className={`grid max-w-full overflow-auto rounded-md border ${CHECKERBOARD}`}>
      {sides.old && <SideImage side={sides.old} alt={SIDE_LABELS.old} className="col-start-1 row-start-1 max-w-full" />}
      {sides.new && <SideImage side={sides.new} alt={SIDE_LABELS.new} className="col-start-1 row-start-1 max-w-full" style={style} />}
    </div>
    <input type="range" min={0} max={FULL} value={amount} onChange={event => setAmount(Number(event.currentTarget.value))}
      aria-label={mode === "swipe" ? "How much of the new side shows" : "Opacity of the new side"} className={SLIDER} />
  </div>
}

/** Each pixel's difference between the sides as `frame` aligns them: black where they match. */
function Difference({ old, next, frame }: { old: ImageSide; next: ImageSide; frame: Frame }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const [error, setError] = useState("")
  useEffect(() => {
    const context = canvas.current?.getContext("2d")
    if (!context) return setError(UNDRAWABLE)
    setError("")
    context.globalCompositeOperation = "source-over"
    context.clearRect(0, 0, frame.width, frame.height)
    context.drawImage(old.image, frame.old.x, frame.old.y, frame.old.width, frame.old.height)
    context.globalCompositeOperation = "difference"
    context.drawImage(next.image, frame.new.x, frame.new.y, frame.new.width, frame.new.height)
  }, [old, next, frame.width, frame.height, frame.old.x, frame.old.y, frame.old.width, frame.old.height, frame.new.x, frame.new.y, frame.new.width, frame.new.height])
  return <div className="flex flex-col items-center gap-2 p-3">
    <canvas ref={canvas} width={frame.width} height={frame.height} role="img" aria-label="Difference between the sides" className="max-w-full rounded-md border bg-black" />
    {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
  </div>
}
