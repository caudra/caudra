import { afterEach, expect, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { setTheme } from "#web/components/theme"
import { appRouter } from "#web/router"
import { BROKEN_PNG_URL, resetShownDrawings, shownDrawings, STAND_IN_PNG } from "#web/test/excalidraw"
import { toastsFromNow } from "#web/test/toasts"
import { emptySession } from "@/chat/reducer"
import { NO_USAGE } from "@/chat/turns"
import type { ChatItem } from "@/chat/types"
import { MAX_IMAGE_BYTES } from "@/composer/draft"
import { DRAWING_LIMITS } from "@/drawing/limits"
import { leftOutText, OTHER_FILL } from "@/drawing/scene"
import { previewText } from "@/media/sheet"
import type { SheetMedia } from "@/media/model"
import { SESSION_FIELD } from "@/media/source"
import type { Project } from "@/projects/api"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { testNodeId } from "@/test/ids"
import { UNTITLED } from "@/sessions/send-to"
import { MORE_ACTIONS, SAVE_TO_PROJECT, tooLargeToSave } from "./artifact-actions"
import { NONE_MATCH, ONLY_VIEWED, SEARCH_ARTIFACTS, SHOW_VIEWED } from "./artifact-gallery"
import ArtifactsPanel, { ALL_ARTIFACTS, FULLSCREEN, SHOW_LATEST } from "./artifacts-panel"
import { ATTACHED_SIDE } from "./drawing-render"
import { notDrawn, pictureNote } from "./drawing-words"
import { images } from "./image-store"

const SESSION = "session-1"
const ADD_TO_SESSION = `Add to ${UNTITLED}`
const TURN = "turn:1"
const REPORT = "Build report"
const [FIRST, SECOND, THIRD] = ["a", "b", "c"].map((digit) => digit.repeat(64))
const SETTLE_TIMEOUT_MS = 2000
const ROOT = "/project"
const WORKTREE = "w1"
const BOOK: SheetMedia = {
  kind: "sheet",
  title: "budget.xlsx",
  source: { type: "media", sha256: FIRST, bytes: 1 },
  path: `${ROOT}/budget.xlsx`,
  preview: { sheet: "Q1", range: "A1:B1", rows: [["Item", "Cost"]] }
}
const PROJECT: Project = { id: "p1", root: ROOT, name: "project", sessions: [], worktrees: [{ id: WORKTREE, root: ROOT, branch: "main", main: true, sessions: [] }] }
const FILE_ROUTE = `/api/n/self/worktrees/${WORKTREE}/sheet?path=budget.xlsx`
const DRAWING = "flow.excalidraw"
/** The bytes a PNG of a photo holds for each pixel, which does not compress. */
const PHOTO_PIXEL_BYTES = 4
/** The most a project copy of anything but a drawing holds. */
const FILE_BYTES = 8 * 1024 * 1024
const SAVE_DIALOG = "Pick where a copy"
const PAGE_CHOICE = `&artifact=page:${encodeURIComponent(REPORT)}`
const BOOK_CHOICE = `&artifact=sheet:${encodeURIComponent(BOOK.path!)}`
const DRAWING_CHOICE = `&artifact=drawing:${encodeURIComponent(`${ROOT}/${DRAWING}`)}`

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []
const realFetch = globalThis.fetch

afterEach(() => {
  globalThis.fetch = realFetch
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  resetShownDrawings()
  images.clear()
  setTheme("system")
})

function tool(key: string, output: unknown): ChatItem {
  return { type: "tool", key, id: key, early: null, call: { structured: { output } } } as unknown as ChatItem
}

const page = (key: string, title: string, sha256: string) => tool(key, { HtmlRender: { title, media: { sha256, bytes: 1 }, bytes: 1 } })
const viewedImage = (key: string, sha256: string) => tool(key, { Image: { source: { type: "media", media_type: "image/png", sha256, bytes: 1 }, text: "shot.png" } })
const ITEMS = [
  page("1", REPORT, FIRST),
  tool("2", { SavedImage: { path: `${ROOT}/chart.png`, text: "Chart", media: { sha256: SECOND, bytes: 1 } } }),
  page("3", REPORT, THIRD)
]

/** Makes `items` the session's one finished turn. */
function showItems(store: AppStore, items: ChatItem[]) {
  store.setState({
    sessions: {
      [SESSION]: {
        ...emptySession(SESSION, ROOT),
        entities: Object.fromEntries(items.map((item) => [item.key, item])),
        turns: {
          order: [TURN],
          byId: { [TURN]: { id: TURN, prompt: null, items: items.map((item) => item.key), state: "finished", startedAt: null, endedAt: null, usage: NO_USAGE } },
          owner: {},
          revs: {},
          minted: 0
        }
      }
    }
  })
}

function sheetCall(key: string, sha256: string): ChatItem {
  return tool(key, { Sheet: { action: "set", path: BOOK.path, media: { sha256, bytes: 1 }, sheets: ["Q1"], preview: BOOK.preview, text: "" } })
}

async function mount(search: string, items = ITEMS, requests: string[] = []) {
  globalThis.fetch = ((input: string) => {
    requests.push(input)
    return new Promise(() => undefined)
  }) as unknown as typeof fetch
  const store: AppStore = createAppStore({
    fetch: () => new Promise(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined
  })
  store.setState({ connection: "online", projectTree: [PROJECT] })
  showItems(store, items)
  const router = appRouter(createMemoryHistory({ initialEntries: [`/sessions/${SESSION}?panel=preview${search}`] }))
  await router.load()
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <ArtifactsPanel />
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  return { router, store }
}

const version = () => document.querySelector<HTMLSelectElement>('select[aria-label="Version"]')
const buttonNamed = (name: string) =>
  [...document.querySelectorAll<HTMLElement>('button, [role="menuitem"]')].find((button) => button.textContent?.includes(name) || button.getAttribute("aria-label") === name)
const titles = () => [...document.querySelectorAll('ul[aria-label="Artifacts"] button')].map((tile) => tile.textContent)
const position = () => document.querySelector('[data-testid="media-position"]')?.textContent

async function click(name: string) {
  await act(async () => buttonNamed(name)!.click())
}

async function press(target: Element, key: string) {
  await act(async () => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })))
}

async function type(input: HTMLInputElement, text: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text)
    input.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

async function openMenu() {
  await press(buttonNamed(MORE_ACTIONS)!, "Enter")
}

async function settled(check: () => boolean) {
  const deadline = Date.now() + SETTLE_TIMEOUT_MS
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out")
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
  }
}

test("a hash link probes again on its new holder even when the checkout is unchanged", async () => {
  const requests: string[] = []
  const { store } = await mount(`&media=${FIRST}`, [], requests)
  const node = testNodeId("other")
  await act(async () => store.setState(({ sessions }) => ({ sessions: { [SESSION]: { ...sessions[SESSION], node } } })))
  expect(requests).toEqual([
    `/api/n/self/media/${FIRST}?in_session=${SESSION}`,
    `/api/n/${node}/media/${FIRST}?in_session=${SESSION}&session=${SESSION}`
  ])
})

test("the panel lands on what the agent made, the artifact changed last first", async () => {
  const { router } = await mount("")
  expect(titles()).toEqual([`${REPORT}Page · 2 versions`, "ChartImage"])
  await click("ChartImage")
  await settled(() => position() === "2 / 2")
  expect(router.state.location.search).toMatchObject({ artifact: `media:${SECOND}` })
  await click(ALL_ARTIFACTS)
  await settled(() => titles().length === 2)
  expect(document.activeElement?.textContent).toContain("Chart")
})

test("an artifact opens at its latest version, with what can be done with it", async () => {
  await mount(PAGE_CHOICE)
  expect(version()?.value).toBe("1")
  expect([...version()!.options].map((option) => option.text)).toEqual(["Version 1", "Version 2 (latest)"])
  expect(buttonNamed(ADD_TO_SESSION)).toBeDefined()
  expect(buttonNamed(SHOW_LATEST)).toBeUndefined()
  await openMenu()
  expect(buttonNamed(SAVE_TO_PROJECT)).toBeDefined()
})

test("a session of viewed files alone says so and offers them", async () => {
  await mount("", [viewedImage("1", FIRST)])
  expect(titles()).toEqual([])
  expect(document.body.textContent).toContain(ONLY_VIEWED)
  await click(SHOW_VIEWED)
  expect(titles()).toEqual(["shot.pngImage"])
})

test("the filter outlasts an artifact, and previous and next keep to what it shows", async () => {
  await mount("", [...ITEMS, viewedImage("4", FIRST)])
  await click("ChartImage")
  await settled(() => position() === "2 / 2")
  await click(ALL_ARTIFACTS)
  await settled(() => titles().length === 2)
  await click("Viewed")
  await click("Made")
  expect(titles()).toEqual(["shot.pngImage"])
  await click("shot.png")
  await settled(() => titles().length === 0)
  expect(position()).toBeUndefined()
  await click(ALL_ARTIFACTS)
  await settled(() => titles().length > 0)
  expect(titles()).toEqual(["shot.pngImage"])
})

test("many artifacts can be searched by title", async () => {
  await mount("", Array.from({ length: 13 }, (_, index) => page(`p${index}`, `Page ${index}`, index.toString(16).repeat(64))))
  const search = document.querySelector<HTMLInputElement>(`input[aria-label="${SEARCH_ARTIFACTS}"]`)!
  await type(search, "page 12")
  expect(titles()).toEqual(["Page 12Page"])
  await type(search, "nothing")
  expect(document.body.textContent).toContain(NONE_MATCH)
})

test("fullscreen turns to other artifacts with the arrow keys, but not from a field, and closes on the last one shown", async () => {
  const { router } = await mount(PAGE_CHOICE)
  await click(FULLSCREEN)
  const dialog = () => document.querySelector<HTMLElement>('[role="dialog"]')
  await settled(() => dialog() !== null)
  await press(dialog()!, "ArrowRight")
  await settled(() => router.state.location.search.artifact === `media:${SECOND}`)
  expect(dialog()!.querySelector('[data-testid="media-position"]')?.textContent).toBe("2 / 2")
  await press(dialog()!, "Home")
  await settled(() => router.state.location.search.artifact === `page:${REPORT}`)
  await press(dialog()!.querySelector("select")!, "ArrowRight")
  expect(router.state.location.search.artifact).toBe(`page:${REPORT}`)
  await press(dialog()!, "End")
  await settled(() => router.state.location.search.artifact === `media:${SECOND}`)
  await click("Close media")
  await settled(() => dialog() === null)
  expect(position()).toBe("2 / 2")
})

test("a chat card's hash pins its version until Show latest", async () => {
  const { router } = await mount(`&media=${FIRST}`)
  expect(version()?.value).toBe("0")
  await click(SHOW_LATEST)
  await settled(() => version()?.value === "1")
  expect(router.state.location.search).toMatchObject({ artifact: `page:${REPORT}` })
  expect(router.state.location.search).not.toHaveProperty("media")
})

test("a version picked from the menu stays picked when a later version holds the same bytes", async () => {
  const { router } = await mount(BOOK_CHOICE, [sheetCall("1", FIRST), sheetCall("2", SECOND), sheetCall("3", FIRST)])
  await act(async () => {
    version()!.value = "0"
    version()!.dispatchEvent(new Event("change", { bubbles: true }))
  })
  await settled(() => router.state.location.search.media === FIRST)

  expect(version()?.value).toBe("0")
  expect(router.state.location.search).toMatchObject({ artifact: `sheet:${BOOK.path}`, origin: "1" })
})

test("a workbook attaches the cells its call left, as text", async () => {
  const { store } = await mount(BOOK_CHOICE, [sheetCall("1", FIRST)])
  await click(ADD_TO_SESSION)

  expect(store.getState().drafts[SESSION]?.attachments).toMatchObject([{ kind: "text", name: BOOK.title, text: previewText(BOOK) }])
  await openMenu()
  expect(buttonNamed(SAVE_TO_PROJECT)).toBeUndefined()
})

const drawingCall = () => tool("1", { Drawing: { action: "add", path: `${ROOT}/${DRAWING}`, media: { sha256: FIRST, bytes: 1 }, text: "" } })

test.each<[string, string, () => ChatItem, number, string | null]>([
  ["a drawing over the bound of other files", DRAWING_CHOICE, drawingCall, FILE_BYTES + 1, null],
  ["a drawing over its own bound", DRAWING_CHOICE, drawingCall, DRAWING_LIMITS.bytes + 1, tooLargeToSave("drawing")],
  ["a page over the bound of other files", PAGE_CHOICE, () => ITEMS[0], FILE_BYTES + 1, tooLargeToSave("html")]
])("Save to project on %s", async (_name, choice, item, bytes, refusal) => {
  const shown = toastsFromNow()
  await mount(choice, [item()])
  globalThis.fetch = (async () => new Response(new Uint8Array(bytes))) as unknown as typeof fetch
  await openMenu()
  await click(SAVE_TO_PROJECT)
  await settled(() => shown().length > 0 || document.body.textContent!.includes(SAVE_DIALOG))

  expect(shown()).toMatchObject(refusal === null ? [] : [{ type: "error", title: refusal }])
})

/** Attaches the drawing whose file holds `elements` and `files` from a page in the dark theme, and
 * gives what the draft then holds and the pictures drawn in the drawing's own colours. */
async function attached(elements: object[], files: object = {}) {
  setTheme("dark")
  const { store } = await mount(DRAWING_CHOICE, [drawingCall()])
  globalThis.fetch = (async () => Response.json({ type: "excalidraw", version: 2, elements, files })) as unknown as typeof fetch
  await click(ADD_TO_SESSION)
  const attachments = () => store.getState().drafts[SESSION]?.attachments ?? []
  await settled(() => attachments().length > 0)
  return { attachments: attachments(), pictures: shownDrawings.pictures.filter(({ config }) => config.theme === "light") }
}

test("a drawing attaches a picture of the version shown in its own colours, as a PNG, never enlarged", async () => {
  const box = { id: "box", type: "rectangle", width: 100, height: 60 }
  const { attachments, pictures } = await attached([box])

  expect(attachments).toMatchObject([{ kind: "image", name: `${DRAWING}.png`, mimeType: "image/png", data: btoa(String.fromCharCode(...STAND_IN_PNG)) }])
  expect(pictures.map(({ config }) => config.scale(box.width, box.height))).toEqual([1])
})

test("a drawing whose picture is over the bytes an image may hold attaches drawn smaller", async () => {
  shownDrawings.pixelBytes = PHOTO_PIXEL_BYTES
  const [width, height] = [3000, 2000]
  const { attachments, pictures } = await attached([{ id: "photo-sized", type: "rectangle", width, height }])

  expect(pictures.map(({ config }) => Math.round(width * config.scale(width, height)))).toEqual([ATTACHED_SIDE, Math.floor(ATTACHED_SIDE * Math.SQRT1_2)])
  expect(attachments[0].size).toBeLessThanOrEqual(MAX_IMAGE_BYTES)
})

test("a drawing attaches with a note on what its picture shows as empty boxes or plain frames, which the user reads too", async () => {
  const shown = toastsFromNow()
  const { attachments } = await attached([
    { id: "page", type: "embeddable", width: 100, height: 60, link: "https://example.com" },
    { id: "ai", type: "magicframe", width: 100, height: 60 }
  ])
  const note = pictureNote([leftOutText("embeds", 1), leftOutText("aiFrames", 1)])

  expect(attachments).toMatchObject([{ kind: "image", note }])
  expect(shown()).toMatchObject([{ type: "success", description: note }])
})

test("a drawing's attach note counts the images this browser could not decode, as its picture left them out", async () => {
  const photo = { id: "photo", type: "image", width: 100, height: 60, fileId: "photo" }
  const { attachments } = await attached([photo], { photo: { id: "photo", mimeType: "image/png", dataURL: BROKEN_PNG_URL } })

  expect(attachments).toMatchObject([{ kind: "image", note: pictureNote([leftOutText("unread", 1)]) }])
})

test("a drawing that does not draw says why it attaches nothing", async () => {
  const shown = toastsFromNow()
  await mount(DRAWING_CHOICE, [drawingCall()])
  globalThis.fetch = (async () => Response.json({ type: "excalidraw", version: 2, elements: [{ id: "dots", type: "rectangle", width: 100, height: 60, fillStyle: "dots" }] })) as unknown as typeof fetch
  await click(ADD_TO_SESSION)
  await settled(() => shown().length > 0)

  expect(shown()).toMatchObject([{ type: "error", title: notDrawn(`element "dots" ${OTHER_FILL}`) }])
})

test.each<[string, string, string]>([
  ["latest version opens its file in the session's worktree", BOOK_CHOICE, FILE_ROUTE],
  ["pinned version opens the version its call stored", `&media=${FIRST}`, `/api/n/self/media/${FIRST}/sheet?${SESSION_FIELD}=${SESSION}`]
])("a workbook's %s", async (_name, search, workbook) => {
  const requests: string[] = []
  await mount(search, [sheetCall("1", FIRST), sheetCall("2", SECOND)], requests)
  const sheets = () => requests.filter((request) => request.includes("/sheet"))
  await settled(() => sheets().length > 0)

  expect(sheets()).toEqual([workbook])
})

test("a chat card's workbook offers Show latest at its only version, which opens the file on disk", async () => {
  const requests: string[] = []
  const { router } = await mount(`&media=${FIRST}`, [sheetCall("1", FIRST)], requests)
  await click(SHOW_LATEST)
  await settled(() => requests.includes(FILE_ROUTE))

  expect(router.state.location.search).not.toHaveProperty("media")
})

test("the next version of the workbook the panel follows goes to the view already open", async () => {
  const { store } = await mount(BOOK_CHOICE, [sheetCall("1", FIRST)])
  const viewer = () => document.querySelector('[data-testid="sheet-viewer"]')
  await settled(() => viewer() !== null)
  const opened = viewer()

  await act(async () => showItems(store, [sheetCall("1", FIRST), sheetCall("2", SECOND)]))

  expect(viewer() === opened).toBe(true)
})
