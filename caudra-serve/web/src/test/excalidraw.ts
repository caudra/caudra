import { mock } from "bun:test"
import { createElement, useLayoutEffect, useRef, type ReactNode } from "react"

import { imageSize } from "@/drawing/image-size"

/** The folder the build names `__DRAWING_ASSETS__`, as the test page serves it. */
export const DRAWING_ASSETS = "/assets/excalidraw-test/"
/** The bytes of every picture the stand-in draws. */
export const STAND_IN_PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47])
/** A whole PNG of 2 by 1 pixels. */
export const PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVR4nGMwTpv5H4QBESsEY8JFerUAAAAASUVORK5CYII="
/** The same PNG with image data that does not inflate, which a browser may draw blank without failing. */
export const BROKEN_PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVQAAAAAAAAAAAAAAAAAAMJFerUAAAAASUVORK5CYII="
/** A whole PNG of 1 by 2 pixels. */
export const TALL_PNG_URL = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAACCAYAAACZgbYnAAAAD0lEQVR4nGMQUDD4zwAiAArjAr/+Xrd2AAAAAElFTkSuQmCC"
/** How wide the stand-in measures each character of a text's longest line, and how tall it
 * measures each line in font sizes when the text sets no line height. */
export const GLYPH_WIDTH = 8
const LINE_HEIGHT = 1.25
/** The local font family the package names frames in, which needs no loading. */
const HELVETICA = 2
const UNDECODED = "The source image could not be decoded."
const UNLOADED_FONTS = "The text was measured before its fonts loaded."
/** The texts whose fonts the stand-in loaded. */
const loadedTexts = new Set<unknown>()
/** The fields the pinned restore gives an element that sets none of them. */
const DEFAULT_FIELDS = { x: 0, y: 0, angle: 0, strokeWidth: 2, roughness: 1, backgroundColor: "transparent", fillStyle: "solid" }
const TEXT = "text"
/** The side of a shape a skeleton makes without a size, as the pinned version makes it. */
const SHAPE_SIDE = 100
/** The start of the id the stand-in gives an element whose skeleton names none. */
const MADE_ID = "made-"

type Element = { id: string; type?: string; text?: unknown; isDeleted?: boolean; x?: number; y?: number; width?: number; height?: number; angle?: number; fileId?: string; version?: number; versionNonce?: number }
type Text = { type?: string; text: string; fontFamily: number; fontSize: number; lineHeight?: number }
type Skeleton = Record<string, unknown> & { type?: string; id?: string }
type Picture = {
  type: string
  data: { elements: readonly Element[]; files: Record<string, { id: string; mimeType: string; dataURL: string }> }
  config: Record<string, unknown> & {
    width: number
    height: number
    scale: (width: number, height: number) => number
    environment?: { createImage?: () => HTMLImageElement }
  }
}
type Family = { metadata: { local?: boolean }; fontFaces: { urls: (URL | string)[] }[] }
type Restore = { ids: string[]; options: unknown }
/** The props the editor draws Excalidraw with, which a test drives the stand-in editor through. */
export type EditorProps = Record<string, unknown> & {
  initialData: { elements: readonly Element[]; appState: Record<string, unknown>; files: Record<string, unknown>; scrollToContent?: boolean }
  onChange: (elements: readonly Element[], appState: Record<string, unknown>, files: Record<string, unknown>) => void
  onMount?: (payload: { container: HTMLDivElement | null }) => void
  children?: ReactNode
}

const served = (folder: string) => new URL(`${DRAWING_ASSETS}fonts/${folder}/${folder}-Regular.woff2`, location.origin)

/** What the stand-in was asked: the options of each picture it drew, in order, the ids and options
 * of each restore, and the font families it registers as the package registers its own, one each of
 * a family this page serves, a local one, one whose files this page lacks, and one from another
 * origin. While `exportError` is set, every export fails with it; while `unreadable` is set, restore
 * drops the element of that id as one it cannot read; while `deletes` is set, restore deletes the
 * element of that id, as the pinned one deletes one too small to see; while `pixelBytes` is set,
 * each picture holds that many bytes more for each pixel of its canvas, as a photo's would; while
 * `area` is set, every element's bounds are that area of the scene; while `paintErrors` is set, each
 * export fails to paint that many elements, as the patched package counts them; and while
 * `unloadable` is set, the export fails to load the image file of that id, as a browser may fail one
 * that decoded before. */
export const shownDrawings: {
  pictures: Picture[]
  restores: Restore[]
  fonts: Map<string, Family>
  exportError?: string
  unreadable?: string
  deletes?: string
  pixelBytes?: number
  area?: { width: number; height: number }
  paintErrors?: number
  unloadable?: string
  editor?: EditorProps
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
  for (const setting of ["exportError", "unreadable", "deletes", "pixelBytes", "area", "paintErrors", "unloadable", "editor"] as const) delete shownDrawings[setting]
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

/** The pixels of the canvas `picture` draws on: the area of the scene its options frame. */
function canvasPixels({ config: { width, height, scale } }: Picture): number {
  const drawn = scale(width, height)
  return Math.max(1, Math.round(width * drawn)) * Math.max(1, Math.round(height * drawn))
}

/** The bounds of `elements`' boxes, or the area set to stand in for every element's. */
function commonBounds(elements: readonly Element[]): [number, number, number, number] {
  if (shownDrawings.area) return [0, 0, shownDrawings.area.width, shownDrawings.area.height]
  const xs = elements.flatMap(({ x = 0, width = 0 }) => [x, x + width])
  const ys = elements.flatMap(({ y = 0, height = 0 }) => [y, y + height])
  return [Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)]
}

/** Whether the stand-in's restore deletes `element` as the pinned one does with
 * `deleteInvisibleElements`: a text with no text, or a shape of exactly no size. */
function invisible(element: Element): boolean {
  return (element.type === "text" && !element.text) || (element.width === 0 && element.height === 0)
}

/** Loads each image file `picture`'s image elements name into an image from its environment, as the
 * package's export does, which fails for the file set as `unloadable`. */
function loadImages({ data, config }: Picture): void {
  const ids = new Set(data.elements.flatMap(({ type, fileId }) => (type === "image" && fileId !== undefined && data.files[fileId] ? [fileId] : [])))
  for (const id of ids) {
    const image = config.environment?.createImage?.() ?? new Image()
    image.src = data.files[id].dataURL
    if (id === shownDrawings.unloadable) image.dispatchEvent(new Event("error"))
  }
}

/** Whether the pinned reconcile keeps `local` over `remote`: the newer version, and on a tie the
 * lower nonce, or the local one with the same nonce. */
function keepsLocal(local: Element, remote: Element): boolean {
  const [mine, theirs] = [local.version ?? 0, remote.version ?? 0]
  return mine > theirs || (mine === theirs && (local.versionNonce ?? 0) <= (remote.versionNonce ?? 0))
}

/** A main menu entry the stand-in draws by its name. */
function menuItem(name: string) {
  return () => createElement("span", { "data-menu-item": name })
}

/** The fields of an editor's state the stand-in writes to a file, as the pinned version does. */
const FILED_STATE = ["viewBackgroundColor", "gridSize", "gridStep", "gridModeEnabled", "lockedMultiSelections"]

/** Stands in for Excalidraw, whose canvas export the test DOM cannot run: restoring gives an element
 * the pinned defaults of the fields it lacks, placing it at the origin, unturned, and deletes what it
 * cannot see when asked; a skeleton of a shape makes the shape, `SHAPE_SIDE` square unless it sets a
 * size; a text measures `GLYPH_WIDTH` for each character of its longest line, and
 * its lines at its font size and line height; it must have loaded its fonts first, which load at once, unless it is in the local Helvetica; and a picture loads its images,
 * is recorded, and starts with the same bytes. The editor records the props it draws with, which
 * `shownDrawings.editor` holds, draws its children, and as it mounts focuses its container when
 * `autoFocus` is set, then hands the container to `onMount`, as the pinned version does; an element made anew is one version on;
 * reconcile keeps each remote element in its order, or the local one the pinned version rule keeps,
 * then the local elements the remote lacks; and a file is the elements and the filed state as JSON. */
void mock.module("@excalidraw/excalidraw", () => ({
  Fonts: {
    registered: shownDrawings.fonts,
    loadElementsFonts: async (elements: readonly Element[]) => {
      for (const { text } of elements) loadedTexts.add(text)
      return []
    },
  },
  FONT_FAMILY: { Helvetica: HELVETICA },
  getCommonBounds: commonBounds,
  convertToExcalidrawElements: (skeletons: readonly (Text | Skeleton)[]) =>
    skeletons.map((skeleton, index) => {
      if (skeleton.type !== TEXT) return { ...DEFAULT_FIELDS, width: SHAPE_SIDE, height: SHAPE_SIDE, version: 1, versionNonce: index, isDeleted: false, ...skeleton, id: (skeleton as Skeleton).id ?? `${MADE_ID}${index}` }
      const text = skeleton as Text
      if (text.fontFamily !== HELVETICA && !loadedTexts.has(text.text)) throw new Error(UNLOADED_FONTS)
      const lines = text.text.split("\n")
      return { ...text, width: Math.max(...lines.map((line) => line.length)) * GLYPH_WIDTH, height: lines.length * text.fontSize * (text.lineHeight ?? LINE_HEIGHT) }
    }),
  restoreElements: (elements: readonly Element[], _local: unknown, options?: { deleteInvisibleElements?: boolean }) => {
    shownDrawings.restores.push({ ids: elements.map(({ id }) => id), options })
    return elements
      .filter(({ id }) => id !== shownDrawings.unreadable)
      .map((element) => ({ ...DEFAULT_FIELDS, ...element, ...(options?.deleteInvisibleElements && (invisible(element) || element.id === shownDrawings.deletes) ? { isDeleted: true } : {}) }))
  },
  Excalidraw: (props: EditorProps) => {
    shownDrawings.editor = props
    const container = useRef<HTMLDivElement>(null)
    useLayoutEffect(() => {
      if (props.autoFocus) container.current?.focus()
      props.onMount?.({ container: container.current })
    }, [])
    return createElement("div", { "data-testid": "excalidraw", tabIndex: 0, ref: container }, props.children)
  },
  MainMenu: Object.assign(({ children }: { children?: ReactNode }) => createElement("nav", { "data-testid": "main-menu" }, children), {
    DefaultItems: Object.fromEntries(
      ["LoadScene", "SaveToActiveFile", "SaveAsImage", "Export", "CommandPalette", "SearchMenu", "Help", "ClearCanvas", "ToggleTheme", "ChangeCanvasBackground", "Socials", "LiveCollaborationTrigger", "Preferences"].map((name) => [name, menuItem(name)])
    ),
  }),
  viewportCoordsToSceneCoords: ({ clientX, clientY }: { clientX: number; clientY: number }) => ({ x: clientX, y: clientY }),
  getNonDeletedElements: (elements: readonly Element[]) => elements.filter(({ isDeleted }) => !isDeleted),
  reconcileElements: (local: readonly Element[], remote: readonly Element[]) => {
    const mine = new Map(local.map((element) => [element.id, element]))
    const merged = remote.map((element) => {
      const kept = mine.get(element.id)
      return kept && keepsLocal(kept, element) ? kept : element
    })
    const ids = new Set(merged.map(({ id }) => id))
    return [...merged, ...local.filter(({ id }) => !ids.has(id))]
  },
  newElementWith: (element: Element & { version?: number }, updates: Partial<Element>) => ({ ...element, ...updates, version: (element.version ?? 0) + 1 }),
  CaptureUpdateAction: { IMMEDIATELY: "IMMEDIATELY", NEVER: "NEVER", EVENTUALLY: "EVENTUALLY" },
  serializeAsJSON: (elements: readonly Element[], appState: Record<string, unknown>, files: Record<string, unknown>, type: string) =>
    JSON.stringify({ type: "excalidraw", version: 2, source: window.EXCALIDRAW_EXPORT_SOURCE, saved: type, elements, appState: Object.fromEntries(FILED_STATE.map((field) => [field, appState[field]])), files }),
  exportScene: async (picture: Picture) => {
    if (shownDrawings.exportError) throw new Error(shownDrawings.exportError)
    const pixels = canvasPixels(picture)
    loadImages(picture)
    shownDrawings.pictures.push(picture)
    globalThis.__excalidrawPaintErrors = (globalThis.__excalidrawPaintErrors ?? 0) + (shownDrawings.paintErrors ?? 0)
    return new Blob([STAND_IN_PNG, ...(shownDrawings.pixelBytes === undefined ? [] : [new Uint8Array(pixels * shownDrawings.pixelBytes)])], { type: "image/png" })
  },
}))

/** The package's styles, which it exports only under the conditions a bundler sets. */
void mock.module("@excalidraw/excalidraw/index.css", () => ({}))
