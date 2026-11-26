import { mock } from "bun:test"

/** The folder the build names `__DRAWING_ASSETS__`, as the test page serves it. */
export const DRAWING_ASSETS = "/assets/excalidraw-test/"
/** The bytes of every picture the stand-in draws. */
export const STAND_IN_PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47])

type Element = { id: string; isDeleted?: boolean; width?: number; height?: number; font?: unknown }
type Picture = { type: string; data: { elements: readonly Element[] }; config: Record<string, unknown> & { scale: (width: number, height: number) => number } }
type Family = { metadata: { local?: boolean }; fontFaces: { urls: (URL | string)[] }[] }

const served = (folder: string) => new URL(`${DRAWING_ASSETS}fonts/${folder}/${folder}-Regular.woff2`, location.origin)

/** What the stand-in was asked: the options of each picture it drew, in order, and the font families
 * it registers as the package registers its own, one each of a family this page serves, a local
 * one, one whose files this page lacks, and one from another origin. While `exportError` is set,
 * every export fails with it, and while `pixelBytes` is set, each picture holds that many bytes more
 * for each pixel of its canvas, as a photo's would. */
export const shownDrawings: { pictures: Picture[]; fonts: Map<string, Family>; exportError?: string; pixelBytes?: number } = {
  pictures: [],
  fonts: new Map([
    ["Virgil", { metadata: {}, fontFaces: [{ urls: [served("Virgil")] }] }],
    ["Helvetica", { metadata: { local: true }, fontFaces: [{ urls: ["local:Helvetica"] }] }],
    ["Xiaolai", { metadata: {}, fontFaces: [{ urls: [served("Xiaolai")] }] }],
    ["Nunito", { metadata: {}, fontFaces: [{ urls: [new URL("https://esm.sh/fonts/Nunito/Nunito-Regular.woff2")] }] }],
  ]),
}

Object.assign(globalThis, { __DRAWING_ASSETS__: DRAWING_ASSETS })

/** The pixels of the canvas `picture` draws on, for a scene as wide and as tall as its largest
 * elements. */
function canvasPixels({ data: { elements }, config }: Picture): number {
  const width = elements.reduce((widest, element) => Math.max(widest, element.width ?? 0), 0)
  const height = elements.reduce((tallest, element) => Math.max(tallest, element.height ?? 0), 0)
  const scale = config.scale(width, height)
  return Math.max(1, Math.round(width * scale)) * Math.max(1, Math.round(height * scale))
}

/** Stands in for Excalidraw, whose canvas export the test DOM cannot run: restoring keeps the
 * elements as they are, but for one with a `font` that is not text, which the pinned version drops,
 * and a picture is recorded and starts with the same bytes. */
void mock.module("@excalidraw/excalidraw", () => ({
  Fonts: { registered: shownDrawings.fonts },
  restoreElements: (elements: readonly Element[]) => elements.filter((element) => !("font" in element) || typeof element.font === "string"),
  getNonDeletedElements: (elements: readonly Element[]) => elements.filter((element) => !element.isDeleted),
  isInvisiblySmallElement: (element: Element) => !element.width && !element.height,
  exportScene: async (picture: Picture) => {
    if (shownDrawings.exportError) throw new Error(shownDrawings.exportError)
    shownDrawings.pictures.push(picture)
    const pixels = shownDrawings.pixelBytes === undefined ? [] : [new Uint8Array(canvasPixels(picture) * shownDrawings.pixelBytes)]
    return new Blob([STAND_IN_PNG, ...pixels], { type: "image/png" })
  },
}))
