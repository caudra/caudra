import { afterEach, expect, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { setTheme } from "#web/components/theme"
import { DRAWING_ASSETS, shownDrawings } from "#web/test/excalidraw"
import { IMAGE_ELSEWHERE, OTHER_BINDINGS } from "@/drawing/scene"
import type { DrawingMedia } from "@/media/model"
import type { TextSnapshot } from "@/workbench/model"
import { VIEW_PIXELS } from "./drawing-render"
import DrawingViewer from "./drawing-viewer"
import { EMPTY_DRAWING, LOADING_DRAWING, readOnlyText, RETRY, shownAsText, STORED_VERSION } from "./drawing-words"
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
const BOUND_ARROW = { ...BOX, id: "arrow", type: "arrow", startBinding: { elementId: "box", focus: 0, gap: 1 } }
const FILE_ITEM: DrawingMedia = { kind: "drawing", title: NAME, source: { type: "file", path: NAME, worktreeId: "w1" } }
const STORED_ITEM: DrawingMedia = { kind: "drawing", title: NAME, source: { type: "media", sha256: HASH, bytes: 1 }, path: `/project/${NAME}` }
const mounted: Root[] = []
const spies: { mockRestore: () => void }[] = []

afterEach(async () => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  await new Promise((resolve) => setImmediate(resolve))
  for (const spy of spies.splice(0)) spy.mockRestore()
  document.body.replaceChildren()
  shownDrawings.pictures.length = 0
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

test("a worktree drawing shows as a picture of what it draws, with only the fonts this page serves", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX, { ...BOX, id: "gone", isDeleted: true }])))
  await settled(() => pictures().length === 1)

  expect(status()).toBe("")
  expect(shownDrawings.pictures).toHaveLength(1)
  const [{ type, data, config }] = shownDrawings.pictures
  expect(type).toBe("png")
  expect(data.elements.map(({ id }) => id)).toEqual([BOX.id])
  expect(config).toMatchObject({ theme: "light" })
  expect(LARGE_SIDE * LARGE_SIDE * config.scale(LARGE_SIDE, LARGE_SIDE) ** 2).toBeCloseTo(VIEW_PIXELS)
  expect(config.scale(SMALL_SIDE, SMALL_SIDE)).toBe(MAX_SCALE)
  expect(window.EXCALIDRAW_ASSET_PATH).toBe(DRAWING_ASSETS)
  expect([...shownDrawings.fonts.keys()].sort()).toEqual(["Helvetica", "Virgil"])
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
  const contents = drawing([{ ...BOX, type: "image", fileId: "photo" }], { files: { photo: { id: "photo", dataURL: "https://example.com/photo.png" } } })
  mount(FILE_ITEM, snapshot(contents))
  await settled(() => fileText() !== undefined)

  expect(status()).toBe(shownAsText(IMAGE_ELSEWHERE))
  expect(fileText()).toBe(contents)
  expect(pictures()).toHaveLength(0)
  expect(shownDrawings.pictures).toEqual([])
})

test("a drawing with nothing left to draw says so", async () => {
  mount(FILE_ITEM, snapshot(drawing([{ ...BOX, isDeleted: true }])))
  await settled(() => placeholder() === EMPTY_DRAWING)

  expect(shownDrawings.pictures).toEqual([])
})
