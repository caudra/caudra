import { mock } from "bun:test"

import { imageSize } from "@/drawing/image-size"

/** The folder the build names `__DRAWING_ASSETS__`, as the test page serves it. */
export const DRAWING_ASSETS = "/assets/excalidraw-test/"
/** The bytes of every picture the stand-in draws. */
export const STAND_IN_PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
/** A whole PNG of 2 by 1 pixels. */
export const PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVR4nGMwTpv5H4QBESsEY8JFerUAAAAASUVORK5CYII="
/** The same PNG with image data that does not inflate, which a browser may draw blank without failing. */
export const BROKEN_PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVQAAAAAAAAAAAAAAAAAAMJFerUAAAAASUVORK5CYII="
/** The margin the pinned export leaves around a whole drawing, in scene units. */
const EXPORT_PADDING = 10
const UNDECODED = "The source image could not be decoded."

type Element = { id: string; type?: string; text?: unknown; isDeleted?: boolean; x?: number; y?: number; width?: number; height?: number }
type Picture = { type: string; data: { elements: readonly Element[]; files: Record<string, unknown> }; config: Record<string, unknown> & { scale: (width: number, height: number) => number } }
type Family = { metadata: { local?: boolean }; fontFaces: { urls: (URL | string)[] }[] }
type Restore = { ids: string[]; options: unknown }

const served = (folder: string) => new URL(`${DRAWING_ASSETS}fonts/${folder}/${folder}-Regular.woff2`, location.origin)

/** What the stand-in was asked: the options of each picture it drew, in order, the ids and options
 * of each restore, and the font families it registers as the package registers its own, one each of
 * a family this page serves, a local one, one whose files this page lacks, and one from another
 * origin. While `exportError` is set, every export fails with it; while `unreadable` is set, restore
 * drops the element of that id as one it cannot read; while `pixelBytes` is set, each picture holds
 * that many bytes more for each pixel of its canvas, as a photo's would; while `area` is set, the
 * export sizes its canvas for that area of the scene; and while `paintErrors` is set, each export
 * fails to paint that many elements, as the patched package counts them. */
export const shownDrawings: {
  pictures: Picture[]
  restores: Restore[]
  fonts: Map<string, Family>
  exportError?: string
  unreadable?: string
  pixelBytes?: number
  area?: { width: number; height: number }
  paintErrors?: number
} = {
  pictures: [],
  restores: [],
  fonts: new Map([
    ["Virgil", { metadata: {}, fontFaces: [{ urls: [served("Virgil")] }] }],
    ["Helvetica", { metadata: { local: true }, fontFaces: [{ urls: ["local:Helvetica"] }] }],
    ["Xiaolai", { metadata: {}, fontFaces: [{ urls: [served("Xiaolai")] }] }],
    ["Nunito", { metadata: {}, fontFaces: [{ urls: [new URL("https://esm.sh/fonts/Nunito/Nunito-Regular.woff2")] }] }],
  ]),
}

/** Forgets what the stand-in was asked, and clears every setting. */
export function resetShownDrawings(): void {
  shownDrawings.pictures.length = 0
  shownDrawings.restores.length = 0
  for (const setting of ["exportError", "unreadable", "pixelBytes", "area", "paintErrors"] as const) delete shownDrawings[setting]
}

Object.assign(globalThis, {
  __DRAWING_ASSETS__: DRAWING_ASSETS,
  /** Decodes an image as a browser does, to the size its structure declares, and refuses what is no
   * image of a type a picture draws. */
  createImageBitmap: async (blob: Blob) => {
    const size = imageSize(`data:${blob.type};base64,${Buffer.from(await blob.arrayBuffer()).toString("base64")}`)
    if (size === null) throw new Error(UNDECODED)
    return { width: size.width, height: size.height, close: () => {} }
  },
})

/** The pixels of the canvas `picture` draws on, with its margins: the area of the scene its options
 * frame, else the area set to stand in for the scene's, else the one its elements' boxes cover. */
function canvasPixels({ data: { elements }, config }: Picture): number {
  const padding = typeof config.padding === "number" ? config.padding : EXPORT_PADDING
  const side = (framed: unknown, set: number | undefined, start: "x" | "y", size: "width" | "height") => {
    if (typeof framed === "number") return framed + 2 * padding
    const covered = elements.length === 0 ? 0 : Math.max(...elements.map((element) => (element[start] ?? 0) + (element[size] ?? 0))) - Math.min(...elements.map((element) => element[start] ?? 0))
    return (set ?? covered) + 2 * padding
  }
  const width = side(config.width, shownDrawings.area?.width, "x", "width")
  const height = side(config.height, shownDrawings.area?.height, "y", "height")
  const scale = config.scale(width, height)
  return Math.max(1, Math.round(width * scale)) * Math.max(1, Math.round(height * scale))
}

/** Whether the stand-in's restore deletes `element` as the pinned one does with
 * `deleteInvisibleElements`: a text with no text, or a shape of exactly no size. */
function invisible(element: Element): boolean {
  return (element.type === "text" && !element.text) || (element.width === 0 && element.height === 0)
}

/** Stands in for Excalidraw, whose canvas export the test DOM cannot run: restoring deletes what it
 * cannot see when asked, and a picture is recorded and starts with the same bytes. */
void mock.module("@excalidraw/excalidraw", () => ({
  Fonts: { registered: shownDrawings.fonts },
  restoreElements: (elements: readonly Element[], _local: unknown, options?: { deleteInvisibleElements?: boolean }) => {
    shownDrawings.restores.push({ ids: elements.map(({ id }) => id), options })
    return elements
      .filter(({ id }) => id !== shownDrawings.unreadable)
      .map((element) => (options?.deleteInvisibleElements && invisible(element) ? { ...element, isDeleted: true } : element))
  },
  exportScene: async (picture: Picture) => {
    if (shownDrawings.exportError) throw new Error(shownDrawings.exportError)
    const pixels = canvasPixels(picture)
    shownDrawings.pictures.push(picture)
    globalThis.__excalidrawPaintErrors = (globalThis.__excalidrawPaintErrors ?? 0) + (shownDrawings.paintErrors ?? 0)
    return new Blob([STAND_IN_PNG, ...(shownDrawings.pixelBytes === undefined ? [] : [new Uint8Array(pixels * shownDrawings.pixelBytes)])], { type: "image/png" })
  },
}))
