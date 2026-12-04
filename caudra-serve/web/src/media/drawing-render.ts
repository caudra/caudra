import { useCallback, useLayoutEffect, useSyncExternalStore } from "react"

import { readDrawing, type DrawingTarget } from "@/drawing/file"
import { DRAWING_LIMITS } from "@/drawing/limits"
import type { Fields } from "@/drawing/restore"
import { byteLength } from "@/composer/draft"
import { drawingFileOf, omissions, openDrawing, overBudget, readOnlyReasons, type LeftOutCounts } from "@/drawing/scene"
import type { Skeleton } from "@/sheet/draft"
import { slideFile, slideScene, type Slide } from "@/drawing/slides"
import { cyrb53 } from "@/lib/hash"
import { turns } from "#web/lib/turns"
import type { DrawingMedia } from "@/media/model"
import { mediaRequest } from "./client"
import { EmptyDrawing, exported, gatedDrawing, inPackage, loadExcalidraw, NotDrawn, slideCamera, VIEW_PIXELS, type DrawableDrawing, type PictureOptions } from "./drawing-export"
import { BUSY, IMAGE_TOO_HEAVY, IMAGE_UNREADABLE } from "./drawing-words"
import { images } from "./image-store"

export { EmptyDrawing, gatedDrawing, loadExcalidraw, NotDrawn, slideCamera, VIEW_PIXELS, type DrawableDrawing, type PictureOptions }

/** The pixels a card's picture of a drawing holds at most. */
export const CARD_PIXELS = 500_000
/** The longest side of a picture attached to a prompt, which the agent sizes the images it reads to
 * (`MAX_EDGE` in caudra-agent's `tools/image_bytes.rs`). */
export const ATTACHED_SIDE = 1568
/** How much each side of an attached picture shrinks while it is over the bytes it may hold. */
const ATTACHED_SHRINK = Math.SQRT1_2
/** The shortest long side an attached picture shrinks to before it gives up. */
const MIN_ATTACHED_SIDE = 256
/** The most drawings that wait their turn to be drawn. */
const MAX_WAITING = 8
const KEY_PREFIX = "drawing:"
const NO_UNSUBSCRIBE = () => {}
const NOTHING_LEFT_OUT: LeftOutCounts = new Map()
/** The fields of a drawing file that change no picture of it: an element's version and when it
 * changed, and a slide's notes. */
const UNDRAWN_FIELDS: ReadonlySet<string> = new Set(["version", "versionNonce", "updated", "notes"])

/** A picture of a drawing, and what it draws in place of what it leaves out. */
interface Picture {
  blob: Blob
  leftOut: LeftOutCounts
}

const drawings = turns(MAX_WAITING, BUSY)
/** What each picture draws in place of what it leaves out, kept as long as the page keeps the picture. */
const leftOuts = new WeakMap<Blob, LeftOutCounts>()
/** The hash of what each slide of a parsed drawing file shows at each step, kept as long as the file. */
const slideHashes = new WeakMap<Fields, Map<string, string>>()

/** A PNG of `drawing` as the package's export draws it, and what it draws in place of what it leaves
 * out, as `exported` frames and checks it. */
async function picture(drawing: DrawableDrawing, options: PictureOptions): Promise<Picture> {
  const { result, leftOut } = await exported(drawing, options, (excalidraw, { data, config }) => excalidraw.exportScene({ type: "png", data, config }))
  return { blob: result, leftOut }
}

/** Why an editor leaves out the images it added to the drawing file `text`, or null when a viewer
 * would still picture the drawing whole in `theme` and let you edit it, as it checks a drawing it
 * opens: within the gate, and drawn by the package with every image loaded. */
export async function editRefusal(text: string, theme: PictureOptions["theme"]): Promise<string | null> {
  const drawing = openDrawing(text, byteLength(text))
  if ("refused" in drawing) return IMAGE_TOO_HEAVY
  if (readOnlyReasons(drawing).length > 0) return drawing.leftOut.has("unread") ? IMAGE_UNREADABLE : IMAGE_TOO_HEAVY
  try {
    const { leftOut } = await picture(drawing, { theme, pixels: VIEW_PIXELS })
    return readOnlyReasons(drawing, leftOut).length === 0 ? null : leftOut.has("unread") ? IMAGE_UNREADABLE : IMAGE_TOO_HEAVY
  } catch (error) {
    return error instanceof EmptyDrawing ? null : IMAGE_UNREADABLE
  }
}

/** The key the page keeps the picture of the drawing whose file hashes to `hash` under. */
export function pictureKey(hash: string, { theme, pixels, side = DRAWING_LIMITS.pictureSide, enlarge = DRAWING_LIMITS.pictureScale, camera, frame, step }: PictureOptions): string {
  const area = camera ? `:${camera.x},${camera.y},${camera.width},${camera.height}` : ""
  return `${KEY_PREFIX}${hash}:${theme}:${pixels}:${side}:${enlarge}${area}${frame === undefined ? "" : `#${JSON.stringify(frame)}`}${step === undefined ? "" : `@${step}`}`
}

/** The key the page keeps the picture `slidePicture` draws of `slide` of the parsed drawing file
 * `file` under: what the slide shows by the step `options` names, so a change elsewhere in the file
 * keeps the picture. */
export function slidePictureKey(file: Fields, slide: Slide, options: PictureOptions): string {
  return pictureKey(slideHash(file, slide, options.step), { ...options, camera: slideCamera(slide), frame: slide.id })
}

function slideHash(file: Fields, slide: Slide, step: number | undefined): string {
  let hashes = slideHashes.get(file)
  if (!hashes) slideHashes.set(file, (hashes = new Map()))
  const key = `${slide.id}@${step ?? ""}`
  let hash = hashes.get(key)
  if (hash === undefined) {
    hash = cyrb53(JSON.stringify(slideScene(file, slide, step), (field, value: unknown) => (UNDRAWN_FIELDS.has(field) ? undefined : value)))
    hashes.set(key, hash)
  }
  return hash
}

/** A PNG of `drawing`, whose file hashes to `hash`, drawn once and kept with the page's images.
 * Drawings draw one at a time, and one whose callers all abort before its turn never draws. */
export function drawingPicture(hash: string, drawing: DrawableDrawing, options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  return images.read(
    pictureKey(hash, options),
    async (callers) => {
      const { blob, leftOut } = await drawings.run(() => picture(drawing, options), callers)
      leftOuts.set(blob, leftOut)
      return { blob, etag: null }
    },
    { signal }
  )
}

/** What the picture `blob` draws in place of what it leaves out. */
export function pictureLeftOut(blob: Blob | undefined): LeftOutCounts {
  return (blob && leftOuts.get(blob)) ?? NOTHING_LEFT_OUT
}

/** The drawing `item` shows, opened to draw, and the hash of its file. Throws `NotDrawn` for a
 * drawing that does not draw. */
async function drawableItem(item: DrawingMedia, target: DrawingTarget, signal?: AbortSignal): Promise<{ hash: string; drawing: DrawableDrawing }> {
  const file = await readDrawing(item, target, mediaRequest, signal)
  const drawing = openDrawing(file.text, file.bytes)
  if ("refused" in drawing) throw new NotDrawn(drawing.refused)
  return { hash: file.hash, drawing }
}

/** A PNG of the drawing `item` shows. Throws `NotDrawn` for a drawing that does not draw. */
export async function itemPicture(item: DrawingMedia, target: DrawingTarget, options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  const { hash, drawing } = await drawableItem(item, target, signal)
  const framed = options.camera && overBudget(drawing.scene, options.pixels, options.camera)
  if (framed) throw new NotDrawn(framed)
  return drawingPicture(hash, drawing, options, signal)
}

/** A PNG of the whole drawing `item` shows, to attach to a prompt, and what it shows as empty boxes:
 * in the drawing's own colours, never enlarged, at most `ATTACHED_SIDE` pixels on its longest side,
 * and drawn smaller while it holds over `bytes`. Throws `NotDrawn` for a drawing that does not draw. */
export async function attachedPicture(item: DrawingMedia, target: DrawingTarget, bytes: number): Promise<{ blob: Blob; omitted: readonly string[] }> {
  const { hash, drawing } = await drawableItem(item, target)
  return fittedPicture(hash, drawing, bytes)
}

/** A PNG of `drawing` to attach to a prompt, as `attachedPicture` draws one, and what it shows as
 * empty boxes. `hash` names what the drawing holds, as the hash of its file does. */
export async function fittedPicture(hash: string, drawing: DrawableDrawing, bytes: number, framing: Pick<PictureOptions, "camera" | "frame"> = {}): Promise<{ blob: Blob; omitted: readonly string[] }> {
  for (let side = ATTACHED_SIDE; ; side = Math.floor(side * ATTACHED_SHRINK)) {
    const blob = await drawingPicture(hash, drawing, { theme: "light", pixels: side * side, side, enlarge: 1, ...framing })
    if (blob.size <= bytes || side <= MIN_ATTACHED_SIDE) return { blob, omitted: omissions(pictureLeftOut(blob)) }
  }
}

/** A PNG of the elements `skeletons` describe, alone, as `drawingPicture` draws a drawing, kept under
 * `hash`: what a call the model is still writing would add. The package makes the elements, and the
 * drawing they make passes the gate a drawing file does. Throws `NotDrawn` when they do not draw. */
export async function draftPicture(hash: string, skeletons: readonly Skeleton[], options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  const { convertToExcalidrawElements } = await loadExcalidraw()
  const elements = await inPackage(() => convertToExcalidrawElements(skeletons as never, { regenerateIds: false }))
  return drawingPicture(hash, gatedDrawing(drawingFileOf(elements), options.pixels), options, signal)
}

/** A PNG of `slide` of the parsed drawing file `file`, kept under `slidePictureKey`: the frame alone,
 * clipped to its edge, checked against the limits with only what overlaps it, and with `step` in
 * `options`, only what shows by that step. Throws `NotDrawn` with why the slide does not draw. */
export async function slidePicture(file: Fields, slide: Slide, options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  const camera = slideCamera(slide)
  return drawingPicture(slideHash(file, slide, options.step), gatedDrawing(slideFile(file, slide, options.step), options.pixels, camera), { ...options, camera, frame: slide.id }, signal)
}

/** The object URL of the picture `key` names once the page holds it, kept while shown. */
export function usePicture(key: string | null): string | undefined {
  const subscribe = useCallback((listener: () => void) => (key === null ? NO_UNSUBSCRIBE : images.subscribe(key, listener)), [key])
  useLayoutEffect(() => (key === null ? undefined : images.hold(key)), [key])
  return useSyncExternalStore(subscribe, () => (key === null ? undefined : images.url(key)), () => undefined)
}
