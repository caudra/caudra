import { lazy, Suspense, useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { formatBytes } from "#web/lib/bytes"
import { svgDataUrl } from "#web/media/client"
import { previewKind, type MediaItem, type MediaSource, type PreviewKind } from "@/media/model"
import "#web/media/media.css"
import { readableAsText } from "./encoding"
import { SIDES, type BinarySideName, type BinarySource } from "./source"
import { BinarySummary } from "./summary"

const Preview = lazy(() => import("#web/media/preview"))
const BinaryText = lazy(async () => ({ default: (await import("./text")).BinaryText }))

export const MODE_LABELS = { preview: "Preview", "2-up": "2-up", swipe: "Swipe", onion: "Onion skin", difference: "Difference", hex: "Hex", text: "Text" }
export const SIDE_LABELS: Record<BinarySideName, string> = { old: "Before", new: "After" }
/** What an absent side says: no old side means the file was added. */
export const ABSENT: Record<BinarySideName, string> = { old: "Added", new: "Deleted" }
export const NO_PREVIEW = "No preview for this file type."
export const LOADING = "Loading…"
const IMAGE_KINDS: ReadonlySet<PreviewKind> = new Set(["image", "svg"])
const PLAYED_KINDS: ReadonlySet<PreviewKind> = new Set(["audio", "video"])
const UNPREVIEWED_KINDS: ReadonlySet<PreviewKind> = new Set(["html", "sheet", "drawing"])
const FULL = 100
const HALF = 50
const CHECKERBOARD = "bg-[repeating-conic-gradient(var(--color-muted)_0_25%,transparent_0_50%)] bg-size-[16px_16px]"
/** Toolbar-sized options whose hit area still reaches 44px on a coarse pointer. */
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"
const SLIDER = "w-full max-w-md accent-primary pointer-coarse:h-11"
const NOTE = "px-3 py-6 text-center text-xs text-muted-foreground"

export type BinaryMode = keyof typeof MODE_LABELS
type Size = { width: number; height: number }
type Loaded = { url?: string; error?: string }
type Sides<T> = Partial<Record<BinarySideName, T>>

/** The kind of viewer the path or either side's content type calls for. HTML never previews, nor
 * does a workbook or a drawing, which their viewers read only as a stored version or a worktree file. */
export function binaryPreviewKind(source: BinarySource): PreviewKind | null {
  const kinds = [
    previewKind({ filename: source.path }),
    ...SIDES.map(side => { const info = source.side(side); return info ? previewKind({ contentType: info.kind }) : null }),
  ]
  return kinds.find(kind => kind !== null && !UNPREVIEWED_KINDS.has(kind)) ?? null
}

/** The modes a diff of `kind` offers: an image compares its sides four ways, the last only
 * when both are there at the same size; anything else that previews shows side by side. Hex
 * and text views of the bytes follow when offered. */
export function binaryModes(kind: PreviewKind | null, sizes: Sides<Size>, both: boolean, { hex, text }: { hex: boolean; text: boolean }): BinaryMode[] {
  const sameSize = !!sizes.old && !!sizes.new && sizes.old.width === sizes.new.width && sizes.old.height === sizes.new.height
  const modes: BinaryMode[] = kind && IMAGE_KINDS.has(kind)
    ? ["2-up", ...both ? ["swipe", "onion"] as const : [], ...both && sameSize ? ["difference"] as const : []]
    : kind ? ["preview"] : []
  return [...modes, ...hex ? ["hex"] as const : [], ...text ? ["text"] as const : []]
}

function failure(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/** Each side's URL while `wanted`, an SVG's as a data URL so `<img>` draws it whatever type its
 * bytes were served as. Every `blob:` URL the source hands over is revoked once done with. */
function useSideUrls(source: BinarySource, wanted: boolean, svg: boolean): Sides<Loaded> {
  const [loaded, setLoaded] = useState<Sides<Loaded>>({})
  useEffect(() => {
    setLoaded({})
    if (!wanted) return
    const controller = new AbortController()
    const { signal } = controller
    const made: string[] = []
    const keep = (url: string) => {
      if (!url.startsWith("blob:")) return
      if (signal.aborted) URL.revokeObjectURL(url)
      else made.push(url)
    }
    for (const side of SIDES) {
      if (!source.side(side)) continue
      void (async () => {
        const url = await source.url(side, signal)
        keep(url)
        return svg ? svgDataUrl(await (await fetch(url, { signal })).blob()) : url
      })().then(
        url => { if (!signal.aborted) setLoaded(previous => ({ ...previous, [side]: { url } })) },
        error => { if (!signal.aborted) setLoaded(previous => ({ ...previous, [side]: { error: failure(error) } })) },
      )
    }
    return () => {
      controller.abort()
      for (const url of made) URL.revokeObjectURL(url)
    }
  }, [source, wanted, svg])
  return loaded
}

type BinaryDiffProps = {
  source: BinarySource
  /** A hex view of the sides, offered as one more mode when given. */
  hex?: (source: BinarySource) => ReactNode
}

/** A binary file's change: its summary, then its sides as the viewer for its kind shows them. */
export function BinaryDiff({ source, hex }: BinaryDiffProps) {
  const old = source.side("old")
  const next = source.side("new")
  const kind = binaryPreviewKind(source)
  const image = kind !== null && IMAGE_KINDS.has(kind)
  const urls = useSideUrls(source, image || (kind !== null && PLAYED_KINDS.has(kind)), kind === "svg")
  const [sizes, setSizes] = useState<Sides<Size>>({})
  useEffect(() => setSizes({}), [source])
  const measured = (side: BinarySideName) => (size: Size) => setSizes(previous => ({ ...previous, [side]: size }))
  const modes = binaryModes(kind, sizes, !!old && !!next, { hex: !!hex, text: readableAsText(source) })
  const [chosen, setChosen] = useState<BinaryMode | null>(null)
  const mode = chosen && modes.includes(chosen) ? chosen : modes[0]
  return <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-auto">
    <div className="flex flex-wrap items-center gap-2 border-b pr-2">
      <div className="min-w-0 flex-1"><BinarySummary old={old} next={next} /></div>
      {modes.length > 1 && <ToggleGroup type="single" role="radiogroup" aria-label="Binary view" variant="outline" size="sm" spacing={0} value={mode}
        onValueChange={value => { if (value) setChosen(value as BinaryMode) }}>
        {modes.map(option => <ToggleGroupItem key={option} value={option} className={OPTION}>{MODE_LABELS[option]}</ToggleGroupItem>)}
      </ToggleGroup>}
    </div>
    {mode === "hex" ? hex?.(source)
      : mode === "text" ? <Suspense fallback={<p className={NOTE}>{LOADING}</p>}><BinaryText source={source} /></Suspense>
      : mode === "swipe" || mode === "onion" ? <Overlay mode={mode} urls={urls} measured={measured} />
      : mode === "difference" && sizes.new ? <Difference old={urls.old?.url} next={urls.new?.url} size={sizes.new} />
      : mode ? <SideBySide source={source} kind={kind!} urls={urls} sizes={sizes} measured={measured} />
      : null}
  </div>
}

type Measured = (side: BinarySideName) => (size: Size) => void

function SideImage({ loaded, alt, measured, className, style }: { loaded?: Loaded; alt: string; measured: (size: Size) => void; className?: string; style?: CSSProperties }) {
  if (!loaded?.url) return <p role="status" className={NOTE}>{loaded?.error ?? LOADING}</p>
  return <img src={loaded.url} alt={alt} draggable={false} className={className} style={style}
    onLoad={event => measured({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })} />
}

/** Old and new beside each other, stacked where the pane is narrow. */
function SideBySide({ source, kind, urls, sizes, measured }: { source: BinarySource; kind: PreviewKind; urls: Sides<Loaded>; sizes: Sides<Size>; measured: Measured }) {
  return <div className="@container">
    <div className="grid gap-3 p-3 @lg:grid-cols-2">
      {SIDES.map(side => {
        const info = source.side(side)
        const size = sizes[side]
        return <figure key={side} aria-label={SIDE_LABELS[side]} className="flex min-w-0 flex-col gap-1">
          <figcaption className="text-xs font-medium text-muted-foreground">{SIDE_LABELS[side]}</figcaption>
          {!info ? <p className={`${NOTE} rounded-md border border-dashed`}>{ABSENT[side]}</p>
            : IMAGE_KINDS.has(kind) ? <div className={`flex min-h-24 items-center justify-center overflow-auto rounded-md border ${CHECKERBOARD}`}>
              <SideImage loaded={urls[side]} alt={`${SIDE_LABELS[side]}: ${source.path}`} measured={measured(side)} className="max-w-full" />
            </div>
            : <SidePreview source={source} kind={kind} side={side} loaded={urls[side]} />}
          {info && <span className="text-xs tabular-nums text-muted-foreground">{[size && `${size.width} × ${size.height}`, info.size !== null && formatBytes(info.size)].filter(Boolean).join(" · ")}</span>}
        </figure>
      })}
    </div>
  </div>
}

function mediaItem(kind: PreviewKind, title: string, source: MediaSource): MediaItem | null {
  if (kind === "pdf") return { kind, title, source, pages: 0 }
  if (kind === "image" || kind === "html") return null
  return { kind, title, source }
}

/** A side a media viewer shows: audio and video play from their URL, a PDF or a table opens
 * in the viewer the source names it for. */
function SidePreview({ source, kind, side, loaded }: { source: BinarySource; kind: PreviewKind; side: BinarySideName; loaded?: Loaded }) {
  const title = `${SIDE_LABELS[side]}: ${source.path}`
  if (PLAYED_KINDS.has(kind)) {
    if (!loaded?.url) return <p role="status" className={NOTE}>{loaded?.error ?? LOADING}</p>
    return kind === "audio" ? <audio controls src={loaded.url} aria-label={title} className="w-full" />
      : <video controls playsInline src={loaded.url} aria-label={title} className="max-h-80 w-full bg-muted" />
  }
  const item = source.media && mediaItem(kind, title, source.media(side))
  return item ? <div className="flex h-96 min-h-0 flex-col overflow-hidden rounded-md border"><Suspense fallback={<p className={NOTE}>{LOADING}</p>}><Preview item={item} /></Suspense></div>
    : <p className={NOTE}>{NO_PREVIEW}</p>
}

/** The new side over the old one: revealed from the left up to a slider, or faded in by it. */
function Overlay({ mode, urls, measured }: { mode: "swipe" | "onion"; urls: Sides<Loaded>; measured: Measured }) {
  const [amount, setAmount] = useState(HALF)
  const style = mode === "swipe" ? { clipPath: `inset(0 ${FULL - amount}% 0 0)` } : { opacity: amount / FULL }
  return <div className="flex flex-col items-center gap-2 p-3">
    <div className={`grid max-w-full overflow-auto rounded-md border ${CHECKERBOARD}`}>
      <SideImage loaded={urls.old} alt={SIDE_LABELS.old} measured={measured("old")} className="col-start-1 row-start-1 max-w-full" />
      <SideImage loaded={urls.new} alt={SIDE_LABELS.new} measured={measured("new")} className="col-start-1 row-start-1 max-w-full" style={style} />
    </div>
    <input type="range" min={0} max={FULL} value={amount} onChange={event => setAmount(Number(event.currentTarget.value))}
      aria-label={mode === "swipe" ? "How much of the new side shows" : "Opacity of the new side"} className={SLIDER} />
  </div>
}

function loadImage(url: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const image = new Image()
    image.onload = () => resolve(image)
    image.onerror = () => reject(new Error("The image could not be drawn."))
    image.src = url
  })
}

/** Each pixel's difference between the sides: black where they match. */
function Difference({ old, next, size }: { old?: string; next?: string; size: Size }) {
  const canvas = useRef<HTMLCanvasElement>(null)
  const [error, setError] = useState("")
  useEffect(() => {
    const context = canvas.current?.getContext("2d")
    if (!context || !old || !next) return
    let live = true
    Promise.all([loadImage(old), loadImage(next)]).then(([before, after]) => {
      if (!live) return
      context.globalCompositeOperation = "source-over"
      context.clearRect(0, 0, size.width, size.height)
      context.drawImage(before, 0, 0)
      context.globalCompositeOperation = "difference"
      context.drawImage(after, 0, 0)
    }, problem => { if (live) setError(failure(problem)) })
    return () => { live = false }
  }, [old, next, size.width, size.height])
  return <div className="flex flex-col items-center gap-2 p-3">
    <canvas ref={canvas} width={size.width} height={size.height} role="img" aria-label="Difference between the sides" className="max-w-full rounded-md border bg-black" />
    {error && <p role="alert" className="text-xs text-destructive">{error}</p>}
  </div>
}
