import { afterEach, beforeAll, beforeEach, expect, jest, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, StrictMode, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { setTheme } from "#web/components/theme"
import { maxWidthQuery, PHONE_LAYOUT_PX } from "#web/lib/breakpoints"
import { appRouter } from "#web/router"
import { BROKEN_PNG_URL, DRAWING_ASSETS, GLYPH_WIDTH, PNG_URL, resetShownDrawings, shownDrawings, TALL_PNG_URL, type EditorProps } from "#web/test/excalidraw"
import { toastsFromNow } from "#web/test/toasts"
import { ADD_TO_TARGET, listTarget } from "#web/test/send-target"
import { addToLabel, PICKER_TITLE } from "#web/sessions/send-to-session"
import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent, ChatSession } from "@/chat/types"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { Refused } from "@/lib/api"
import { SELF_NODE } from "@/lib/node"
import { drawingBlock, selectionBlock } from "@/drawing/selection"
import { leftOutText, OTHER_BINDINGS, OTHER_FILL } from "@/drawing/scene"
import { saveEditors, tabAttacher } from "@/media/editors"
import type { DrawingMedia } from "@/media/model"
import { EXPECTED_HASH_FIELD } from "@/media/sheet"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { createSendGate } from "@/store/send-gate"
import type { TextSnapshot } from "@/workbench/model"
import { VIEW_PIXELS } from "./drawing-render"
import { PLACE_WRITE_MS } from "./drawing-present"
import { keptDrawings, SAVE_DELAY_MS } from "./drawing-saver"
import DrawingViewer, { AGENT_ANSWER_WAIT_MS } from "./drawing-viewer"
import {
  ADD_SELECTION,
  DROP_REFUSED,
  DROP_WHILE_AGENT_EDITS,
  EMBED_REFUSED,
  EMPTY_DRAWING,
  IMAGE_REFUSED,
  IMAGE_TOO_HEAVY,
  IMAGE_UNREADABLE,
  LOADING_DRAWING,
  MERGE_REFUSED,
  NO_EXPORT,
  PASTE_REFUSED,
  PAINT_FAILED,
  LEAVE_PRESENTING,
  PRESENT,
  PRESENTER,
  readOnlyText,
  RESTORE_CUTS,
  RETRY,
  selectionName,
  shownAsText,
  STORED_VERSION,
  stepPosition,
  UNPRICED_SCALE,
  WEB_IMAGE_REFUSED,
} from "./drawing-words"
import { unsavedReason } from "./held-edits"
import { images } from "./image-store"
import { PLACES_KEY } from "./present/memory"
import { AGENT_EDITING, CHANGED_ON_DISK, editsKept, KEPT_CHANGED, NOT_ATTACHED, NOT_SAVED, RELOAD, SAVE_AS_COPY, SAVE_COPY, SAVED, STOP, UNSAVED } from "./sheet-words"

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
let store: AppStore
let router: ReturnType<typeof appRouter>

/** Loads the editor before any test opens it, so its first opening waits on no compile. */
beforeAll(() => import("./drawing-editor"))

beforeEach(async () => {
  store = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}`] }))
  await router.load()
  for (const entry of keptDrawings.all()) keptDrawings.drop(entry)
})

afterEach(async () => {
  jest.useRealTimers()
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

/** `node` in the page's router and store, as the app shows it. */
function inApp(node: ReactNode) {
  return (
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>{node}</StoreContext.Provider>
    </RouterContextProvider>
  )
}

/** Shows `item` as a tab does, under React's StrictMode when `strict`, which sets each component up,
 * cleans it up, and sets it up again as it mounts. */
function mount(item: DrawingMedia, file?: TextSnapshot, editable?: boolean, reread?: () => Promise<unknown>, strict = false) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const viewer = inApp(<DrawingViewer item={item} snapshot={file} reread={reread} editable={editable} />)
  act(() => root.render(strict ? <StrictMode>{viewer}</StrictMode> : viewer))
  return root
}

const status = () => document.querySelector('[data-testid="drawing-viewer"] [role="status"]')?.textContent
const pictures = () => document.querySelectorAll('[data-testid="drawing-viewer"] img')
const placeholder = () => document.querySelector('[data-testid="drawing-viewer"] .media-placeholder')?.textContent
const fileText = () => document.querySelector('[data-testid="drawing-text"] pre')?.textContent

/** Shows the worktree drawing `contents` as a Files tab does whose text holds edits, which shows the
 * drawing as a picture rather than in the editor. */
function pictured(contents: string) {
  mount(FILE_ITEM, snapshot(contents), false)
}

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
  pictured(drawing([BOX, { ...BOX, id: "gone", isDeleted: true }]))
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
  pictured(drawing([text]))
  await settled(() => pictures().length === 1)

  expect(shownDrawings.pictures[0].config).toMatchObject(CRAMPED_AREA)
})

test("a drawing pictured once shows again without drawing again, until the theme changes", async () => {
  const contents = drawing([BOX])
  pictured(contents)
  pictured(contents)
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
  pictured(drawing([element]))
  await settled(() => placeholder() === EMPTY_DRAWING)

  expect(shownDrawings.pictures).toEqual([])
})

const SAVED_HASH = "b".repeat(64)
const PRECONDITION_FAILED = 412
const OUTSIDE_HASH = "c".repeat(64)
const WRITE_ROUTE = "/write-bytes"
const STALE = "The file changed since it was read; reload it before saving"
const EXISTS = "A file is already there."
const SESSION = "s"
const COPY_NAME = "flow (copy).excalidraw"
const LINK = "https://example.com/spec"
const MOVED = { ...BOX, x: 40, version: 2 }

type Written = { path: string; base: string | null; text: string }
type Offer = { label: string; take: (ids: readonly string[]) => void }

/** The worktree's files as the write route serves them: a write over a version the file no longer
 * holds is refused, and one without a version makes a new file. */
class Disk {
  readonly files = new Map<string, string>([[NAME, HASH]])
  readonly writes: Written[] = []
  private held: Promise<void> | null = null

  constructor() {
    const fetch = spyOn(globalThis, "fetch").mockImplementation(((input: string, init?: RequestInit) => this.serve(input, init)) as unknown as typeof globalThis.fetch)
    spies.push(fetch)
  }

  /** Holds each write from here on until the function this answers runs. */
  holdWrites(): () => void {
    let answer = () => {}
    this.held = new Promise((resolve) => (answer = resolve))
    return answer
  }

  private async serve(input: string, init: RequestInit = {}): Promise<Response> {
    const url = new URL(input, location.origin)
    const path = url.searchParams.get("path") ?? ""
    if (url.pathname.endsWith("/tree")) return Response.json({ entries: [...this.files.keys()].map((name) => ({ path: name, kind: "file", symlink: false, bytes: 1, ignored: false })), truncated: false })
    if (!url.pathname.endsWith(WRITE_ROUTE)) return new Promise(() => undefined)
    const base = url.searchParams.get(EXPECTED_HASH_FIELD)
    this.writes.push({ path, base, text: await new Response(init.body).text() })
    if (this.held) await this.held
    if (base === null) {
      if (this.files.has(path)) return new Response(EXISTS, { status: 409 })
      this.files.set(path, SAVED_HASH)
      return Response.json({ hash: SAVED_HASH })
    }
    if (this.files.get(path) !== base) return new Response(STALE, { status: PRECONDITION_FAILED })
    this.files.set(path, SAVED_HASH)
    return Response.json({ hash: SAVED_HASH })
  }
}

const editor = () => shownDrawings.editor!
const editorRoot = () => document.querySelector<HTMLElement>('[data-testid="drawing-editor"]')
const conflict = () => document.querySelector('[data-testid="drawing-conflict"]')
const kept = () => document.querySelector('[data-testid="drawing-kept"]')
const dialog = () => document.querySelector('[role="dialog"]')
const buttons = () => [...document.querySelectorAll("button")].map((found) => found.textContent)

function within(text: string, scope: Element): HTMLButtonElement {
  const found = [...scope.querySelectorAll("button")].find((candidate) => candidate.textContent === text)
  if (!found) throw new Error(`no ${text} button`)
  return found
}

function leave(): boolean {
  const event = new Event("beforeunload", { cancelable: true })
  window.dispatchEvent(event)
  return event.defaultPrevented
}

async function settle() {
  let rounds = 0
  await settled(() => rounds++ === SETTLE_ROUNDS / 2)
}

async function elapse(ms: number) {
  await act(async () => jest.advanceTimersByTime(ms))
  await settle()
}

/** Shows the worktree drawing of `elements` as its Files tab does, which reads the file anew through
 * `reread`, and waits for its editor, under StrictMode when `strict`. */
async function editing(reread?: () => Promise<unknown>, { elements = [BOX], strict = false }: { elements?: object[]; strict?: boolean } = {}) {
  mount(FILE_ITEM, snapshot(drawing(elements)), undefined, reread, strict)
  await settled(() => editorRoot() !== null && shownDrawings.editor !== undefined)
  jest.useFakeTimers()
}

/** Has the tab that shows the drawing close. */
async function close() {
  act(() => mounted.pop()!.unmount())
  await settle()
}

/** The image files of a scene that shows none, the same object each time, as the package hands it on. */
const NO_FILES = {}
const NO_SELECTION = {}
const SHOWN_STATE = { viewBackgroundColor: "#ffffff", selectedElementIds: NO_SELECTION }

/** Has the editor report its scene as `elements`, as it does once it opens and after each edit. */
function changeTo(elements: object[], files: object = NO_FILES) {
  act(() => editor().onChange(elements as EditorProps["initialData"]["elements"], SHOWN_STATE, files as EditorProps["initialData"]["files"]))
}

/** Has the person point in the editor, which a script cannot fake in a browser. */
function touch() {
  const event = new Event("pointerdown", { bubbles: true })
  Object.defineProperty(event, "isTrusted", { value: true })
  editorRoot()!.dispatchEvent(event)
}

async function edited() {
  changeTo([BOX])
  touch()
  changeTo([MOVED])
}

const savedText = (elements: object[]) => JSON.stringify({ type: "excalidraw", version: 2, source: "https://caudra.ai", saved: "local", elements, appState: { viewBackgroundColor: "#ffffff" }, files: {} })

test.each<[string, () => void, DrawingMedia, boolean | undefined]>([
  ["a stored version", () => {}, STORED_ITEM, undefined],
  ["a tab whose text holds edits", () => {}, FILE_ITEM, false],
  ["a page laid out for a phone", () => {
    const phone = maxWidthQuery(PHONE_LAYOUT_PX)
    spies.push(spyOn(window, "matchMedia").mockImplementation((query) => ({ matches: query === phone, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList))
  }, FILE_ITEM, undefined],
])("%s shows its drawing as a picture, not in the editor", async (_, setUp, item, editable) => {
  setUp()
  if (item.source.type === "media") serve(new Response(drawing([BOX]))).release()
  mount(item, item.source.type === "file" ? snapshot(drawing([BOX])) : undefined, editable)
  await settled(() => pictures().length === 1)
  await settle()

  expect([pictures().length, editorRoot()]).toEqual([1, null])
})

test("a drawing that keeps an image it does not show stays a picture that says why", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX, { ...BOX, id: "photo", type: "image", fileId: "missing" }])))
  await settled(() => pictures().length === 1)
  await settle()

  expect([status(), editorRoot()]).toEqual([readOnlyText([leftOutText("elsewhere", 1)]), null])
})

test("a worktree drawing that draws whole opens straight in the editor, with nothing to press to start or end editing", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX])))
  await settled(() => editorRoot() !== null)

  expect([pictures().length, buttons(), status()]).toEqual([0, [], SAVED])
})

test("an empty worktree drawing opens in the editor", async () => {
  mount(FILE_ITEM, snapshot(drawing([])))
  await settled(() => editorRoot() !== null)

  expect(editor().initialData.elements).toEqual([])
})

const editorContainer = () => document.querySelector('[data-testid="excalidraw"]')

test("the editor takes focus as it opens", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX])))
  await settled(() => editorContainer() !== null)

  expect(document.activeElement === editorContainer()).toBe(true)
})

test("an editor that opens while a dialog holds focus, as Present's go-to box over a loading editor does, leaves focus where the person types", async () => {
  const box = document.body.appendChild(document.createElement("div"))
  box.setAttribute("role", "dialog")
  const typing = box.appendChild(document.createElement("input"))
  typing.focus()
  mount(FILE_ITEM, snapshot(drawing([BOX])))
  await settled(() => editorContainer() !== null)

  expect(document.activeElement === typing).toBe(true)
})

test("the editor opens the file's scene with no way to open, export, share, embed the web, or reach a library, and the image tool kept", async () => {
  await editing()
  const props = editor()

  expect(props.initialData).toEqual({ elements: [BOX], appState: { viewBackgroundColor: "#ffffff" }, files: {}, scrollToContent: true })
  expect(props.UIOptions).toEqual({
    canvasActions: { changeViewBackgroundColor: true, clearCanvas: false, export: false, loadScene: false, saveAsImage: false, saveToActiveFile: false, toggleTheme: false },
    tools: { image: true },
  })
  expect(props).toMatchObject({ aiEnabled: false, imageOptions: { maxWidthOrHeight: 1440, maxFileSizeBytes: 4 * 1024 * 1024 } })
  expect((props.validateEmbeddable as () => boolean)()).toBe(false)
  expect([...document.querySelectorAll("[data-menu-item]")].map((item) => item.getAttribute("data-menu-item"))).toEqual(["SearchMenu", "Help", "Preferences", "ChangeCanvasBackground"])
})

test("the editor opens the elements, images, and settings the viewer admitted, and none of the other state the file holds", async () => {
  const photo = { ...BOX, id: "photo", type: "image", fileId: "photo-file" }
  const appState = { viewBackgroundColor: "#fafafa", gridSize: 40, gridModeEnabled: "yes", openSidebar: { name: "default", tab: "library" }, openDialog: { name: "help" } }
  const files = { "photo-file": { id: "inner", mimeType: "image/jpeg", dataURL: PNG_URL, created: 1 } }
  mount(FILE_ITEM, snapshot(drawing([BOX, photo], { appState, files })))
  await settled(() => shownDrawings.editor !== undefined)
  const { initialData } = editor()

  expect(initialData.appState).toEqual({ viewBackgroundColor: "#fafafa", gridSize: 40 })
  expect(initialData.files).toEqual({ "photo-file": { id: "photo-file", mimeType: "image/png", dataURL: PNG_URL, created: expect.any(Number) } })
})

const PNG_BYTES = Uint8Array.from(atob(PNG_URL.slice(PNG_URL.indexOf(",") + 1)), (char) => char.charCodeAt(0))
/** The SHA-1 digest the pinned Excalidraw names `PNG_BYTES` by. */
const PNG_ID = new Bun.CryptoHasher("sha1").update(PNG_BYTES).digest("hex")

test.each<[string, File, string | null]>([
  ["a PNG", new File([PNG_BYTES], "image.png", { type: "image/png" }), PNG_ID],
  ["a PNG named as a drawing", new File([PNG_BYTES], "scene.excalidraw", { type: "image/png" }), PNG_ID],
  ["a PNG that claims to be a WebP", new File([PNG_BYTES], "image.webp", { type: "image/webp" }), null],
  ["an SVG", new File(["<svg/>"], "image.svg", { type: "image/svg+xml" }), null],
  ["a PDF", new File(["%PDF-1.7"], "image.pdf", { type: "application/pdf" }), null],
])("the editor names an image it inserts from %s by its bytes, once they are an image of the type it claims", async (_, file, id) => {
  await editing()
  const named = (editor().generateIdForFile as (file: File) => Promise<string>)(file)

  if (id !== null) expect(await named).toBe(id)
  else expect(named).rejects.toThrow(IMAGE_REFUSED)
})

test.each<[string, string, string | null, string | undefined]>([
  ["one the drawing takes", PNG_URL, null, undefined],
  ["one this browser does not decode whole", BROKEN_PNG_URL, IMAGE_UNREADABLE, undefined],
  ["one the package fails to load, though this browser decodes it", PNG_URL, IMAGE_UNREADABLE, "photo"],
])("an image added in the editor stays when it is %s, else goes again with why", async (_, dataURL, refusal, unloadable) => {
  await editing()
  shownDrawings.unloadable = unloadable
  const shown = toastsFromNow()
  const photo = { ...BOX, id: "photo", type: "image", fileId: "photo" }
  const updates: object[] = []
  const api = { getSceneElementsIncludingDeleted: () => [BOX, photo], updateScene: (update: object) => updates.push(update) }
  act(() => (editor().onExcalidrawAPI as (api: object) => void)(api))
  changeTo([BOX])
  act(() => editor().onChange([BOX, photo] as EditorProps["initialData"]["elements"], { selectedElementIds: NO_SELECTION }, { photo: { id: "photo", mimeType: "image/png", dataURL } }))
  await settle()

  expect(updates).toEqual(refusal ? [{ elements: [BOX, { ...photo, isDeleted: true, version: 1 }], appState: { selectedElementIds: {} }, captureUpdate: "NEVER" }] : [])
  expect(shown()).toMatchObject(refusal ? [{ type: "error", title: refusal }] : [])
})

test("an image added past the bytes a drawing may hold goes again, and the notice says the drawing would be too heavy", async () => {
  await editing()
  const shown = toastsFromNow()
  const photo = { ...BOX, id: "photo", type: "image", fileId: "photo", padding: " ".repeat(DRAWING_LIMITS.bytes) }
  act(() => (editor().onExcalidrawAPI as (api: object) => void)({ getSceneElementsIncludingDeleted: () => [BOX, photo], updateScene: () => {} }))
  changeTo([BOX])
  act(() => editor().onChange([BOX, photo] as EditorProps["initialData"]["elements"], { selectedElementIds: NO_SELECTION }, { photo: { id: "photo", mimeType: "image/png", dataURL: PNG_URL } }))
  await settle()

  expect(shown()).toMatchObject([{ type: "error", title: IMAGE_TOO_HEAVY }])
})

test.each([
  ["web embeds", { elements: [{ type: "embeddable" }] }, EMBED_REFUSED],
  ["images from the web", { mixedContent: [{ type: "imageUrl" }] }, WEB_IMAGE_REFUSED],
  ["an image file at a URL", { elements: [{ id: "photo", type: "image", fileId: "photo" }], files: { photo: { id: "photo", mimeType: "image/png", dataURL: "https://example.com/photo.png" } } }, IMAGE_REFUSED],
  ["what it cannot read", { elements: "rectangle" }, PASTE_REFUSED],
  ["the editor's own elements", { elements: [{ type: "rectangle" }, { id: "photo", type: "image", fileId: "photo" }], files: { photo: { id: "photo", mimeType: "image/png", dataURL: PNG_URL } } }, null],
  ["plain text", { text: "a note" }, null],
])("a paste of %s goes in only when the editor takes it", async (_, pasted, refusal) => {
  await editing()
  const shown = toastsFromNow()

  expect((editor().onPaste as (data: object) => boolean)(pasted)).toBe(refusal === null)
  expect(shown()).toMatchObject(refusal === null ? [] : [{ type: "error", title: refusal }])
})

test("a drop of anything but image files is refused before the editor sees it", async () => {
  await editing()
  const shown = toastsFromNow()
  const drop = new Event("drop", { bubbles: true, cancelable: true })
  Object.defineProperty(drop, "dataTransfer", { value: { types: ["text/uri-list"], files: [] } })
  const seen = spyOn(drop, "stopPropagation")

  editorRoot()!.querySelector('[data-testid="excalidraw"]')!.dispatchEvent(drop)
  expect([drop.defaultPrevented, seen.mock.calls.length]).toEqual([true, 1])
  expect(shown()).toMatchObject([{ type: "error", title: DROP_REFUSED }])
})

test("a link in the drawing opens in a new tab with no way back to this page, and one no link may hold opens nothing", async () => {
  await editing()
  const opened = spyOn(window, "open").mockImplementation(() => null)
  spies.push(opened)
  const follow = (link: string) => {
    const event = new CustomEvent("link", { cancelable: true })
    ;(editor().onLinkOpen as (element: object, event: Event) => void)({ link }, event)
    return event.defaultPrevented
  }

  expect([follow(LINK), follow("javascript:alert(1)")]).toEqual([true, true])
  expect(opened.mock.calls).toEqual([[LINK, "_blank", "noopener,noreferrer"]])
})

test("opening and closing the editor writes nothing, though it settles the scene it opened", async () => {
  const disk = new Disk()
  await editing()
  changeTo([BOX])
  changeTo([{ ...BOX, version: 3 }])
  await elapse(SAVE_DELAY_MS)
  await close()

  expect(disk.writes).toEqual([])
})

test("an edit is saved over the version the editor opened a second after the last, and the editor stays", async () => {
  const disk = new Disk()
  await editing()
  await edited()
  expect(status()).toBe(UNSAVED)

  await elapse(SAVE_DELAY_MS - 1)
  expect(disk.writes).toEqual([])
  await elapse(1)
  expect(disk.writes).toEqual([{ path: NAME, base: HASH, text: savedText([MOVED]) }])
  expect([status(), editorRoot() !== null]).toEqual([SAVED, true])
})

test("an edit in an editor that React set up, cleaned up, and set up again, as StrictMode does, is saved", async () => {
  const disk = new Disk()
  await editing(undefined, { strict: true })
  await edited()
  await close()

  expect(disk.writes).toEqual([{ path: NAME, base: HASH, text: savedText([MOVED]) }])
})

test("a shape moved beside an element at the highest version a number holds exactly is saved, and opens moved", async () => {
  const disk = new Disk()
  const worn = { ...BOX, id: "worn", x: 200, version: Number.MAX_SAFE_INTEGER }
  const shape = { ...BOX, version: 1 }
  await editing(undefined, { elements: [shape, worn] })
  changeTo([shape, worn])
  touch()
  changeTo([MOVED, worn])
  await elapse(SAVE_DELAY_MS)
  expect(disk.writes).toEqual([{ path: NAME, base: HASH, text: savedText([MOVED, worn]) }])

  await close()
  mount(FILE_ITEM, { kind: "text", contents: disk.writes[0].text, hash: SAVED_HASH })
  await settled(() => editorRoot() !== null)
  expect(editor().initialData.elements).toMatchObject([{ id: BOX.id, x: MOVED.x }, { id: worn.id, x: worn.x }])
})

test("an element moved again past the highest version a number holds exactly, which its version no longer counts, is saved as it was moved last", async () => {
  const disk = new Disk()
  const worn = { ...BOX, id: "worn", x: 200, version: Number.MAX_SAFE_INTEGER, versionNonce: 1 }
  await editing(undefined, { elements: [worn] })
  changeTo([worn])
  touch()
  changeTo([{ ...worn, x: 250, version: worn.version + 1, versionNonce: 2 }])
  const last = { ...worn, x: 300, version: worn.version + 2, versionNonce: 3 }
  changeTo([last])
  await elapse(SAVE_DELAY_MS)

  expect(disk.writes).toEqual([{ path: NAME, base: HASH, text: savedText([last]) }])
})

/** Edits the drawing after another program changed its file, and lets the save find out. */
async function conflicted(disk: Disk, reread?: () => Promise<unknown>) {
  await editing(reread)
  disk.files.set(NAME, OUTSIDE_HASH)
  await edited()
  await elapse(SAVE_DELAY_MS)
}

test("an edit the file refuses for changing since stays in the editor, which saves no more until asked", async () => {
  const disk = new Disk()
  await conflicted(disk)

  expect([status(), conflict()?.querySelector("p")?.textContent]).toEqual([NOT_SAVED, CHANGED_ON_DISK])
  changeTo([{ ...MOVED, version: 3 }])
  await elapse(SAVE_DELAY_MS)
  expect(disk.writes).toHaveLength(1)
})

test("Save as copy writes the edits to a new file beside the drawing, and Reload shows the file as it is", async () => {
  const disk = new Disk()
  await conflicted(disk)

  await act(async () => within(SAVE_AS_COPY, conflict()!).click())
  await settled(() => dialog()?.querySelector("input") != null)
  expect(dialog()!.querySelector("input")!.value).toBe(COPY_NAME)
  await act(async () => within(SAVE_COPY, dialog()!).click())
  await settled(() => conflict() === null && editorRoot() !== null)

  expect(disk.writes.at(-1)).toEqual({ path: COPY_NAME, base: null, text: savedText([MOVED]) })
})

test("Reload drops the edits and has the tab read the file from disk again, then opens the editor on what it read", async () => {
  const disk = new Disk()
  let read = () => {}
  const reread = jest.fn(() => new Promise<void>((resolve) => (read = resolve)))
  await conflicted(disk, reread)

  await act(async () => within(RELOAD, conflict()!).click())
  await act(async () => within(RELOAD, dialog()!).click())
  await settle()
  expect([reread.mock.calls.length, conflict(), editorRoot()]).toEqual([1, null, null])
  read()
  await settled(() => editorRoot() !== null)

  expect([disk.writes.length, status()]).toEqual([1, SAVED])
})

test("an editor that goes saves its edits, and until the file has them a prompt waits and leaving the page asks first", async () => {
  const disk = new Disk()
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await editing()
  await edited()
  const answer = disk.holdWrites()

  act(() => mounted.pop()!.unmount())
  let passed = false
  void gate.pass(SESSION).then(() => (passed = true))
  await settle()
  expect(disk.writes).toEqual([{ path: NAME, base: HASH, text: savedText([MOVED]) }])
  expect([passed, leave()]).toEqual([false, true])

  answer()
  await settle()
  expect([passed, gate.holds(SESSION), leave()]).toEqual([true, false, false])
})

/** Holds every image decode from here on until the function this answers runs. */
function holdDecodes(): () => void {
  const decode = globalThis.createImageBitmap
  let release = () => {}
  const held = new Promise<void>((resolve) => (release = resolve))
  spies.push(spyOn(globalThis, "createImageBitmap").mockImplementation((async (image: Blob) => (await held, decode(image))) as typeof createImageBitmap))
  return release
}

const PHOTO = { ...BOX, id: "photo", type: "image", fileId: "photo", version: 1 }
const PHOTO_FILES = { photo: { id: "photo", mimeType: "image/png", dataURL: PNG_URL } }
const writtenIds = (disk: Disk) => disk.writes.map(({ text }) => (JSON.parse(text) as { elements: { id: string }[] }).elements.map(({ id }) => id))

test.each<[string, (gate: ReturnType<typeof createSendGate>) => void, boolean]>([
  ["a prompt", (gate) => void gate.pass(SESSION), false],
  ["the editor going", () => mounted.pop()!.unmount(), false],
  ["a prompt after undo", (gate) => void gate.pass(SESSION), true],
])("%s waits for the check of an image added while it runs, and saves only what the check admits", async (_, leave, undone) => {
  const disk = new Disk()
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await editing()
  act(() => (editor().onExcalidrawAPI as (api: object) => void)({ getSceneElementsIncludingDeleted: () => [], updateScene: () => {} }))
  changeTo([BOX])
  touch()
  const release = holdDecodes()
  act(() => editor().onChange([BOX, PHOTO] as EditorProps["initialData"]["elements"], SHOWN_STATE, PHOTO_FILES))
  if (undone) changeTo([MOVED])
  act(() => leave(gate))
  await settle()
  expect(disk.writes).toEqual([])

  release()
  await settle()
  expect(writtenIds(disk)).toEqual([undone ? [BOX.id] : [BOX.id, PHOTO.id]])
})

test("a prompt waits for every edit, those made while its save runs among them", async () => {
  const disk = new Disk()
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await editing()
  await edited()
  const answer = disk.holdWrites()
  let passed = false
  void gate.pass(SESSION).then(() => (passed = true))
  await settle()
  changeTo([{ ...MOVED, x: 80, version: 3 }])
  answer()
  await settle()

  expect([passed, disk.writes.map(({ text }) => (JSON.parse(text) as { elements: { x: number }[] }).elements[0].x)]).toEqual([true, [MOVED.x, 80]])
})

test("edits a going editor's file refuses wait for the drawing's next view, which saves them as a copy", async () => {
  const disk = new Disk()
  await conflicted(disk)
  const shown = toastsFromNow()

  act(() => mounted.pop()!.unmount())
  await settle()
  expect(shown()).toMatchObject([{ type: "error", title: editsKept(NAME) }])
  expect(keptDrawings.all()).toMatchObject([{ text: savedText([MOVED]) }])

  jest.useRealTimers()
  mount(FILE_ITEM, snapshot(drawing([BOX])))
  await settled(() => kept() !== null)
  expect(kept()!.querySelector("p")?.textContent).toBe(KEPT_CHANGED)
  await act(async () => within(SAVE_AS_COPY, kept()!).click())
  await settled(() => dialog()?.querySelector("input") != null)
  await act(async () => within(SAVE_COPY, dialog()!).click())
  await settled(() => kept() === null)

  expect(disk.writes.at(-1)).toEqual({ path: COPY_NAME, base: null, text: savedText([MOVED]) })
})

test("an editor that goes while a save retries an edit the file refused waits for that save, and keeps nothing once the file takes it", async () => {
  const disk = new Disk()
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await conflicted(disk)
  disk.files.set(NAME, HASH)
  const answer = disk.holdWrites()
  const shown = toastsFromNow()
  act(() => void gate.pass(SESSION))
  await settle()

  act(() => mounted.pop()!.unmount())
  let passed = false
  void gate.pass(SESSION).then(() => (passed = true))
  await settle()
  expect([disk.writes.length, passed, keptDrawings.all()]).toEqual([2, false, []])
  answer()
  await settle()
  expect([passed, gate.holds(SESSION), keptDrawings.all(), shown()]).toEqual([true, false, [], []])
})

/** Has the person drop `files` on the editor, whose package puts each into the scene as `PHOTO`
 * once the editor hands them on, and holds the reading of each file until the function this
 * answers runs. */
function dropHeld(): () => void {
  let release = () => {}
  const held = new Promise<void>((resolve) => (release = resolve))
  class HeldFile extends File {
    override async arrayBuffer() {
      await held
      return super.arrayBuffer()
    }
  }
  const insertImages = async () => editor().onChange([BOX, PHOTO] as EditorProps["initialData"]["elements"], SHOWN_STATE, PHOTO_FILES)
  act(() => (editor().onExcalidrawAPI as (api: object) => void)({ getSceneElementsIncludingDeleted: () => [BOX, PHOTO], updateScene: () => {}, getAppState: () => ({}), insertImages }))
  const drop = new Event("drop", { bubbles: true, cancelable: true })
  Object.defineProperty(drop, "dataTransfer", { value: { files: [new HeldFile([PNG_BYTES], "photo.png", { type: "image/png" })] } })
  editorRoot()!.dispatchEvent(drop)
  return release
}

test("a prompt sent while an editor that shows no edit verifies an image waits for it, and saves it", async () => {
  const disk = new Disk()
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await editing()
  changeTo([BOX])
  const release = dropHeld()
  let left = false
  act(() => void gate.pass(SESSION).then(() => (left = true)))
  await settle()
  expect([disk.writes, left]).toEqual([[], false])

  release()
  await settle()
  expect(writtenIds(disk)).toEqual([[BOX.id, PHOTO.id]])
  await settled(() => left)
})

test("an editor that goes while an image waits for its file holds no prompt afterwards", async () => {
  new Disk()
  const gate = createSendGate(() => () => undefined)
  store.setState({ flushBeforeSend: gate.register })
  await editing()
  changeTo([BOX])
  touch()
  act(() => editor().onChange([BOX, { ...PHOTO, fileId: null }] as EditorProps["initialData"]["elements"], SHOWN_STATE, {}))

  act(() => mounted.pop()!.unmount())
  let passed = false
  void gate.pass(SESSION).then(() => (passed = true))
  await settle()
  expect([passed, gate.holds(SESSION)]).toEqual([true, false])
})

test("an image goes in under a fresh id when the drawing holds another file under its digest, and under its digest again once the editor named that from its bytes", async () => {
  await editing()
  const files: Record<string, object> = { [PNG_ID]: { id: PNG_ID, mimeType: "image/png", dataURL: TALL_PNG_URL } }
  act(() => (editor().onExcalidrawAPI as (api: object) => void)({ getFiles: () => files }))
  const name = () => (editor().generateIdForFile as (file: File) => Promise<string>)(new File([PNG_BYTES], "image.png", { type: "image/png" }))
  const foreign = await name()
  delete files[PNG_ID]
  const own = await name()
  files[PNG_ID] = { id: PNG_ID, mimeType: "image/png", dataURL: PNG_URL }

  expect([foreign === PNG_ID, own, await name()]).toEqual([false, PNG_ID, PNG_ID])
})

test("pasted elements whose image file id the drawing holds other bytes under show their own image", async () => {
  await editing()
  act(() => (editor().onExcalidrawAPI as (api: object) => void)({ getFiles: () => ({ shared: { id: "shared", mimeType: "image/png", dataURL: TALL_PNG_URL } }) }))
  const pasted: { elements: { fileId: string }[]; files: Record<string, object> } = { elements: [{ ...PHOTO, fileId: "shared" }], files: { shared: { id: "shared", mimeType: "image/png", dataURL: PNG_URL } } }

  expect((editor().onPaste as (data: object) => boolean)(pasted)).toBe(true)
  const [{ fileId }] = pasted.elements
  expect([fileId === "shared", pasted.files]).toEqual([false, { [fileId]: { id: fileId, mimeType: "image/png", dataURL: PNG_URL } }])
})

test("an image whose file id a plain object holds as its own field opens in the editor under a fresh id", async () => {
  mount(FILE_ITEM, snapshot(drawing([BOX, { ...PHOTO, fileId: "constructor" }], { files: { constructor: { id: "constructor", mimeType: "image/png", dataURL: PNG_URL } } })))
  await settled(() => shownDrawings.editor !== undefined)
  const { elements, files } = editor().initialData as unknown as { elements: { fileId?: string }[]; files: Record<string, { id: string; dataURL: string }> }
  const fileId = elements[1].fileId!

  expect([fileId === "constructor", Object.keys(files), files[fileId]?.dataURL]).toEqual([false, [fileId], PNG_URL])
})

const PROJECT = "/project"
const FILE_PATH = `${PROJECT}/${NAME}`
const LINKED_NAME = "links/flow.excalidraw"
const AGENT_HASH = "d".repeat(64)
const LATER_HASH = "e".repeat(64)
const CODE_CALL = "code"
const NOTE = { ...BOX, id: "note", x: 200 }
const TAB = "drawing-tab"
const ADDED = { ...BOX, id: "added", x: 400, version: 1 }
const turnStarted: ChatEvent = { type: "turn-started", promptId: "p" }
const codeStarted: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call", toolCallId: CODE_CALL, title: "", status: "in_progress", _meta: { caudra: { toolName: "code" } } } }
const codeEnded: ChatEvent = { type: "update", update: { sessionUpdate: "tool_call_update", toolCallId: CODE_CALL, status: "completed" } }
const turnEnded: ChatEvent = { type: "turn-ended", promptId: "p", stopReason: "end_turn", error: null }

/** The `index`th call of a `code` call: a `drawing.update` of the drawing, under way, or done once it
 * left the version `hash`, having updated the elements `updated`. */
function drawingUpdate(hash?: string, named = NAME, { updated = [BOX.id], index = 0 }: { updated?: string[]; index?: number } = {}): ChatEvent {
  const output = hash === undefined ? {} : { output: { Drawing: { action: "update", path: FILE_PATH, media: { sha256: hash, bytes: 1 }, ...(updated.length > 0 ? { updated } : {}), text: "" } } }
  const call = { server: "drawing", tool: "update", called_as: "drawing.update", input: { path: named }, status: hash === undefined ? "running" : "success", hosted: { tool: "drawing", effect: "mutating", ...output } }
  return { type: "structured", notification: { sessionId: SESSION, runId: 1, event: { type: "code_progress", id: CODE_CALL, index, call } as never } }
}

/** Has the page hold the session working in the project after `events`. */
function agent(...events: ChatEvent[]) {
  const session: ChatSession = reduce(emptySession(SESSION, PROJECT), events)
  act(() => store.setState({ sessions: { [SESSION]: session } }))
}

/** Shows the worktree drawing of `elements` as its Files tab does, under the path agents name it by,
 * in the editor, which reports the scene it opened, and answers how to show the tab's next read of
 * the file, and the scenes the editor is handed. */
async function editingAt(elements: object[], reread?: () => Promise<unknown>) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  const show = (file: TextSnapshot) => act(() => root.render(inApp(<DrawingViewer item={FILE_ITEM} snapshot={file} reread={reread} filePath={FILE_PATH} tab={TAB} />)))
  show(snapshot(drawing(elements)))
  await settled(() => editorRoot() !== null && shownDrawings.editor !== undefined)
  jest.useFakeTimers()
  const scenes: { elements: object[]; captureUpdate: unknown }[] = []
  let shown = elements
  const files: Record<string, { id: string; dataURL: string }> = {}
  const offers: (Offer | null)[] = []
  const inserted: File[][] = []
  const forgotten: string[][] = []
  const api = {
    forgetHistoryOf: (ids: ReadonlySet<string>) => void forgotten.push([...ids].sort()),
    offerSelection: (offer: Offer | null) => void offers.push(offer),
    insertImages: async (images: File[]) => void inserted.push(images),
    getSceneElementsIncludingDeleted: () => shown,
    getAppState: () => ({ viewBackgroundColor: "#ffffff" }),
    getFiles: () => files,
    addFiles: (added: { id: string; dataURL: string }[]) => {
      for (const file of added) files[file.id] = file
    },
    updateScene: (scene: { elements: object[]; captureUpdate: unknown }) => {
      shown = scene.elements
      scenes.push(scene)
    },
  }
  act(() => (editor().onExcalidrawAPI as (api: object) => void)(api))
  changeTo(elements)
  /** Has the person change the scene to `next`. */
  const change = (next: object[]) => {
    touch()
    shown = next
    changeTo(next, files)
  }
  /** Has the person select the elements `ids` name. */
  const select = (...ids: string[]) => act(() => editor().onChange(shown as EditorProps["initialData"]["elements"], { ...SHOWN_STATE, selectedElementIds: Object.fromEntries(ids.map((id) => [id, true])) }, NO_FILES))
  return { show, scenes, change, select, offers, inserted, files, forgotten }
}

const agentVersion = (elements: object[]): TextSnapshot => ({ kind: "text", contents: drawing(elements), hash: AGENT_HASH })
const filedElements = (written: Written) => (JSON.parse(written.text) as { elements: object[] }).elements

test("a version an agent's drawing call left merges into the open editor without a step its undo takes back, and with no edits of the person's writes nothing", async () => {
  const disk = new Disk()
  const { show, scenes } = await editingAt([BOX])
  touch()
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([MOVED]))
  await settled(() => scenes.length === 1)

  expect(scenes[0].captureUpdate).toBe("NEVER")
  expect(scenes[0].elements).toMatchObject([{ id: BOX.id, x: MOVED.x }])
  await elapse(SAVE_DELAY_MS * 2)
  expect([disk.writes, status(), editorRoot() !== null]).toEqual([[], SAVED, true])
})

test("an element the person deleted and saved comes back when the agent adds one under its id", async () => {
  const disk = new Disk()
  const { show, scenes, change } = await editingAt([BOX])
  change([{ ...BOX, version: 2, isDeleted: true }])
  await elapse(SAVE_DELAY_MS)
  expect(disk.writes).toHaveLength(1)
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  touch()
  show(agentVersion([{ ...BOX, x: MOVED.x, version: 1 }]))
  await settled(() => scenes.length === 1)

  expect(scenes[0].elements).toMatchObject([{ id: BOX.id, x: MOVED.x, version: 1 }])
  await elapse(SAVE_DELAY_MS * 2)
  expect(disk.writes).toHaveLength(1)
})

test("an element the person deleted without a save yet stays deleted beside what the agent added", async () => {
  const disk = new Disk()
  const { show, scenes, change } = await editingAt([BOX])
  change([{ ...BOX, version: 2, isDeleted: true }])
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([BOX, ADDED]))
  await settled(() => scenes.length === 1)

  expect(scenes[0].elements).toMatchObject([{ id: BOX.id, isDeleted: true }, { id: ADDED.id }])
  await elapse(SAVE_DELAY_MS)
  expect(filedElements(disk.writes.at(-1)!)).toMatchObject([{ id: ADDED.id }])
})

test("an agent's image under an id the editor shows other bytes by merges in under an id of its own, and saves so", async () => {
  const disk = new Disk()
  const { show, scenes, files, change } = await editingAt([BOX])
  files[PHOTO.fileId] = { id: PHOTO.fileId, dataURL: PNG_URL }
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show({ kind: "text", contents: drawing([BOX, PHOTO], { files: { [PHOTO.fileId]: { id: PHOTO.fileId, mimeType: "image/png", dataURL: TALL_PNG_URL } } }), hash: AGENT_HASH })
  await settled(() => scenes.length === 1)

  const fileId = (scenes[0].elements[1] as { fileId: string }).fileId
  expect([fileId === PHOTO.fileId, files[fileId]?.dataURL, files[PHOTO.fileId].dataURL]).toEqual([false, TALL_PNG_URL, PNG_URL])
  change([MOVED, scenes[0].elements[1]])
  await elapse(SAVE_DELAY_MS)
  const saved = JSON.parse(disk.writes.at(-1)!.text) as { files: Record<string, { dataURL: string }> }
  expect(saved.files[fileId]?.dataURL).toBe(TALL_PNG_URL)
})

test("an agent's version the page sees after the next turn started still merges in", async () => {
  const disk = new Disk()
  const { show, scenes } = await editingAt([BOX])
  const ended: ChatEvent = { type: "turn-ended", promptId: "p", stopReason: "end_turn", error: null }
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded, ended, { type: "turn-started", promptId: "next" })
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([MOVED]))
  await settled(() => scenes.length === 1)

  expect(scenes[0].elements).toMatchObject([{ id: BOX.id, x: MOVED.x }])
})

test("an agent's version the page sees before the call's answer waits for it, then merges in", async () => {
  const disk = new Disk()
  const { show, scenes } = await editingAt([BOX])
  const opened = editor().initialData
  agent(turnStarted)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([MOVED]))
  await settle()
  expect([editor().initialData === opened, scenes]).toEqual([true, []])

  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  await settled(() => scenes.length === 1)
  expect([editor().initialData === opened, scenes[0].elements]).toMatchObject([true, [{ id: BOX.id, x: MOVED.x }]])
})

test("a file back at a version the agent left, which the editor merged in and saved over, is another writer's, so the edits made since wait for the person's choice", async () => {
  const disk = new Disk()
  const { show, scenes, change } = await editingAt([BOX])
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded, turnEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([MOVED]))
  await settled(() => scenes.length === 1)
  change([{ ...MOVED, version: 3 }])
  await elapse(SAVE_DELAY_MS)
  await settled(() => disk.files.get(NAME) === SAVED_HASH && status() === SAVED)
  show({ kind: "text", contents: drawing([{ ...MOVED, version: 3 }]), hash: SAVED_HASH })
  await settle()

  change([{ ...MOVED, version: 4 }])
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([MOVED]))
  await elapse(SAVE_DELAY_MS)
  await settled(() => conflict() !== null)
  expect([scenes.length, disk.files.get(NAME)]).toEqual([1, AGENT_HASH])
})

test("another program's change an agent's edit that changed nothing then names as its version waits for the person's choice, and the edits never save over it", async () => {
  const disk = new Disk()
  const { show, scenes, change } = await editingAt([BOX])
  change([MOVED])
  disk.files.set(NAME, OUTSIDE_HASH)
  show({ kind: "text", contents: drawing([ADDED]), hash: OUTSIDE_HASH })
  agent(turnStarted, codeStarted, drawingUpdate(OUTSIDE_HASH, NAME, { updated: [] }), codeEnded, turnEnded)
  await elapse(SAVE_DELAY_MS)
  await settled(() => conflict() !== null)

  expect([scenes.length, disk.files.get(NAME)]).toEqual([0, OUTSIDE_HASH])
})

test("a version an agent's call left before the one the editor merged in is another writer's when the file goes back to it", async () => {
  const disk = new Disk()
  const { show, scenes, change } = await editingAt([BOX])
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), drawingUpdate(LATER_HASH, NAME, { index: 1 }), codeEnded, turnEnded)
  disk.files.set(NAME, LATER_HASH)
  show({ kind: "text", contents: drawing([MOVED]), hash: LATER_HASH })
  await settled(() => scenes.length === 1)

  change([{ ...MOVED, version: 3 }])
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([BOX, ADDED]))
  await elapse(SAVE_DELAY_MS)
  await settled(() => conflict() !== null)
  expect([scenes.length, disk.files.get(NAME)]).toEqual([1, AGENT_HASH])
})

test("a version an agent's call left before the editor opened is another writer's when the file goes back to it", async () => {
  new Disk()
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded, turnEnded)
  const { show, scenes } = await editingAt([BOX])
  const opened = editor().initialData
  show(agentVersion([MOVED]))
  await settled(() => editorRoot() !== null && editor().initialData !== opened)
  expect([editor().initialData.elements[0]?.x, scenes]).toEqual([MOVED.x, []])
})

test("another program's change while a turn that writes no drawing runs waits for the turn no longer than a bound, then opens the editor again", async () => {
  new Disk()
  const { show, scenes } = await editingAt([BOX])
  const opened = editor().initialData
  agent(turnStarted)
  show({ kind: "text", contents: drawing([MOVED]), hash: OUTSIDE_HASH })
  await elapse(AGENT_ANSWER_WAIT_MS - 1)
  expect(editor().initialData).toBe(opened)

  await elapse(1)
  await settled(() => editorRoot() !== null && editor().initialData !== opened)
  expect([editor().initialData.elements[0]?.x, scenes]).toEqual([MOVED.x, []])
})

test("an agent call that puts the file back at the version the editor opened merges in too", async () => {
  const disk = new Disk()
  const { show, scenes } = await editingAt([BOX])
  touch()
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([BOX, ADDED]))
  await settled(() => scenes.length === 1)

  agent(turnStarted, codeStarted, drawingUpdate(HASH), codeEnded)
  disk.files.set(NAME, HASH)
  show(snapshot(drawing([BOX])))
  await settled(() => scenes.length === 2)
  expect(scenes[1].elements).toMatchObject([{ id: BOX.id }, { id: ADDED.id, isDeleted: true }])
  await elapse(SAVE_DELAY_MS * 2)
  expect([disk.writes, status(), editorRoot() !== null]).toEqual([[], SAVED, true])
})

test("an agent call that puts the file back at the version the editor opened, after its save landed and before any read showed that save, merges in", async () => {
  const disk = new Disk()
  const { show, scenes, change } = await editingAt([BOX])
  change([MOVED])
  await elapse(SAVE_DELAY_MS)
  await settled(() => disk.files.get(NAME) === SAVED_HASH && status() === SAVED)
  agent(turnStarted, codeStarted, drawingUpdate(HASH), codeEnded)
  disk.files.set(NAME, HASH)
  show(snapshot(drawing([BOX])))
  await settled(() => scenes.length === 1)

  expect(scenes[0].elements).toMatchObject([{ id: BOX.id, x: BOX.x }])
})

test("a read that finds the file back at the version the editor opened after its save landed reads the file again, and merges the agent's version once that read finds it too", async () => {
  const disk = new Disk()
  let rereads = 0
  const { show, scenes, change } = await editingAt([BOX], async () => rereads++)
  change([MOVED])
  await elapse(SAVE_DELAY_MS)
  await settled(() => disk.files.get(NAME) === SAVED_HASH && status() === SAVED)
  agent(turnStarted, codeStarted, drawingUpdate(HASH), codeEnded)
  disk.files.set(NAME, HASH)
  show(snapshot(drawing([BOX])))
  await settle()
  expect([rereads, scenes]).toEqual([1, []])

  show(snapshot(drawing([BOX])))
  await settled(() => scenes.length === 1)
  expect([rereads, scenes[0].elements]).toMatchObject([1, [{ id: BOX.id, x: BOX.x }]])
})

test("the person's edits merge with the agent's version, its additions and its deletions, which the person's undo and redo then leave alone, and save over it", async () => {
  const disk = new Disk()
  const { show, scenes, change, forgotten } = await editingAt([BOX, NOTE])
  change([MOVED, NOTE])
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([BOX, ADDED]))
  await settled(() => scenes.length === 1)
  await elapse(SAVE_DELAY_MS)

  expect(forgotten).toEqual([[ADDED.id, NOTE.id].sort()])
  expect(disk.writes.map(({ base }) => base)).toEqual([AGENT_HASH])
  expect(filedElements(disk.writes[0])).toMatchObject([{ id: BOX.id, x: MOVED.x }, { id: ADDED.id }])
})

test("an element the person and the agent both deleted stays out of the person's undo and redo, beside the person's other edits", async () => {
  const disk = new Disk()
  const { show, scenes, change, forgotten } = await editingAt([BOX, NOTE])
  change([MOVED, { ...NOTE, version: 2, isDeleted: true }])
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([BOX]))
  await settled(() => scenes.length === 1)

  expect(forgotten).toEqual([[NOTE.id]])
})

test("while an agent's drawing call writes the file, the editor saves its edits at once and only shows the drawing, with a Stop that stops the turn", async () => {
  const disk = new Disk()
  const stop = jest.fn()
  act(() => store.setState({ stop }))
  const { change } = await editingAt([BOX])
  change([MOVED])
  agent(turnStarted, codeStarted, drawingUpdate())
  await settle()

  expect([status(), editor().viewModeEnabled]).toEqual([AGENT_EDITING, true])
  expect(disk.writes, "the edit reaches the file before the call reads it").toEqual([{ path: NAME, base: HASH, text: savedText([MOVED]) }])
  await act(async () => button(STOP).click())
  expect(stop).toHaveBeenCalledWith(SESSION)
  agent(turnStarted, codeStarted, drawingUpdate(), codeEnded)
  await settle()
  expect([status(), editor().viewModeEnabled, buttons().includes(STOP)]).toEqual([SAVED, undefined, false])
})

test("while an agent's drawing call writes the file, an image dropped on the editor is refused, and one dropped before goes in", async () => {
  new Disk()
  const { inserted } = await editingAt([BOX])
  const dropImage = () => {
    const drop = new Event("drop", { bubbles: true, cancelable: true })
    Object.defineProperty(drop, "dataTransfer", { value: { files: [new File([PNG_BYTES], "photo.png", { type: "image/png" })] } })
    editorRoot()!.dispatchEvent(drop)
  }
  dropImage()
  agent(turnStarted, codeStarted, drawingUpdate())
  const shown = toastsFromNow()
  dropImage()
  await settle()

  expect(inserted).toHaveLength(1)
  expect(shown()).toMatchObject([{ type: "error", title: DROP_WHILE_AGENT_EDITS }])
})

test("a drawing call that names a link to the file holds the editor once the server tells where the link leads", async () => {
  new Disk()
  await editingAt([BOX])
  agent(turnStarted, codeStarted, drawingUpdate(undefined, LINKED_NAME))
  await settle()
  expect(editor().viewModeEnabled).toBeUndefined()

  const named = `${PROJECT}/${LINKED_NAME}`
  await act(() => saveEditors(SELF_NODE, [FILE_PATH, named], { named, file: FILE_PATH }))
  expect([status(), editor().viewModeEnabled]).toEqual([AGENT_EDITING, true])
})

test("an agent call about to work on the file has the editor save its edits, and hears once the save ended", async () => {
  const disk = new Disk()
  const { change } = await editingAt([BOX])
  change([MOVED])
  const release = disk.holdWrites()
  let saved = false
  const saving = saveEditors(SELF_NODE, [FILE_PATH]).then(() => (saved = true))
  await settle()

  expect([disk.writes, saved]).toEqual([[{ path: NAME, base: HASH, text: savedText([MOVED]) }], false])
  release()
  await act(() => saving)
  await saveEditors(SELF_NODE, [`${PROJECT}/other.excalidraw`])
  expect(disk.writes).toHaveLength(1)
})

test("while an agent's drawing call writes the file, a save the file refused shows beside Agent is editing", async () => {
  const disk = new Disk()
  const { change } = await editingAt([BOX])
  disk.files.set(NAME, OUTSIDE_HASH)
  change([MOVED])
  agent(turnStarted, codeStarted, drawingUpdate())
  await settle()

  expect(status()).toBe(`${AGENT_EDITING}. ${NOT_SAVED}`)
})

test("an agent's version that no longer opens as a picture to edit closes the editor, which says why and keeps the edits the file did not take", async () => {
  const disk = new Disk()
  const { show, change } = await editingAt([BOX])
  change([MOVED])
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion([BOX, BOUND_ARROW]))
  await settled(() => editorRoot() === null && kept() !== null)

  expect(status()).toBe(readOnlyText([OTHER_BINDINGS]))
  expect(disk.writes.map(({ base }) => base)).toEqual([HASH])
})

test("an agent's version that would merge with the person's edits into a drawing that no longer opens to edit opens instead, and the edits are kept", async () => {
  const disk = new Disk()
  const shown = toastsFromNow()
  const labelled = (id: string) => [{ ...BOX, boundElements: [{ id, type: "text" }], version: 2 }, { id, type: "text", x: 40, y: 20, width: 8, height: 25, text: "a", fontSize: 20, lineHeight: 1.25, containerId: BOX.id }]
  const { show, scenes, change } = await editingAt([BOX])
  change(labelled("mine"))
  agent(turnStarted, codeStarted, drawingUpdate(AGENT_HASH), codeEnded)
  disk.files.set(NAME, AGENT_HASH)
  show(agentVersion(labelled("theirs")))
  await settled(() => kept() !== null && editorRoot() !== null)

  expect([scenes, disk.writes, editor().initialData.elements.map(({ id }) => id)]).toEqual([[], [], [BOX.id, "theirs"]])
  expect(keptDrawings.all()).toMatchObject([{ text: savedText(labelled("mine")) }])
  expect(kept()!.textContent).toContain(MERGE_REFUSED)
  expect(shown()).toMatchObject([{ type: "error", title: editsKept(NAME), description: MERGE_REFUSED }])
})

test("an editor holding nothing unsaved opens again on the version another program writes", async () => {
  new Disk()
  const { show } = await editingAt([BOX])
  show({ kind: "text", contents: drawing([MOVED]), hash: OUTSIDE_HASH })
  await settled(() => editor().initialData.elements[0]?.x === MOVED.x)

  expect([editorRoot() !== null, status()]).toEqual([true, SAVED])
})

test("an editor whose save the file showed opens again when another program puts back the version it opened", async () => {
  const disk = new Disk()
  const { show, change } = await editingAt([BOX])
  change([MOVED])
  await elapse(SAVE_DELAY_MS)
  expect(disk.writes).toHaveLength(1)
  show({ kind: "text", contents: drawing([MOVED]), hash: SAVED_HASH })
  await settle()
  const opened = editor().initialData

  show(snapshot(drawing([BOX])))
  await settled(() => editorRoot() !== null && editor().initialData !== opened)
  expect([editor().initialData.elements[0]?.x, status()]).toEqual([BOX.x, SAVED])
})

const attached = () => store.getState().drafts[SESSION]?.attachments ?? []
const drawnIds = () => shownDrawings.pictures.at(-1)!.data.elements.map(({ id }) => id)

test("Add to session saves the editor's edits, then adds a picture of the drawing and a block that names its file", async () => {
  listTarget(store, SESSION)
  const disk = new Disk()
  const { change } = await editingAt([BOX, NOTE])
  change([MOVED, NOTE])
  await act(async () => button(ADD_TO_TARGET).click())
  await settled(() => attached().length === 2)

  expect(disk.writes.map(({ base }) => base)).toEqual([HASH])
  expect(attached()).toMatchObject([
    { kind: "image", name: `${NAME}.png`, mimeType: "image/png" },
    { kind: "text", name: NAME, text: drawingBlock(FILE_PATH) },
  ])
  expect(shownDrawings.pictures.at(-1)!.data.elements).toMatchObject([{ id: BOX.id, x: MOVED.x }, { id: NOTE.id }])
})

test("the menu of the drawing's tab saves the editor's edits, then draws the picture and block the toolbar adds", async () => {
  const disk = new Disk()
  const { change } = await editingAt([BOX, NOTE])
  change([MOVED, NOTE])
  const made = await act(async () => tabAttacher(TAB)!())

  expect(disk.writes.map(({ base }) => base)).toEqual([HASH])
  expect(made).toMatchObject({ attachments: [{ kind: "image", name: `${NAME}.png` }, { kind: "text", name: NAME, text: drawingBlock(FILE_PATH) }] })
  expect(shownDrawings.pictures.at(-1)!.data.elements).toMatchObject([{ id: BOX.id, x: MOVED.x }, { id: NOTE.id }])
})

test("Add selection adds a picture of only the selected elements and a block that names each by id", async () => {
  listTarget(store, SESSION)
  new Disk()
  const { select } = await editingAt([BOX, NOTE])
  expect(button(ADD_SELECTION).disabled, "nothing is selected yet").toBe(true)
  select(NOTE.id)
  await act(async () => button(ADD_SELECTION).click())
  await settled(() => attached().length === 2)

  expect(attached()).toMatchObject([
    { kind: "image", name: `${selectionName(NAME)}.png` },
    { kind: "text", name: selectionName(NAME), text: selectionBlock(FILE_PATH, [NOTE]) },
  ])
  expect(drawnIds()).toEqual([NOTE.id])
})

test("the context menu of selected elements offers to add them to the session", async () => {
  listTarget(store, SESSION)
  new Disk()
  const { offers } = await editingAt([BOX, NOTE])
  const offer = offers.at(-1)!
  expect(offer.label).toBe(ADD_SELECTION)
  await act(async () => offer.take([BOX.id]))
  await settled(() => attached().length === 2)

  expect(attached()[1]).toMatchObject({ text: selectionBlock(FILE_PATH, [BOX]) })
  expect(drawnIds()).toEqual([BOX.id])
})

test("a selection whose one id holds a comma draws apart from the selection of the ids it joins", async () => {
  listTarget(store, SESSION)
  new Disk()
  const [first, second, joined] = [{ ...BOX, id: "a" }, { ...NOTE, id: "b" }, { ...ADDED, id: "a,b" }]
  const { offers } = await editingAt([first, second, joined])
  await act(async () => offers.at(-1)!.take([joined.id]))
  await settled(() => attached().length === 2)
  await act(async () => offers.at(-1)!.take([first.id, second.id]))
  await settled(() => attached().length === 4)

  expect(drawnIds()).toEqual([first.id, second.id])
})

test("without a session to add to, the toolbar opens the picker, and the context menu still offers the selection", async () => {
  new Disk()
  const { offers } = await editingAt([BOX])
  await act(async () => button(addToLabel(null)).click())

  expect(document.querySelector(`[aria-label="${PICKER_TITLE}"]`)).not.toBeNull()
  expect(offers.at(-1)?.label).toBe(ADD_SELECTION)
})

test("an edit the file refuses keeps Add to session from adding a drawing the agent would not read", async () => {
  listTarget(store, SESSION)
  const disk = new Disk()
  const shown = toastsFromNow()
  const { change } = await editingAt([BOX])
  disk.files.set(NAME, OUTSIDE_HASH)
  change([MOVED])
  await act(async () => button(ADD_TO_TARGET).click())
  await settled(() => shown().length > 0)

  expect(attached()).toEqual([])
  expect(shown()).toMatchObject([{ type: "error", title: `${NOT_ATTACHED}: ${unsavedReason(NAME, new Refused(STALE, PRECONDITION_FAILED))}` }])
})

const DECK_TEXT = drawing([
  { id: "d1", type: "frame", name: "1", x: 0, y: 0, width: 100, height: 100 },
  { id: "d2", type: "frame", name: "2", x: 200, y: 0, width: 100, height: 100 },
  { ...BOX, id: "later", x: 210, y: 10, width: 20, height: 20, frameId: "d2", customData: { slide: { step: 1 } } },
])
const presentCaption = () => document.querySelector('[data-testid="slide-caption"]')?.textContent
const presentStep = () => document.querySelector('[data-testid="slide-step"]')?.textContent ?? null

async function pressKey(key: string) {
  await act(async () => {
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))
  })
}

/** Lets the place Present settles at reach the address and the page's memory. */
async function presentSettled(move: () => Promise<void>) {
  jest.useFakeTimers()
  await move()
  await act(async () => jest.advanceTimersByTime(PLACE_WRITE_MS))
  jest.useRealTimers()
}

test("a Files tab's address that presents its drawing opens Present at the slide and step it names, follows Present's moves, and leaving drops it", async () => {
  router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=files&file=${NAME}&present=1&slide=2&step=1`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(inApp(<DrawingViewer item={FILE_ITEM} snapshot={snapshot(DECK_TEXT)} editable={false} tab="tab" />)))
  await settled(() => presentCaption() !== undefined)
  expect([presentCaption(), presentStep()]).toEqual(["2 / 2 2", stepPosition(1, 1)])

  await presentSettled(() => pressKey("ArrowLeft"))
  await settled(() => router.state.location.search.step === 0)
  expect(router.state.location.search).toMatchObject({ panel: "files", file: NAME, present: 1, slide: 2, step: 0 })

  await act(async () => document.querySelector<HTMLButtonElement>(`button[aria-label="${LEAVE_PRESENTING}"]`)!.click())
  await settled(() => router.state.location.search.present === undefined)
  expect([presentCaption(), router.state.location.search.file]).toEqual([undefined, undefined])
})

test("going back through the page's history moves the open Present to the place each entry names, and an entry that does not present closes it", async () => {
  const at = (slide: number) => `/sessions/${SESSION}?panel=files&file=${NAME}&present=1&slide=${slide}`
  router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=files`, at(1), at(2)], initialIndex: 2 }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(inApp(<DrawingViewer item={FILE_ITEM} snapshot={snapshot(DECK_TEXT)} editable={false} tab="tab" />)))
  await settled(() => presentCaption() !== undefined)
  expect(presentCaption()).toBe("2 / 2 2")
  const back = () =>
    act(async () => {
      router.history.back()
      await router.load()
    })
  await back()
  await settled(() => presentCaption() === "1 / 2 1")
  await back()
  await settled(() => presentCaption() === undefined)
})

test("a move not yet in the address stays out of the entry going back or forward reaches, even one naming the same slide, which Present shows", async () => {
  const first = `/sessions/${SESSION}?panel=files&file=${NAME}&present=1&slide=1`
  router = appRouter(createMemoryHistory({ initialEntries: [first, first], initialIndex: 1 }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(inApp(<DrawingViewer item={FILE_ITEM} snapshot={snapshot(DECK_TEXT)} editable={false} tab="tab" />)))
  await settled(() => presentCaption() !== undefined)
  for (const travel of [() => router.history.back(), () => router.history.forward()]) {
    await presentSettled(async () => {
      await pressKey("ArrowDown")
      expect(presentCaption()).toBe("2 / 2 2")
      await act(async () => {
        travel()
        await router.load()
      })
    })
    expect([presentCaption(), router.state.location.search.slide]).toEqual(["1 / 2 1", 1])
  }
})

test("an address that moves away and back before Present settles takes Present back to where it started", async () => {
  const at = (slide: number) => `/sessions/${SESSION}?panel=files&file=${NAME}&present=1&slide=${slide}&step=0`
  router = appRouter(createMemoryHistory({ initialEntries: [at(1)] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(inApp(<DrawingViewer item={FILE_ITEM} snapshot={snapshot(DECK_TEXT)} editable={false} tab="tab" />)))
  await settled(() => presentCaption() !== undefined)
  const address = (slide: number) =>
    act(async () => {
      router.history.replace(at(slide))
      await router.load()
    })
  await presentSettled(async () => {
    await address(2)
    expect(presentCaption()).toBe("2 / 2 2")
    await address(1)
  })
  expect([presentCaption(), router.state.location.search.slide]).toEqual(["1 / 2 1", 1])
})

test("Present in a Files tab of another worktree than the address's writes no place into the address and offers no presenter view", async () => {
  const placeIn = (worktree: string) => store.setState({ projectTree: [{ id: "app", root: PROJECT, name: "app", worktrees: [{ id: worktree, root: PROJECT, branch: "main", main: true, sessions: [] }], sessions: [] }] })
  act(() => {
    placeIn("w2")
    store.setState({ sessions: { [SESSION]: emptySession(SESSION, PROJECT) } })
  })
  router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=files`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  act(() => root.render(inApp(<DrawingViewer item={FILE_ITEM} snapshot={snapshot(DECK_TEXT)} editable={false} tab="tab" />)))
  await settled(() => buttons().includes(PRESENT))
  await act(async () => button(PRESENT).click())
  await settled(() => presentCaption() !== undefined)
  await presentSettled(() => pressKey("ArrowDown"))
  expect([presentCaption(), router.state.location.search.file, router.state.location.search.present, buttons().includes(PRESENTER)]).toEqual(["2 / 2 2", undefined, undefined, false])
  act(() => placeIn("w1"))
  expect(buttons().includes(PRESENTER), "in the address's worktree").toBe(true)
})

test("Present opens a drawing at the slide it last left", async () => {
  localStorage.removeItem(PLACES_KEY)
  mount(FILE_ITEM, snapshot(DECK_TEXT), false)
  await act(async () => button(PRESENT).click())
  await settled(() => presentCaption() !== undefined)
  await pressKey("End")
  await pressKey("Escape")
  expect(presentCaption()).toBeUndefined()

  await act(async () => button(PRESENT).click())
  await settled(() => presentCaption() !== undefined)
  expect([presentCaption(), presentStep()]).toEqual(["2 / 2 2", stepPosition(0, 1)])
  localStorage.removeItem(PLACES_KEY)
})
