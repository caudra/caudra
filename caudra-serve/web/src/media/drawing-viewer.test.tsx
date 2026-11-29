import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { setTheme } from "#web/components/theme"
import { BROKEN_PNG_URL, DRAWING_ASSETS, GLYPH_WIDTH, PNG_URL, resetShownDrawings, shownDrawings, TALL_PNG_URL } from "#web/test/excalidraw"
import { leftOutText, OTHER_BINDINGS, OTHER_FILL } from "@/drawing/scene"
import type { DrawingMedia } from "@/media/model"
import type { TextSnapshot } from "@/workbench/model"
import { VIEW_PIXELS } from "./drawing-render"
import DrawingViewer from "./drawing-viewer"
import {
  EMPTY_DRAWING,
  LOADING_DRAWING,
  NO_EXPORT,
  PAINT_FAILED,
  readOnlyText,
  RESTORE_CUTS,
  RETRY,
  shownAsText,
  STORED_VERSION,
  UNPRICED_SCALE
} from "./drawing-words"
import { images } from "./image-store"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const HASH = "a".repeat(64)
const NAME = "flow.excalidraw"
const SERVER_ERROR = "The media store is unavailable."
const SETTLE_ROUNDS = 50
const LARGE_SIDE = 4000
const SMALL_SIDE = 10
const MAX_SCALE = 2
const BOX = { id: "box", type: "rectangle", x: 0, y: 0, width: 100, height: 60 }
/** The area that holds what the editor shows of `BOX`: the margin its canvas keeps on each side. */
const BOX_AREA = { x: -20, y: -20, width: 140, height: 100 }
/** The area that holds a text of 9 characters in a box 8 wide: its line of 72 at 8 a character, past
 * its box by 64, then half its font size of 20 and 1.5 for a line height under its fonts' span. */
const CRAMPED_AREA = { x: -75.5, y: -75.5, width: 159, height: 176 }
const BOUND_ARROW = { ...BOX, id: "arrow", type: "arrow", points: [[0, 0], [100, 60]], startBinding: { elementId: "box", focus: 0, gap: 1 } }
const FILE_ITEM: DrawingMedia = { kind: "drawing", title: NAME, source: { type: "file", path: NAME, worktreeId: "w1" } }
const STORED_ITEM: DrawingMedia = { kind: "drawing", title: NAME, source: { type: "media", sha256: HASH, bytes: 1 }, path: `/project/${NAME}` }
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []

afterEach(async () => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await new Promise((resolve) => setImmediate(resolve))
  for (const spy of spies.splice(0)) spy.mockRestore()
  document.body.replaceChildren()
  resetShownDrawings()
  images.clear()
  setTheme("system")
})

function drawing(elements: object[], fields: object = {}): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "test", elements, appState: {}, files: {}, ...fields })
}

/** The worktree file a Files tab holds, as `contents`. */
function snapshot(contents: string): TextSnapshot {
  return { kind: "text", contents, hash: HASH }
}

/** Answers each request with the next of `replies`, the first once `release` runs. */
function serve(...replies: Response[]) {
  let release = () => {}
  const gate = new Promise<void>((resolve) => (release = resolve))
  const fetch = spyOn(globalThis, "fetch").mockImplementation((async () => {
    await gate
    return replies.shift()!
  }) as unknown as typeof globalThis.fetch)
  spies.push(fetch)
  return { fetch, release }
}

function mount(item: DrawingMedia, file?: TextSnapshot) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(<DrawingViewer item={item} snapshot={file} />))
}

const status = () => document.querySelector('[data-testid="drawing-viewer"] [role="status"]')?.textContent
const pictures = () => document.querySelectorAll('[data-testid="drawing-viewer"] img')
const placeholder = () => document.querySelector('[data-testid="drawing-viewer"] .media-placeholder')?.textContent
const fileText = () => document.querySelector('[data-testid="drawing-text"] pre')?.textContent

function button(text: string): HTMLButtonElement {
  const found = [...document.querySelectorAll("button")].find((candidate) => candidate.textContent === text)
  if (!found) throw new Error(`no ${text} button`)
  return found
}

async function settled(check: () => boolean) {
  for (let round = 0; !check(); round++) {
    if (round > SETTLE_ROUNDS) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setImmediate(resolve))
    })
  }
}

test("a worktree drawing shows as a picture of what it draws, restored once as the export restores it, without its deleted elements, in only the fonts this page serves", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX, { ...BOX, id: "gone", isDeleted: true }])))
  await settled(() => pictures().length === 1)

  expect(status()).toBe("")
  expect(shownDrawings.restores).toEqual([{ ids: [BOX.id], options: { deleteInvisibleElements: true } }])
  expect(shownDrawings.pictures).toHaveLength(1)
  const [{ type, data, config }] = shownDrawings.pictures
  expect(type).toBe("png")
  expect(data.elements.map(({ id }) => id)).toEqual([BOX.id])
  expect(config).toMatchObject({ theme: "light", padding: 0, ...BOX_AREA })
  expect(LARGE_SIDE * LARGE_SIDE * config.scale(LARGE_SIDE, LARGE_SIDE) ** 2).toBeCloseTo(VIEW_PIXELS)
  expect(config.scale(SMALL_SIDE, SMALL_SIDE)).toBe(MAX_SCALE)
  expect(window.EXCALIDRAW_ASSET_PATH).toBe(DRAWING_ASSETS)
  expect([...shownDrawings.fonts.keys()].sort()).toEqual(["Helvetica", "Virgil"])
})

test("a text whose lines pass its box shows whole, framed once its fonts load and measure its lines", async () => {
  const text = { id: "label", type: "text", x: 0, y: 0, width: 8, height: 25, text: "wide line", fontSize: 20, lineHeight: 1.25 }
  mount(FILE_ITEM, snapshot(drawing([text])))
  await settled(() => pictures().length === 1)

  expect(shownDrawings.pictures[0].config).toMatchObject(CRAMPED_AREA)
})

test("a drawing pictured once shows again without drawing again, until the theme changes", async () => {
  const contents = drawing([BOX])
  mount(FILE_ITEM, snapshot(contents))
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => pictures().length === 2)
  expect(shownDrawings.pictures).toHaveLength(1)

  act(() => setTheme("dark"))
  await settled(() => shownDrawings.pictures.length === 2 && pictures().length === 2)
  expect(shownDrawings.pictures[1].config).toMatchObject({ theme: "dark" })
})

test("a stored version shows once read, and says it stays read-only and why", async () => {
  const { fetch, release } = serve(new Response(drawing([BOX, BOUND_ARROW])))
  mount(STORED_ITEM)
  expect(placeholder()).toBe(LOADING_DRAWING)

  release()
  await settled(() => pictures().length === 1)
  expect(status()).toBe(readOnlyText([STORED_VERSION, OTHER_BINDINGS]))
  expect(String(fetch.mock.calls[0]?.[0])).toBe(`/api/n/self/media/${HASH}`)
})

test("a stored version that did not load says why, and Retry reads it again", async () => {
  serve(new Response(SERVER_ERROR, { status: 500 }), new Response(drawing([BOX]))).release()
  mount(STORED_ITEM)
  await settled(() => status() === SERVER_ERROR)
  expect(pictures()).toHaveLength(0)

  await act(async () => button(RETRY).click())
  await settled(() => pictures().length === 1)
  expect(status()).toBe(readOnlyText([STORED_VERSION]))
})

test("a drawing that does not draw shows its file's text and why, and no picture", async () => {
  const contents = drawing([{ ...BOX, fillStyle: "dots", backgroundColor: "#000000" }])
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => fileText() !== undefined)

  expect(status()).toBe(shownAsText(`element "box" ${OTHER_FILL}`))
  expect(fileText()).toBe(contents)
  expect(pictures()).toHaveLength(0)
  expect(shownDrawings.pictures).toEqual([])
})

test("a drawing the package's restore would cut shows its file's text and names what it would lose", async () => {
  shownDrawings.unreadable = "label"
  const contents = drawing([BOX, { ...BOX, id: "label", type: "text", text: "hi" }])
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => fileText() !== undefined)

  expect(status()).toBe(shownAsText(`${RESTORE_CUTS} 1 element: "label"`))
  expect(fileText()).toBe(contents)
  expect(shownDrawings.pictures).toEqual([])
})

test("a drawing whose text the package's restore would delete shows its file's text and names the text", async () => {
  shownDrawings.deletes = "label"
  const contents = drawing([BOX, { ...BOX, id: "label", type: "text", text: "hi" }])
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => fileText() !== undefined)

  expect(status()).toBe(shownAsText(`${RESTORE_CUTS} 1 element: "label"`))
  expect(shownDrawings.pictures).toEqual([])
})

test("a drawing whose export fails shows its file's text and why, with no Retry", async () => {
  shownDrawings.exportError = "couldn't export to blob"
  const contents = drawing([BOX])
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => fileText() !== undefined)

  expect(status()).toBe(shownAsText(`${NO_EXPORT}: couldn't export to blob`))
  expect(fileText()).toBe(contents)
  expect([...document.querySelectorAll("button")].map((found) => found.textContent)).not.toContain(RETRY)
})

test.each([
  ["fails to paint an element", () => (shownDrawings.paintErrors = 1), PAINT_FAILED],
  ["would draw larger than the estimate priced", () => (shownDrawings.area = { width: SMALL_SIDE, height: SMALL_SIDE }), UNPRICED_SCALE]
])("a drawing whose export %s shows its file's text and why, and no picture", async (_, setUp, reason) => {
  setUp()
  const contents = drawing([BOX, { ...BOX, id: "far", x: LARGE_SIDE, y: LARGE_SIDE }])
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => fileText() !== undefined)

  expect(status()).toBe(shownAsText(reason))
  expect(pictures()).toHaveLength(0)
})

test("a picture that shows images as empty boxes says which, and keeps the drawing read-only", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX, { ...BOX, id: "photo", type: "image", fileId: "missing" }])))
  await settled(() => pictures().length === 1)

  expect(status()).toBe(readOnlyText([leftOutText("elsewhere", 1)]))
  expect(shownDrawings.pictures[0].data.elements.map(({ id }) => id)).toEqual([BOX.id, "photo"])
})

test("a picture that draws AI frames as plain frames says how many, and keeps the drawing read-only", async () => {
  const frames = ["first", "second"].map((id) => ({ ...BOX, id, type: "magicframe" }))
  mount(FILE_ITEM, snapshot(drawing([BOX, ...frames])))
  await settled(() => pictures().length === 1)

  expect(status()).toBe(readOnlyText([leftOutText("aiFrames", frames.length)]))
})

test("a picture whose export cuts frames' names to fit them says how many, and keeps the drawing read-only", async () => {
  const fits = "w".repeat(BOX.width / GLYPH_WIDTH)
  const frames = [fits, `${fits}w`, `${fits}ww`].map((name, index) => ({ ...BOX, id: `frame-${index}`, type: "frame", name }))
  mount(FILE_ITEM, snapshot(drawing(frames)))
  await settled(() => pictures().length === 1)

  expect(status()).toBe(readOnlyText([leftOutText("frameNames", 2)]))
})

test("a picture leaves out an image this browser does not decode whole, says so, and hands the package only what it reads of the rest", async () => {
  const files = {
    broken: { id: "broken", mimeType: "image/png", dataURL: BROKEN_PNG_URL },
    whole: { id: "whole", mimeType: "image/png", dataURL: PNG_URL, created: 1, nested: { dataURL: "/same.png" } }
  }
  const photos = ["broken", "whole"].map((id) => ({ ...BOX, id, type: "image", fileId: id }))
  mount(FILE_ITEM, snapshot(drawing(photos, { files })))
  await settled(() => pictures().length === 1)

  expect(status()).toBe(readOnlyText([leftOutText("unread", 1)]))
  const [{ data }] = shownDrawings.pictures
  expect(Object.getPrototypeOf(data.files)).toBeNull()
  expect(Object.entries(data.files)).toEqual([["whole", { id: "whole", mimeType: "image/png", dataURL: PNG_URL }]])
})

test("a picture counts each element showing an image the package fails to load, though this browser decoded it, and keeps the drawing read-only", async () => {
  shownDrawings.unloadable = "refused"
  const files = {
    refused: { id: "refused", mimeType: "image/png", dataURL: PNG_URL },
    loaded: { id: "loaded", mimeType: "image/png", dataURL: TALL_PNG_URL }
  }
  const photos = ["refused", "refused", "loaded"].map((fileId, index) => ({ ...BOX, id: `photo${index}`, type: "image", fileId }))
  mount(FILE_ITEM, snapshot(drawing(photos, { files })))
  await settled(() => pictures().length === 1)

  expect(status()).toBe(readOnlyText([leftOutText("unread", 2)]))
  expect(Object.keys(shownDrawings.pictures[0].data.files)).toEqual(["refused", "loaded"])
})

test.each([
  ["a deleted box", { ...BOX, isDeleted: true }],
  ["a text with no text", { ...BOX, id: "label", type: "text", text: "" }],
])("a drawing of only %s says it is empty", async (_, element) => {
  mount(FILE_ITEM, snapshot(drawing([element])))
  await settled(() => placeholder() === EMPTY_DRAWING)

  expect(shownDrawings.pictures).toEqual([])
})
