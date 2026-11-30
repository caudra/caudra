import type { ExcalidrawElement, ExcalidrawFrameLikeElement, NonDeleted, NonDeletedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { BinaryFiles } from "@excalidraw/excalidraw/types"
import { useCallback, useLayoutEffect, useSyncExternalStore } from "react"

import { readDrawing, type DrawingTarget } from "@/drawing/file"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { kindOf, textOf, type Fields } from "@/drawing/restore"
import { byteLength } from "@/composer/draft"
import { capped, drawingFileOf, omissions, openDrawing, overBudget, readOnlyReasons, type ImageFile, type LeftOutCounts, type OpenedDrawing } from "@/drawing/scene"
import { pictureScale } from "@/drawing/work"
import type { Skeleton } from "@/sheet/draft"
import { slideFile, type Slide } from "@/drawing/slides"
import { turns } from "#web/lib/turns"
import type { DrawingMedia } from "@/media/model"
import type { DrawingCamera } from "@/media/schema"
import { mediaRequest } from "./client"
import { cutFrameNames, shownArea } from "./drawing-area"
import { DRAWING_FONT_FOLDERS } from "./drawing-fonts"
import { undecodedImages } from "./drawing-images"
import { BUSY, EMPTY_DRAWING, IMAGE_TOO_HEAVY, IMAGE_UNREADABLE, NO_EXPORT, NO_FRAME, PAINT_FAILED, RESTORE_CUTS, UNPRICED_SCALE } from "./drawing-words"
import { images } from "./image-store"

declare const __DRAWING_ASSETS__: string

declare global {
  interface Window {
    /** Where the Excalidraw package reads its fonts from. */
    EXCALIDRAW_ASSET_PATH?: string | string[]
  }
  /** How many elements the package's renderer failed to paint, which its patch counts. */
  var __excalidrawPaintErrors: number | undefined
}

/** The pixels a viewer's picture of a drawing holds at most, the `pixels` the limits are measured at. */
export const VIEW_PIXELS = DRAWING_LIMITS.pixels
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
/** The elements a reason names before it counts the rest. */
const MAX_NAMED_ELEMENTS = 5
const KEY_PREFIX = "drawing:"
const TEXT = "text"
const FRAMES: ReadonlySet<string> = new Set(["frame", "magicframe"])
const NO_UNSUBSCRIBE = () => {}
const NOTHING_LEFT_OUT: LeftOutCounts = new Map()

type Excalidraw = typeof import("@excalidraw/excalidraw")

/** How a drawing is pictured: in which theme, in at most how many pixels, with each side at most
 * `side` pixels, enlarged at most `enlarge` times, and framing only `camera`, an area of the scene,
 * when given rather than the whole drawing. With `frame`, the id of a frame, it draws that frame as
 * a slide: clipped to the frame, with neither its name nor its outline. */
export interface PictureOptions {
  theme: "light" | "dark"
  pixels: number
  side?: number
  enlarge?: number
  camera?: DrawingCamera
  frame?: string
}

/** A drawing that opened to draw. */
export type DrawableDrawing = Extract<OpenedDrawing, { scene: unknown }>

/** A picture of a drawing, and what it draws in place of what it leaves out. */
interface Picture {
  blob: Blob
  leftOut: LeftOutCounts
}

/** Why a drawing that opened draws no picture after all, as a reason a sentence ends with. */
export class NotDrawn extends Error {}

/** A drawing with nothing to draw once the package restores it. */
export class EmptyDrawing extends Error {
  constructor() {
    super(EMPTY_DRAWING)
  }
}

let excalidraw: Promise<Excalidraw> | null = null
const drawings = turns(MAX_WAITING, BUSY)
/** What each picture draws in place of what it leaves out, kept as long as the page keeps the picture. */
const leftOuts = new WeakMap<Blob, LeftOutCounts>()

/** The Excalidraw package, loaded once, which reads its fonts from this page's assets. It forgets
 * every family whose files this page does not serve, Xiaolai among them, so it never asks for one
 * and draws such text in the system's fonts. */
export function loadExcalidraw(): Promise<Excalidraw> {
  excalidraw ??= (async () => {
    window.EXCALIDRAW_ASSET_PATH = __DRAWING_ASSETS__
    const module = await import("@excalidraw/excalidraw")
    const { registered } = module.Fonts
    for (const [family, { metadata, fontFaces }] of registered)
      if (!metadata.local && fontFaces.some(({ urls }) => [...urls].some((url) => !servedHere(url)))) registered.delete(family)
    return module
  })().catch((error: unknown) => {
    excalidraw = null
    throw error
  })
  return excalidraw
}

function servedHere(url: URL | string): boolean {
  return (
    url instanceof URL &&
    url.origin === location.origin &&
    DRAWING_FONT_FOLDERS.some((folder) => url.pathname.startsWith(`${__DRAWING_ASSETS__}fonts/${folder}/`))
  )
}

/** A PNG of `drawing` as the package's export draws it, and what it draws in place of what it leaves
 * out: what `openDrawing` found, the images this browser does not decode whole or the package fails
 * to load, and the frames whose names the export cuts short. The elements reach the package as the
 * file holds them, deleted ones left out, and are restored here with the options the export
 * restores them with, so both keep the same elements.
 * The picture frames `camera`, or else the area that holds what the pinned editor shows of the
 * drawing. Throws `NotDrawn` when restore would leave out an element the file draws, the export would
 * draw at a larger scale than the estimate priced, or the package fails or fails to draw an element,
 * and `EmptyDrawing` when nothing is left to draw. */
async function picture(drawing: DrawableDrawing, { theme, pixels, side, enlarge, camera, frame }: PictureOptions): Promise<Picture> {
  const { elements, background, files, images, area } = drawing.scene
  const excalidraw = await loadExcalidraw()
  const { exportScene, restoreElements, Fonts } = excalidraw
  const restored = await inPackage(() => restoreElements(elements as unknown as readonly ExcalidrawElement[], null, { deleteInvisibleElements: true }))
  const lost = lostElements(elements, restored)
  if (lost) throw new NotDrawn(lost)
  const kept = restored.filter((element) => !element.isDeleted)
  if (kept.length === 0) throw new EmptyDrawing()
  const exportingFrame = frame === undefined ? null : (kept.find(({ id, type }) => id === frame && FRAMES.has(type)) as NonDeleted<ExcalidrawFrameLikeElement> | undefined)
  if (exportingFrame === undefined) throw new NotDrawn(NO_FRAME)
  await inPackage(() => Fonts.loadElementsFonts(kept))
  const framed = camera ?? (await inPackage(() => shownArea(kept, excalidraw)))
  const cutNames = await inPackage(() => cutFrameNames(kept, excalidraw))
  const undecoded = await undecodedImages(drawing.scene)
  const shown: Record<string, ImageFile> = Object.create(null)
  for (const id of images.keys()) if (!undecoded.has(id)) shown[id] = files[id]
  const priced = camera ? pictureScale(camera.width, camera.height, pixels) : pictureScale(area.width, area.height, DRAWING_LIMITS.pixels)
  const scale = (width: number, height: number) => {
    const drawn = pictureScale(width, height, pixels, side, enlarge)
    if (!(drawn <= priced * DRAWING_LIMITS.scaleSlack)) throw new NotDrawn(UNPRICED_SCALE)
    return drawn
  }
  const unloaded = new Set<string>()
  const failures = paintFailures()
  const blob = await inPackage(() =>
    exportScene({
      type: "png",
      data: { elements: elements as unknown as readonly NonDeletedExcalidrawElement[], appState: { viewBackgroundColor: background }, files: shown as unknown as BinaryFiles },
      config: {
        theme,
        scale,
        padding: 0,
        x: framed.x,
        y: framed.y,
        width: framed.width,
        height: framed.height,
        exportingFrame,
        environment: { createImage: () => watchedImage(unloaded) },
      },
    })
  )
  if (paintFailures() !== failures) throw new NotDrawn(PAINT_FAILED)
  let unread = 0
  for (const [id, { elements: showing }] of images) if (undecoded.has(id) || unloaded.has(files[id].dataURL)) unread += showing
  const leftOut = new Map(drawing.leftOut)
  if (unread > 0) leftOut.set("unread", (leftOut.get("unread") ?? 0) + unread)
  if (cutNames > 0) leftOut.set("frameNames", cutNames)
  return { blob, leftOut }
}

/** An image for the package to load a file into, which adds the URL the package gives it to
 * `unloaded` when the load fails. The package then draws an empty box in its place. */
function watchedImage(unloaded: Set<string>): HTMLImageElement {
  const image = new Image()
  image.addEventListener("error", () => unloaded.add(image.getAttribute("src") ?? ""))
  return image
}

/** How many elements the package failed to paint since the page loaded, as the patch of its
 * renderer counts them: it logs each such error and draws on without the element. */
function paintFailures(): number {
  return globalThis.__excalidrawPaintErrors ?? 0
}

/** What `step` gives, or `NotDrawn` with why the package failed it, which drawing again would not change. */
async function inPackage<T>(step: () => T | Promise<T>): Promise<T> {
  try {
    return await step()
  } catch (error) {
    if (error instanceof NotDrawn) throw error
    throw new NotDrawn(`${NO_EXPORT}: ${capped(error instanceof Error ? error.message : String(error))}`)
  }
}

/** Why restoring `elements` as `restored` loses some the file draws, naming a few, or null. Restore
 * drops an element it cannot read, renames one whose id an earlier one holds, and deletes texts
 * with no text and elements too small to see. Of those it deletes, only a text with text is lost:
 * the rest draw nothing. */
function lostElements(elements: readonly Fields[], restored: readonly ExcalidrawElement[]): string | null {
  const dropped = elements.length - restored.length
  const ids = new Set<unknown>(restored.map(({ id }) => id))
  const lost =
    dropped > 0
      ? elements.filter(({ id }) => typeof id === "string" && id !== "" && !ids.has(id))
      : elements.filter((element, index) => restored[index].isDeleted && kindOf(element) === TEXT && textOf(element) !== "")
  const count = dropped > 0 ? dropped : lost.length
  if (count === 0) return null
  const named = lost.flatMap(({ id }) => (typeof id === "string" ? [JSON.stringify(capped(id))] : [])).slice(0, MAX_NAMED_ELEMENTS)
  const rest = count - named.length
  return `${RESTORE_CUTS} ${count === 1 ? "1 element" : `${count} elements`}${named.length > 0 ? `: ${named.join(", ")}` : ""}${named.length > 0 && rest > 0 ? `, and ${rest} more` : ""}`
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
export function pictureKey(hash: string, { theme, pixels, side = DRAWING_LIMITS.pictureSide, enlarge = DRAWING_LIMITS.pictureScale, camera, frame }: PictureOptions): string {
  const area = camera ? `:${camera.x},${camera.y},${camera.width},${camera.height}` : ""
  return `${KEY_PREFIX}${hash}:${theme}:${pixels}:${side}:${enlarge}${area}${frame === undefined ? "" : `#${JSON.stringify(frame)}`}`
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

/** The drawing file `text` opened to draw in `pixels`, past the gate a viewer checks a drawing
 * against. Throws `NotDrawn` with the reason it does not draw. */
export function gatedDrawing(text: string, pixels: number, camera?: DrawingCamera): DrawableDrawing {
  const drawing = openDrawing(text, byteLength(text))
  if ("refused" in drawing) throw new NotDrawn(drawing.refused)
  const reason = readOnlyReasons(drawing)[0] ?? overBudget(drawing.scene, pixels, camera)
  if (reason) throw new NotDrawn(reason)
  return drawing
}

/** The area `slide`'s frame covers, for a picture to frame. */
export function slideCamera({ box }: Slide): DrawingCamera {
  return { x: box.left, y: box.top, width: box.width, height: box.height }
}

/** A PNG of `slide` of the parsed drawing file `file`, whose text hashes to `hash`: the frame alone,
 * clipped to its edge, checked against the limits with only what overlaps it. Throws `NotDrawn`
 * with why the slide does not draw. */
export async function slidePicture(hash: string, file: Fields, slide: Slide, options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  const camera = slideCamera(slide)
  return drawingPicture(hash, gatedDrawing(slideFile(file, slide), options.pixels, camera), { ...options, camera, frame: slide.id }, signal)
}

/** The object URL of the picture `key` names once the page holds it, kept while shown. */
export function usePicture(key: string | null): string | undefined {
  const subscribe = useCallback((listener: () => void) => (key === null ? NO_UNSUBSCRIBE : images.subscribe(key, listener)), [key])
  useLayoutEffect(() => (key === null ? undefined : images.hold(key)), [key])
  return useSyncExternalStore(subscribe, () => (key === null ? undefined : images.url(key)), () => undefined)
}
