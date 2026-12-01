import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react"

import { ABSENT, SIDE_LABELS } from "#web/binary/diff"
import { sideBytes, SIDES, type BinarySideName } from "#web/binary/source"
import { useResolvedTheme } from "#web/components/theme"
import { Button } from "#web/components/ui/button"
import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { workerAnswer } from "#web/lib/worker-answer"
import { drawingPicture, EmptyDrawing, NotDrawn, pictureKey, usePicture, VIEW_PIXELS, type DrawableDrawing, type PictureOptions } from "#web/media/drawing-render"
import { LOADING_DRAWING, notDrawn } from "#web/media/drawing-words"
import { CHANGE_KINDS, countsText, detailText, notCompared, unionFrame, type ChangeKind, type DrawingChanges, type ElementChange } from "@/drawing/compare"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { drawn } from "@/drawing/restore"
import { openDrawing, TOO_LARGE } from "@/drawing/scene"
import { pictureScale, type Frame } from "@/drawing/work"
import { errorMessage } from "@/lib/error-message"
import { cyrb53 } from "@/lib/hash"
import type { DrawingCompareRequest } from "./drawing.worker"
import { Overlay } from "./image"
import type { Sides, VisualKind, VisualProps } from "./kind"
import { visualPane } from "./pane"

export const DRAWING_MODE_LABELS = { changes: "Changes", "2-up": "2-up", swipe: "Swipe", onion: "Onion skin" }
export const CHANGE_LABELS: Record<ChangeKind, string> = { changed: "Changed", added: "Added", removed: "Removed", reordered: "Reordered" }
export const NO_ELEMENT_CHANGES = "No elements changed."
export const SHOW_ALL = "Show all"
export const CHANGES_LIST = "Changed elements"
export const backgroundChanged = (old: string, next: string) => `Canvas colour ${old} → ${next}`
export const notListed = (count: number) => `${count.toLocaleString("en-US")} more not listed.`
export const sideNote = (side: BinarySideName, note: string) => `${SIDE_LABELS[side]}: ${note}`
export const elementName = ({ type, label }: ElementChange) => (label === null ? type : `${type} ${JSON.stringify(label)}`)
/** How long a comparison runs before its worker is ended. */
export const COMPARE_DEADLINE_MS = 30_000
export const COMPARED_TOO_LONG = `Comparing the drawings took longer than ${COMPARE_DEADLINE_MS / 1000} seconds.`
export const NOT_COMPARED = "The drawings could not be compared."
/** The scene units a mark reaches past the area it marks, so a straight line still shows one. */
const MARK_PAD = 4
/** The share of the view an element picked from the list fills once zoomed to. */
const ZOOM_SHARE = 0.5
const MAX_ZOOM = 8
const PERCENT = 100
const MARK_STYLES: Record<ChangeKind, string> = {
  added: "outline-2 outline-(--git-added)",
  removed: "overflow-hidden bg-destructive/10 outline-2 outline-dashed outline-destructive",
  changed: "outline-2 outline-(--git-modified)",
  reordered: "outline-2 outline-dotted outline-(--git-modified)",
}
const DOT_STYLES: Record<ChangeKind, string> = { added: "bg-(--git-added)", removed: "bg-destructive", changed: "bg-(--git-modified)", reordered: "bg-(--git-modified)" }
const FOCUSED = "ring-4 ring-ring/60"
/** Toolbar-sized options whose hit area still reaches 44px on a coarse pointer. */
const OPTION = "h-7 px-2.5 text-xs pointer-coarse:min-h-11 pointer-coarse:px-3"
const NOTE = "px-3 py-1 text-xs text-muted-foreground"

export type DrawingMode = keyof typeof DRAWING_MODE_LABELS
/** A drawing side: its file, the key its pictures are kept under, and the drawing opened to draw,
 * or why it does not draw. */
export type DrawingSide = { text: string; key: string; drawing: DrawableDrawing | null; refused: string | null }
/** A side's picture of the diff's area, why it has none, that it draws nothing, or that it is
 * drawing; null where the file is absent. */
type Pictured = { url: string } | { refused: string } | { empty: true } | { pending: true } | null
type Mark = { index: number; kind: ChangeKind; area: Frame; ghost: boolean }

export const drawingKind: VisualKind<DrawingSide, DrawingChanges> & { picture: typeof drawingPicture } = {
  async load(source, side, signal) {
    const size = source.side(side)?.size
    const tooLarge = new Error(sideNote(side, notCompared(TOO_LARGE)))
    if (size != null && size > DRAWING_LIMITS.bytes) throw tooLarge
    const bytes = await sideBytes(source, side, signal)
    if (bytes.length > DRAWING_LIMITS.bytes) throw tooLarge
    const text = new TextDecoder().decode(bytes)
    const opened = openDrawing(text, bytes.length)
    const key = source.side(side)?.hash ?? `${cyrb53(text)}:${text.length}`
    return "refused" in opened ? { text, key, drawing: null, refused: opened.refused } : { text, key, drawing: opened, refused: null }
  },
  options: undefined,
  async compare({ old, new: next }, _options, signal) {
    const request: DrawingCompareRequest = { old: old?.text ?? null, next: next?.text ?? null, labels: SIDE_LABELS }
    const worker = new Worker(new URL("./drawing.worker.ts", import.meta.url), { type: "module" })
    return (await workerAnswer<{ changes: DrawingChanges }>(worker, request, signal, COMPARE_DEADLINE_MS, COMPARED_TOO_LONG, NOT_COMPARED)).changes
  },
  View: DrawingView,
  picture: drawingPicture,
}

export const DrawingDiff = visualPane(drawingKind)

/** The area both sides' pictures frame, at one scale: all either side draws, and every listed
 * change, so each mark lands on both pictures. Null when there is nothing to frame. It holds the
 * area each side's gate priced, so a picture of it draws at no larger a scale and costs no more. */
export function diffFrame(sides: Sides<DrawingSide>, { changes }: DrawingChanges): Frame | null {
  const drawnArea = (side: DrawingSide | null) => (side?.drawing && side.drawing.scene.elements.some(drawn) ? side.drawing.scene.area : null)
  return unionFrame([...SIDES.map((name) => drawnArea(sides[name])), ...changes.flatMap((change) => [change.old, change.new]).map((area) => area && padded(area))])
}

/** How far the view zooms in to show `area` of `frame`: enough for it to fill about half the view,
 * never out past the whole frame, and never past `MAX_ZOOM`. */
export function zoomFor(area: Frame, frame: Frame): number {
  const { width, height } = padded(area)
  return Math.min(MAX_ZOOM, Math.max(1, ZOOM_SHARE * Math.min(frame.width / width, frame.height / height)))
}

/** The marks of the view that lays the changes over the new side: removed elements ghosted where
 * they were, and the rest where they are. */
export function overlayMarks({ changes }: DrawingChanges): Mark[] {
  return changes.map(({ kind, old, new: next }, index) => ({ index, kind, area: (next ?? old)!, ghost: next === null }))
}

/** The marks on `side`'s own picture: the elements it has that the other side lacks or changed. */
export function sideMarks({ changes }: DrawingChanges, side: BinarySideName): Mark[] {
  return changes.flatMap(({ kind, old, new: next }, index) => {
    const area = side === "old" ? old : next
    return area ? [{ index, kind, area, ghost: false }] : []
  })
}

/** The modes a drawing's diff offers: the changes laid over the new side and the sides beside each
 * other always, and the sides laid over each other once both draw. */
export function drawingModes(pictures: Sides<Pictured>): DrawingMode[] {
  const both = SIDES.every((side) => pictures[side] !== null && "url" in pictures[side])
  return ["changes", "2-up", ...(both ? (["swipe", "onion"] as const) : [])]
}

function padded({ x, y, width, height }: Frame): Frame {
  return { x: x - MARK_PAD, y: y - MARK_PAD, width: width + 2 * MARK_PAD, height: height + 2 * MARK_PAD }
}

/** Where `area` sits in `frame`, as percentages a positioned element takes. */
function placed(area: Frame, frame: Frame): CSSProperties {
  return { left: `${((area.x - frame.x) / frame.width) * PERCENT}%`, top: `${((area.y - frame.y) / frame.height) * PERCENT}%`, width: `${(area.width / frame.width) * PERCENT}%`, height: `${(area.height / frame.height) * PERCENT}%` }
}

/** Where a picture of all of `frame` sits inside an element placed on `area`, so the element shows
 * the part of it under `area`. */
function under(area: Frame, frame: Frame): CSSProperties {
  return { left: `${((frame.x - area.x) / area.width) * PERCENT}%`, top: `${((frame.y - area.y) / area.height) * PERCENT}%`, width: `${(frame.width / area.width) * PERCENT}%`, height: `${(frame.height / area.height) * PERCENT}%` }
}

/** `side`'s picture of `frame`, drawn once and kept with the page's images. */
function useSidePicture(side: DrawingSide | null, frame: Frame | null, theme: PictureOptions["theme"]): Pictured {
  const options: PictureOptions | null = frame && { theme, pixels: VIEW_PIXELS, camera: frame }
  const blocked = side?.refused ?? null
  const key = side?.drawing && options && !blocked ? pictureKey(side.key, options) : null
  const url = usePicture(key)
  const [failed, setFailed] = useState<{ key: string; error: unknown } | null>(null)
  useEffect(() => {
    if (key === null || url !== undefined || !side?.drawing || !options) return
    const controller = new AbortController()
    drawingKind.picture(side.key, side.drawing, options, controller.signal).catch((error: unknown) => {
      if (!controller.signal.aborted) setFailed({ key, error })
    })
    return () => controller.abort()
  }, [key, url])
  if (!side) return null
  if (blocked) return { refused: notDrawn(blocked) }
  const failure = failed !== null && failed.key === key ? failed.error : null
  if (failure instanceof EmptyDrawing || key === null) return { empty: true }
  if (failure !== null) return { refused: failure instanceof NotDrawn ? notDrawn(failure.message) : errorMessage(failure) }
  return url === undefined ? { pending: true } : { url }
}

function pictureUrl(picture: Pictured): { url: string } | null {
  return picture && "url" in picture ? picture : null
}

function DrawingView({ sides, changes }: VisualProps<DrawingSide, DrawingChanges, undefined>) {
  const theme = useResolvedTheme()
  const frame = useMemo(() => diffFrame(sides, changes), [sides, changes])
  const pictures: Sides<Pictured> = { old: useSidePicture(sides.old, frame, theme), new: useSidePicture(sides.new, frame, theme) }
  const modes = drawingModes(pictures)
  const [chosen, setChosen] = useState<DrawingMode | null>(null)
  const mode = chosen && modes.includes(chosen) ? chosen : "changes"
  const [focus, setFocus] = useState<number | null>(null)
  const focused = focus === null ? null : changes.changes[focus]
  const zoom = focused && frame ? zoomFor((focused.new ?? focused.old)!, frame) : 1
  const stage = (base: Pictured, marks: Mark[], ghost: Pictured = null) => frame && <Stage frame={frame} base={base} ghost={ghost} marks={marks} zoom={zoom} focus={focus} />
  return (
    <div className="@container flex min-w-0 flex-col">
      <div className="flex flex-wrap items-center gap-2 px-3 pt-2">
        <ToggleGroup type="single" role="radiogroup" aria-label="Drawing view" variant="outline" size="sm" spacing={0} value={mode}
          onValueChange={(value) => { if (value) setChosen(value as DrawingMode) }}>
          {modes.map((option) => <ToggleGroupItem key={option} value={option} className={OPTION}>{DRAWING_MODE_LABELS[option]}</ToggleGroupItem>)}
        </ToggleGroup>
        {focus !== null && <Button type="button" variant="outline" size="sm" className={OPTION} onClick={() => setFocus(null)}>{SHOW_ALL}</Button>}
      </div>
      {SIDES.map((side) => {
        const picture = pictures[side]
        return picture && "refused" in picture ? <p key={side} role="status" className={NOTE}>{sideNote(side, picture.refused)}</p> : null
      })}
      <div className="grid gap-3 p-3 @3xl:grid-cols-[minmax(0,1fr)_minmax(14rem,20rem)]">
        <div className="min-w-0">
          {mode === "swipe" || mode === "onion" ? <Overlay mode={mode} sides={{ old: pictureUrl(pictures.old), new: pictureUrl(pictures.new) }} />
            : mode === "2-up" ? <div className="grid gap-3 @lg:grid-cols-2">
              {SIDES.map((side) => <figure key={side} aria-label={SIDE_LABELS[side]} className="flex min-w-0 flex-col gap-1">
                <figcaption className="text-xs font-medium text-muted-foreground">{SIDE_LABELS[side]}</figcaption>
                {sides[side] ? stage(pictures[side], sideMarks(changes, side)) : <p className={`${NOTE} rounded-md border border-dashed py-6 text-center`}>{ABSENT[side]}</p>}
              </figure>)}
            </div>
            : <figure aria-label={DRAWING_MODE_LABELS.changes} className="min-w-0">{stage(pictures.new, overlayMarks(changes), pictures.old)}</figure>}
        </div>
        <ChangeList changes={changes} focus={focus} onFocus={(index) => setFocus(index === focus ? null : index)} />
      </div>
    </div>
  )
}

/** A side's picture of `frame`, or blank where it has none, with `marks` laid over it, `ghost`'s
 * picture showing through the marks of removed elements, and zoomed to the `focus` mark. */
function Stage({ frame, base, ghost, marks, zoom, focus }: { frame: Frame; base: Pictured; ghost: Pictured; marks: Mark[]; zoom: number; focus: number | null }) {
  const scroller = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (focus === null) return
    for (const mark of scroller.current?.querySelectorAll<HTMLElement>("[data-mark]") ?? [])
      if (mark.dataset.mark === String(focus)) mark.scrollIntoView?.({ block: "center", inline: "center" })
  }, [focus, zoom])
  const natural = Math.round(frame.width * pictureScale(frame.width, frame.height, VIEW_PIXELS))
  const ghostUrl = pictureUrl(ghost)?.url
  return (
    <div className="flex flex-col gap-1">
      <div ref={scroller} className="max-h-[70dvh] overflow-auto rounded-md border bg-background">
        <div className="relative" data-zoom={zoom} style={{ width: `calc(${zoom} * min(100%, ${natural}px))`, aspectRatio: `${frame.width} / ${frame.height}` }}>
          {base && "url" in base && <img src={base.url} alt="" draggable={false} className="absolute inset-0 size-full" />}
          {marks.map(({ index, kind, area, ghost: ghosted }) => {
            const box = padded(area)
            return (
              <span key={index} data-mark={index} data-change={kind} aria-hidden className={`pointer-events-none absolute rounded-sm ${MARK_STYLES[kind]} ${index === focus ? FOCUSED : ""}`} style={placed(box, frame)}>
                {ghosted && ghostUrl && <img src={ghostUrl} alt="" draggable={false} className="absolute max-w-none opacity-40" style={under(box, frame)} />}
              </span>
            )
          })}
        </div>
      </div>
      {base && "pending" in base && <p role="status" className={NOTE}>{LOADING_DRAWING}</p>}
    </div>
  )
}

/** How many elements changed of each kind, and each listed change, which zooms to it when picked. */
function ChangeList({ changes, focus, onFocus }: { changes: DrawingChanges; focus: number | null; onFocus: (index: number) => void }) {
  const unlisted = CHANGE_KINDS.reduce((sum, kind) => sum + changes.counts[kind], 0) - changes.changes.length
  return (
    <section aria-label="Drawing changes" className="flex min-w-0 flex-col gap-2 text-xs">
      <p role="status" className="font-medium">{countsText(changes.counts) ?? NO_ELEMENT_CHANGES}</p>
      {changes.background && <p className="text-muted-foreground">{backgroundChanged(changes.background.old, changes.background.new)}</p>}
      {changes.changes.length > 0 && (
        <ul aria-label={CHANGES_LIST} className="flex max-h-[70dvh] flex-col gap-1 overflow-auto">
          {changes.changes.map((change, index) => (
            <li key={index}>
              <button type="button" aria-pressed={focus === index} onClick={() => onFocus(index)}
                className="flex w-full min-w-0 flex-col items-start gap-0.5 rounded-md border px-2 py-1.5 text-left hover:bg-muted aria-pressed:bg-muted focus-visible:outline-2 focus-visible:outline-ring pointer-coarse:min-h-11">
                <span className="flex w-full min-w-0 items-center gap-1.5">
                  <span aria-hidden className={`size-2 shrink-0 rounded-full ${DOT_STYLES[change.kind]}`} />
                  <span className="font-medium">{CHANGE_LABELS[change.kind]}</span>
                  <span className="min-w-0 truncate">{elementName(change)}</span>
                </span>
                {change.details.length > 0 && <span className="break-words text-muted-foreground">{change.details.map(detailText).join("; ")}</span>}
              </button>
            </li>
          ))}
        </ul>
      )}
      {unlisted > 0 && <p className="text-muted-foreground">{notListed(unlisted)}</p>}
    </section>
  )
}
