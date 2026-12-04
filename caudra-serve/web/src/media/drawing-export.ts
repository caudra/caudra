import type { ExcalidrawElement, ExcalidrawFrameLikeElement, NonDeleted, NonDeletedExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { BinaryFiles } from "@excalidraw/excalidraw/types"

import { byteLength } from "@/composer/draft"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { isFields, kindOf, textOf, type Fields } from "@/drawing/restore"
import { capped, omissions, openDrawing, overBudget, readOnlyReasons, type DrawnImage, type ImageFile, type LeftOutCounts, type OpenedDrawing } from "@/drawing/scene"
import { slideFile, stepShownFrom, type Slide } from "@/drawing/slides"
import { pictureScale } from "@/drawing/work"
import type { DrawingCamera } from "@/media/schema"
import { cutFrameNames, shownArea } from "./drawing-area"
import { DRAWING_FONT_FOLDERS } from "./drawing-fonts"
import { undecodedImages } from "./drawing-images"
import { EMPTY_DRAWING, NO_EXPORT, NO_FRAME, PAINT_FAILED, RESTORE_CUTS, UNPRICED_SCALE } from "./drawing-words"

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
/** The elements a reason names before it counts the rest. */
const MAX_NAMED_ELEMENTS = 5
const TEXT = "text"
const FRAMES: ReadonlySet<string> = new Set(["frame", "magicframe"])

export type Excalidraw = typeof import("@excalidraw/excalidraw")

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
  /** How many steps of the slide `frame` names the picture shows, every one when undefined. */
  step?: number
}

/** A drawing that opened to draw. */
export type DrawableDrawing = Extract<OpenedDrawing, { scene: unknown }>

/** What the package's export takes besides the type: the elements and files, and how to frame them. */
interface ExportArgs {
  data: { elements: readonly NonDeletedExcalidrawElement[]; appState: { viewBackgroundColor: string }; files: BinaryFiles }
  config: {
    theme: "light" | "dark"
    scale: (width: number, height: number) => number
    padding: number
    x: number
    y: number
    width: number
    height: number
    exportingFrame: NonDeleted<ExcalidrawFrameLikeElement> | null
    environment: { createImage: () => HTMLImageElement }
  }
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

/** What `draw` makes of `drawing` with the package's export, and what it draws in place of what it
 * leaves out: what `openDrawing` found, the images this browser does not decode whole or the package
 * fails to load, and the frames whose names the export cuts short. The elements reach the package as
 * the file holds them, deleted ones left out, and are restored here with the options the export
 * restores them with, so both keep the same elements.
 * The export frames `camera`, or else the area that holds what the pinned editor shows of the
 * drawing. Throws `NotDrawn` when restore would leave out an element the file draws, the export would
 * draw at a larger scale than the estimate priced, or the package fails or fails to draw an element,
 * and `EmptyDrawing` when nothing is left to draw. */
export async function exported<T>(drawing: DrawableDrawing, { theme, pixels, side, enlarge, camera, frame }: PictureOptions, draw: (excalidraw: Excalidraw, args: ExportArgs) => Promise<T>): Promise<{ result: T; leftOut: LeftOutCounts }> {
  const { elements, background, files, images, area } = drawing.scene
  const excalidraw = await loadExcalidraw()
  const { restoreElements, Fonts } = excalidraw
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
  const result = await inPackage(() =>
    draw(excalidraw, {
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
  return { result, leftOut }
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
export async function inPackage<T>(step: () => T | Promise<T>): Promise<T> {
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

/** A slide drawn as an SVG, and what it draws in place of what it leaves out. */
export interface DrawnSlide {
  svg: SVGSVGElement
  leftOut: string[]
}

/** Draws `slide` of the parsed drawing file `file` at a step as Present shows it, as an SVG at the
 * frame's own size with its fonts inlined. The slide opens and is checked against the limits once,
 * whole, as `slidePicture` checks it, whatever steps it then draws. Throws `NotDrawn` with why the
 * slide does not draw. */
export function slideSteps(file: Fields, slide: Slide): (step: number, theme: PictureOptions["theme"]) => Promise<DrawnSlide> {
  const camera = slideCamera(slide)
  const drawing = gatedDrawing(slideFile(file, slide), VIEW_PIXELS, camera)
  const shownFrom = stepShownFrom(Array.isArray(file.elements) ? file.elements.filter(isFields) : [])
  return async (step, theme) => {
    const { result, leftOut } = await exported(atStep(drawing, (element) => shownFrom(element) <= step), { theme, pixels: VIEW_PIXELS, camera, frame: slide.id }, (excalidraw, { data, config }) =>
      excalidraw.exportScene({ type: "svg", data, config: { ...config, scale: 1 } })
    )
    return { svg: result, leftOut: omissions(leftOut) }
  }
}

/** `drawing` with only the elements `shown` keeps, and the images those show. */
function atStep(drawing: DrawableDrawing, shown: (element: Fields) => boolean): DrawableDrawing {
  const elements = drawing.scene.elements.filter(shown)
  if (elements.length === drawing.scene.elements.length) return drawing
  const images = new Map<string, DrawnImage>()
  for (const { fileId } of elements) {
    if (typeof fileId !== "string") continue
    const image = drawing.scene.images.get(fileId)
    if (image) images.set(fileId, { ...image, elements: (images.get(fileId)?.elements ?? 0) + 1 })
  }
  return { ...drawing, scene: { ...drawing.scene, elements, images } }
}
