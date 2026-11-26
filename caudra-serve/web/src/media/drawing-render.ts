import type { ExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { BinaryFiles } from "@excalidraw/excalidraw/types"
import { useCallback, useLayoutEffect, useSyncExternalStore } from "react"

import { readDrawing, type DrawingTarget } from "@/drawing/file"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { capped, openDrawing, overBudget, type OpenedDrawing } from "@/drawing/scene"
import { pictureScale } from "@/drawing/work"
import type { DrawingMedia } from "@/media/model"
import type { DrawingCamera } from "@/media/schema"
import { mediaRequest } from "./client"
import { DRAWING_FONT_FOLDERS } from "./drawing-fonts"
import { BUSY, EMPTY_DRAWING, NO_EXPORT, RESTORE_CUTS } from "./drawing-words"
import { images } from "./image-store"

declare const __DRAWING_ASSETS__: string

declare global {
  interface Window {
    /** Where the Excalidraw package reads its fonts from. */
    EXCALIDRAW_ASSET_PATH?: string | string[]
  }
}

/** The pixels a viewer's picture of a drawing holds at most, which drawing it within the limits a
 * drawing opens within keeps under 2 s. */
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
const NO_UNSUBSCRIBE = () => {}
const NO_OMISSIONS: readonly string[] = []

type Excalidraw = typeof import("@excalidraw/excalidraw")

/** How a drawing is pictured: in which theme, in at most how many pixels, with each side at most
 * `side` pixels, enlarged at most `enlarge` times, and framing only `camera`, an area of the scene,
 * when given rather than the whole drawing. */
export interface PictureOptions {
  theme: "light" | "dark"
  pixels: number
  side?: number
  enlarge?: number
  camera?: DrawingCamera
}

/** A drawing that opened to draw. */
export type DrawableDrawing = Extract<OpenedDrawing, { scene: unknown }>

/** Why a drawing that opened draws no picture after all, as a reason a sentence ends with. */
export class NotDrawn extends Error {}

/** A drawing with nothing to draw once the package restores it. */
export class EmptyDrawing extends Error {
  constructor() {
    super(EMPTY_DRAWING)
  }
}

let excalidraw: Promise<Excalidraw> | null = null
let queue: Promise<unknown> = Promise.resolve()
let waiting = 0
/** What each picture shows as empty boxes, kept as long as the page keeps the picture. */
const omissions = new WeakMap<Blob, readonly string[]>()

/** The Excalidraw package, loaded once, which reads its fonts from this page's assets. It forgets
 * every family whose files this page does not serve, Xiaolai among them, so it never asks for one
 * and draws such text in the system's fonts. */
function loadExcalidraw(): Promise<Excalidraw> {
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

/** A PNG of `scene` as the package restores it. Throws `NotDrawn` when restore would leave out an
 * element the file draws or the package fails, and `EmptyDrawing` when nothing is left to draw:
 * the export restores the scene again and deletes elements too small to see and texts with no text. */
async function picture({ scene: { elements, background, files } }: DrawableDrawing, { theme, pixels, side, enlarge, camera }: PictureOptions): Promise<Blob> {
  const { exportScene, getNonDeletedElements, isInvisiblySmallElement, restoreElements } = await loadExcalidraw()
  const kept = await inPackage(() => getNonDeletedElements(restoreElements(elements as readonly ExcalidrawElement[], null, { repairBindings: true })))
  const lost = lostElements(elements, kept)
  if (lost) throw new NotDrawn(lost)
  if (kept.every((element) => isInvisiblySmallElement(element) || (element.type === "text" && element.text === ""))) throw new EmptyDrawing()
  const scale = (width: number, height: number) => pictureScale(width, height, pixels, side, enlarge)
  return inPackage(() =>
    exportScene({
      type: "png",
      data: { elements: kept, appState: { viewBackgroundColor: background }, files: files as BinaryFiles },
      config: camera ? { theme, scale, padding: 0, x: camera.x, y: camera.y, width: camera.width, height: camera.height } : { theme, scale },
    })
  )
}

/** What `step` gives, or `NotDrawn` with why the package failed it, which drawing again would not change. */
async function inPackage<T>(step: () => T | Promise<T>): Promise<T> {
  try {
    return await step()
  } catch (error) {
    throw new NotDrawn(`${NO_EXPORT}: ${capped(error instanceof Error ? error.message : String(error))}`)
  }
}

/** Why restore leaving `kept` of `elements` loses some the file draws, naming a few, or null. */
function lostElements(elements: DrawableDrawing["scene"]["elements"], kept: readonly ExcalidrawElement[]): string | null {
  const drawn = elements.filter((element) => !element.isDeleted)
  const lost = drawn.length - kept.length
  if (lost <= 0) return null
  const keptIds = new Set(kept.map(({ id }) => id))
  const named = drawn.flatMap(({ id }) => (typeof id === "string" && !keptIds.has(id) ? [JSON.stringify(capped(id))] : [])).slice(0, MAX_NAMED_ELEMENTS)
  const rest = lost - named.length
  return `${RESTORE_CUTS} ${lost === 1 ? "1 element" : `${lost} elements`}${named.length > 0 ? `: ${named.join(", ")}` : ""}${named.length > 0 && rest > 0 ? `, and ${rest} more` : ""}`
}

/** `draw` once every drawing queued before it has drawn, so the page answers between them, or never
 * once `callers` aborts first. At most `MAX_WAITING` drawings wait at once. */
function inTurn(draw: () => Promise<Blob>, callers: AbortSignal): Promise<Blob> {
  if (waiting >= MAX_WAITING) return Promise.reject(new Error(BUSY))
  waiting++
  let counted = true
  const leave = () => {
    if (counted) waiting--
    counted = false
  }
  callers.addEventListener("abort", leave, { once: true })
  const drawn = queue.then(() => {
    leave()
    callers.removeEventListener("abort", leave)
    callers.throwIfAborted()
    return draw()
  })
  queue = drawn.catch(() => undefined)
  return drawn
}

/** The key the page keeps the picture of the drawing whose file hashes to `hash` under. */
export function pictureKey(hash: string, { theme, pixels, side = DRAWING_LIMITS.pictureSide, enlarge = DRAWING_LIMITS.pictureScale, camera }: PictureOptions): string {
  const frame = camera ? `:${camera.x},${camera.y},${camera.width},${camera.height}` : ""
  return `${KEY_PREFIX}${hash}:${theme}:${pixels}:${side}:${enlarge}${frame}`
}

/** A PNG of `drawing`, whose file hashes to `hash`, drawn once and kept with the page's images.
 * Drawings draw one at a time, and one whose callers all abort before its turn never draws. */
export function drawingPicture(hash: string, drawing: DrawableDrawing, options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  return images.read(
    pictureKey(hash, options),
    async (callers) => {
      const blob = await inTurn(() => picture(drawing, options), callers)
      omissions.set(blob, drawing.omitted)
      return { blob, etag: null }
    },
    { signal }
  )
}

/** What the picture `blob` shows as empty boxes. */
export function pictureOmissions(blob: Blob | undefined): readonly string[] {
  return (blob && omissions.get(blob)) ?? NO_OMISSIONS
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
  for (let side = ATTACHED_SIDE; ; side = Math.floor(side * ATTACHED_SHRINK)) {
    const blob = await drawingPicture(hash, drawing, { theme: "light", pixels: side * side, side, enlarge: 1 })
    if (blob.size <= bytes || side <= MIN_ATTACHED_SIDE) return { blob, omitted: drawing.omitted }
  }
}

/** The object URL of the picture `key` names once the page holds it, kept while shown. */
export function usePicture(key: string | null): string | undefined {
  const subscribe = useCallback((listener: () => void) => (key === null ? NO_UNSUBSCRIBE : images.subscribe(key, listener)), [key])
  useLayoutEffect(() => (key === null ? undefined : images.hold(key)), [key])
  return useSyncExternalStore(subscribe, () => (key === null ? undefined : images.url(key)), () => undefined)
}
