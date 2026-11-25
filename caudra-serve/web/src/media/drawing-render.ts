import type { ExcalidrawElement } from "@excalidraw/excalidraw/element/types"
import type { BinaryFiles } from "@excalidraw/excalidraw/types"
import { useCallback, useLayoutEffect, useSyncExternalStore } from "react"

import { readDrawing, type DrawingTarget } from "@/drawing/file"
import { emptyScene, openDrawing, type DrawingScene } from "@/drawing/scene"
import type { DrawingMedia } from "@/media/model"
import type { DrawingCamera } from "@/media/schema"
import { mediaRequest } from "./client"
import { DRAWING_FONT_FOLDERS } from "./drawing-fonts"
import { EMPTY_DRAWING, notDrawn } from "./drawing-words"
import { images } from "./image-store"

declare const __DRAWING_ASSETS__: string

declare global {
  interface Window {
    /** Where the Excalidraw package reads its fonts from. */
    EXCALIDRAW_ASSET_PATH?: string | string[]
  }
}

/** The pixels a viewer's picture of a drawing holds at most: a large drawing stays sharp zoomed
 * in, and draws in about a second. */
export const VIEW_PIXELS = 4_000_000
/** The pixels a card's picture of a drawing holds at most. */
export const CARD_PIXELS = 500_000
/** The most a picture enlarges a drawing, so a small one stays sharp on a dense screen. */
const MAX_SCALE = 2
const KEY_PREFIX = "drawing:"
const NO_UNSUBSCRIBE = () => {}

type Excalidraw = typeof import("@excalidraw/excalidraw")

/** How a drawing is pictured: in which theme, in at most how many pixels, and framing only
 * `camera`, an area of the scene, when given rather than the whole drawing. */
export interface PictureOptions {
  theme: "light" | "dark"
  pixels: number
  camera?: DrawingCamera
}

let excalidraw: Promise<Excalidraw> | null = null
let queue: Promise<unknown> = Promise.resolve()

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

async function picture({ elements, background, files }: DrawingScene, { theme, pixels, camera }: PictureOptions): Promise<Blob> {
  const { exportScene, getNonDeletedElements, restoreElements } = await loadExcalidraw()
  const shown = getNonDeletedElements(restoreElements(elements as readonly ExcalidrawElement[], null, { repairBindings: true }))
  const scale = (width: number, height: number) => Math.min(MAX_SCALE, Math.sqrt(pixels / (width * height)))
  return exportScene({
    type: "png",
    data: { elements: shown, appState: { viewBackgroundColor: background }, files: files as BinaryFiles },
    config: camera ? { theme, scale, padding: 0, x: camera.x, y: camera.y, width: camera.width, height: camera.height } : { theme, scale },
  })
}

/** The key the page keeps the picture of the drawing whose file hashes to `hash` under. */
export function pictureKey(hash: string, { theme, pixels, camera }: PictureOptions): string {
  const frame = camera ? `:${camera.x},${camera.y},${camera.width},${camera.height}` : ""
  return `${KEY_PREFIX}${hash}:${theme}:${pixels}${frame}`
}

/** A PNG of `scene`, the drawing whose file hashes to `hash`, drawn once and kept with the page's
 * images. Drawings draw one at a time, so the page answers between them. */
export function drawingPicture(hash: string, scene: DrawingScene, options: PictureOptions): Promise<Blob> {
  return images.read(pictureKey(hash, options), () => {
    const drawn = queue.then(() => picture(scene, options))
    queue = drawn.catch(() => undefined)
    return drawn.then((blob) => ({ blob, etag: null }))
  })
}

/** A PNG of the drawing `item` shows. Throws why, for a drawing that does not draw. */
export async function itemPicture(item: DrawingMedia, target: DrawingTarget, options: PictureOptions, signal?: AbortSignal): Promise<Blob> {
  const file = await readDrawing(item, target, mediaRequest, signal)
  const opened = openDrawing(file.text, file.bytes)
  if ("refused" in opened) throw new Error(notDrawn(opened.refused))
  if (emptyScene(opened.scene)) throw new Error(EMPTY_DRAWING)
  return drawingPicture(file.hash, opened.scene, options)
}

/** The object URL of the picture `key` names once the page holds it, kept while shown. */
export function usePicture(key: string | null): string | undefined {
  const subscribe = useCallback((listener: () => void) => (key === null ? NO_UNSUBSCRIBE : images.subscribe(key, listener)), [key])
  useLayoutEffect(() => (key === null ? undefined : images.hold(key)), [key])
  return useSyncExternalStore(subscribe, () => (key === null ? undefined : images.url(key)), () => undefined)
}
