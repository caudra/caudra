import { expect, test, type BrowserContext, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdir, readFile, stat, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { crc32 } from "node:zlib"

import { MAX_IMAGE_BYTES } from "../client/src/composer/draft"
import { leftOutText, OTHER_BINDINGS, TOO_COMPLEX, UNACCEPTED, UNKNOWN_TYPES } from "../client/src/drawing/scene"
import type { WorkPart } from "../client/src/drawing/work"
import { drawingBlock, selectionBlock } from "../client/src/drawing/selection"
import { OFFERED_ITEM } from "../scripts/excalidraw-lockdown"
import { ADD_SELECTION, ADD_SLIDE, ADD_TO_CHAT, COUNTDOWN_MINUTES, DRAW, DROP_REFUSED, EDIT_NOTES, KEEP_INK, EXPORT_HANDOUT, EXPORT_PDF, LEAVE_PRESENTING, NOTES, PRESENT, PRESENTER, REDO_INK, RIVAL_PRESENTER, SAVE_MY_NOTES, SAVE_NOTES, STEP_SCRUBBER, UNDO_INK, USE_THEIR_NOTES, IMAGE_REFUSED, IMAGE_TOO_HEAVY, IMAGE_UNREADABLE, imageTooLarge, readOnlyText, shownAsText, slidePosition, stepPosition, STORED_VERSION, UNFILED_IMAGE } from "../src/media/drawing-words"
import { AGENT_EDITING, RELOAD, SAVED, STOP } from "../src/media/sheet-words"
import { CALL_CHANGES } from "../src/media/summary-words"
import { EDITOR_SAVE } from "../client/src/acp/wire"
import { startSession } from "./actions"
import { recordPrompts, type Block } from "./annotate"
import {
  DRAWING_AGENT_FILL,
  DRAWING_FILE,
  DRAWING_PHOTO_FILE,
  DRAWING_PHOTO_PROMPT,
  DRAWING_PHOTO_REPLY,
  DRAWING_PROMPT,
  DRAWING_REPLY,
  DRAWING_SEEN,
  DRAWING_SHARED_BOX,
  DRAWING_SHARED_FILE,
  DRAWING_SHARED_GONE,
  DRAWING_STOP_PROMPT,
  DRAWING_TURNS_PROMPT,
  DRAWING_TURNS_REPLY,
  DRAWING_TURNS_WAIT,
} from "./model"
import { latestDrawing, shoot } from "./timeline"

const exec = promisify(execFile)
const SHOTS = "drawings"
const OK = 200
const CSP_VIOLATION = "CSP violation"
/** Where the page serves the fonts Excalidraw draws text in. */
const FONT_PATH = /^\/assets\/excalidraw-[0-9a-f]+\/fonts\//
const PICTURE_EXTENSION = ".png"
/** What the card of the call that added the mark lists it changed since the version it started from. */
const MARK_ADDED = 'added text #mark "Checked"'
const ATTACHED_PROMPT = "What does the attached picture show?"
const BOUND_FILE = "bound.excalidraw"
const UNKNOWN_FILE = "unknown.excalidraw"
const COMPLEX_FILE = "complex.excalidraw"
const CUT_FILE = "cut.excalidraw"
const EMBED_FILE = "embed.excalidraw"
const ARROW_FILE = "leaving.excalidraw"
const TEXT_FILE = "cramped.excalidraw"
const UNKNOWN_TYPE = "hexagon"
const FILL_PATTERNS: WorkPart = "fill patterns"
const BOX = { id: DRAWING_SHARED_BOX, type: "rectangle", x: 0, y: 0, width: 200, height: 100 }
/** The element the agent removes from the drawing a person edits. */
const NOTE = { ...BOX, id: DRAWING_SHARED_GONE, type: "ellipse", x: 0, y: 160 }
/** The fill a person gives the elements before the agent fills `BOX` with its own. */
const PERSON_FILL = "#a5d8ff"
/** More undo or redo steps than the person took in the editor before. A click on Undo or Redo with
 * no step left does nothing. */
const HISTORY_STEPS = 6
/** An arrow bound to `BOX` with the binding fields Excalidraw 0.18.1 writes. */
const OLDER_ARROW = { id: "link", type: "arrow", x: 200, y: 50, width: 120, height: 0, points: [[0, 0], [120, 0]], startBinding: { elementId: BOX.id, focus: 0, gap: 4 }, endBinding: null }
/** A filled square hatched with lines too thin and close together to draw in time. */
const FINE_HATCH = { ...BOX, id: "hatch", width: 1000, height: 1000, backgroundColor: "#000000", fillStyle: "hachure", strokeWidth: 0.025 }
/** A text whose font the pinned Excalidraw cannot read, so restoring the drawing would leave it out. */
const UNREAD_FONT = { id: "label", type: "text", x: 0, y: 120, text: "Old", font: 20 }
const EMBED = { ...BOX, id: "site", type: "embeddable", x: 240, link: "https://example.com/" }
const PHOTO = { id: "photo", type: "image", x: 0, y: 0, width: 1024, height: 768, fileId: "photo-file" }
const FRAME = { id: "frame", type: "frame", x: 0, y: 0, width: 200, height: 200, name: null }
/** A straight arrow in `FRAME` that runs out of it, which no frame clips. */
const LEAVING_ARROW = { id: "out", type: "arrow", frameId: FRAME.id, x: 100, y: 100, width: 300, height: 0, points: [[0, 0], [300, 0]], endArrowhead: "arrow", roughness: 0 }
/** Three lines of text in a box of 1 by 1, which the editor shows half its font size around at a
 * device pixel ratio of 1, and more of as the ratio falls. */
const CRAMPED_TEXT = { id: "cramped", type: "text", x: 0, y: 0, width: 1, height: 1, text: "MMM\nWWW\nHHH", fontSize: 40, fontFamily: 5, lineHeight: 1.25 }
const NARROW_FILE = "narrow.excalidraw"
/** A sentence in a box a fifth as wide as its line, which the editor shows whole at a device pixel
 * ratio of 0.5 or below. */
const NARROW_TEXT = { id: "narrow", type: "text", x: 0, y: 0, width: 60, height: 25, text: "A long sentence typed in a box", fontSize: 20, fontFamily: 5, lineHeight: 1.25 }
/** The device pixel ratio of a browser zoomed out to 50 %. */
const ZOOMED_OUT = 0.5
const WIDE_FILE = "wide.excalidraw"
/** A box whose stroke reaches 40 past it, which the editor's canvas cuts at 20 at a device pixel
 * ratio of 1 and shows whole at a ratio of 0.5. */
const WIDE_STROKE = { ...BOX, id: "wide", strokeWidth: 80, roughness: 0 }
const NAMES_FILE = "names.excalidraw"
/** One name over a frame wide enough for it and over one too narrow, which the export cuts it to
 * fit, while the editor shows more of it as it zooms in. */
const FRAME_NAME = "Quarterly planning board"
const NAMED_FRAMES = [
  { ...FRAME, id: "roomy", width: 400, height: 100, name: FRAME_NAME },
  { ...FRAME, id: "narrow", y: 200, width: 60, height: 100, name: FRAME_NAME },
]
const UNLOADED_FILE = "unloaded.excalidraw"
/** A PNG of 2 by 2 pixels whose header fails its checksum, which a browser's image load refuses. */
const BAD_HEADER_PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpyAAAAEUlEQVR4nGP4z8AARAxg8j8AG/ID/fPnS7EAAAAASUVORK5CYII="
const UNLOADED_IMAGE = { id: "unloaded", mimeType: "image/png", dataURL: BAD_HEADER_PNG }
const UNLOADED_PHOTOS = [0, 200].map((x) => ({ id: `photo-${x}`, type: "image", x, y: 0, width: 100, height: 100, fileId: UNLOADED_IMAGE.id }))
/** The scale a viewer draws a drawing this small at. */
const SMALL_SCALE = 2
/** The area each picture now frames: the frame and its name with the export's margin of 10, and
 * the arrow with the editor's margin of 40 for its arrowhead; the text with its three lines of 50
 * past its box of 1, and half its font size and 3 for its line height around them. And how much of
 * each picture the export framed before: the frame alone, and the text's box with the export's
 * margin. */
const ARROW_AREA = { width: 450, height: 240.5 }
const ARROW_CROPPED_AT = { width: 220 / 450, height: 1 }
const TEXT_AREA = { width: 345, height: 345 }
const TEXT_CROPPED_AT = { width: 183 / 345, height: 183 / 345 }
/** The area the picture of `WIDE_STROKE` frames: its box and half its stroke width, half a unit for a
 * dash it does not have, and the edge of its ink. */
const WIDE_AREA = { width: 283.5, height: 183.5 }
/** The area the picture of `NAMED_FRAMES` frames: the export's margin of 10 around the frames and
 * around each name, a line of 17.5 that ends 3 above its frame; where each name draws, from the top
 * left of that area; and where the narrow frame ends. */
const NAMES_AREA = { width: 420, height: 340.5 }
const NAME_ROWS = { roomy: [10, 27.5], narrow: [210, 227.5] } as const
const NARROW_RIGHT = 70
/** How many pixels of a picture past where its ink should end antialiasing may still colour. */
const BLUR = 2
/** How far a channel strays from the background where a picture draws something. */
const INK = 60
/** How many base64 characters hold a PNG's signature and the width and height in its header. */
const PNG_HEADER_CHARS = 32
const PNG_WIDTH_AT = 16
const PNG_HEIGHT_AT = 20
/** How much wider for its height the first version is than the second, whose mark sits under the check. */
const WIDER = 1.2
/** The grid of points an attached picture's colours are compared with the photo's at. */
const PHOTO_SAMPLES = { across: 8, down: 6 }
/** How far a channel of a sampled colour may stray from the photo's. Neighbouring pixels of the
 * photo differ by up to 32 in noise, so a picture shifted by a pixel strays further at most points. */
const COLOUR_TOLERANCE = 2
const EDITED_FILE = DRAWING_SHARED_FILE
/** A screenshot wider than the editor keeps an image it takes in: the pinned Excalidraw's 1,440 on
 * the longest side. */
const SCREENSHOT = { width: 2400, height: 1200 }
const KEPT_SIDE = 1440
const DROPPED_LINK = "https://example.com/page"
const HEAVY_FILE = "photos.excalidraw"
/** A photo at the side the editor keeps, so it goes in as it is. */
const PHOTO_SIZE = { width: 1440, height: 960 }
/** More photos than a drawing that still shows takes. */
const MOST_PHOTOS = 40
/** The most bytes a file other than a drawing may hold. */
const FILE_BYTES = 8 * 1024 * 1024
const STORED_COPY = "stored.excalidraw"
/** The name of the files whose bytes a test holds from being read. */
const HELD = "held.png"
/** The name of the pasted files whose first bytes, which the pinned Excalidraw reads to learn an
 * image's type, a test holds from being read. */
const HELD_PASTE = "held-paste.png"
const HELD_PROMPT = "Read the drawing once it holds the image."
/** The text a test's system clipboard hands Paste in the context menu. */
const MENU_PASTED = "Pasted from the context menu"
/** What the pinned Excalidraw says when Paste in its context menu cannot read the clipboard. */
const CLIPBOARD_UNREAD = "Couldn't paste (couldn't read from system clipboard)."
/** The keys that turn the editor's grid on or off. */
const GRID_KEYS = "Control+Quote"
/** The keys that put the editor in zen mode, and the button it shows there to leave it. */
const ZEN_KEYS = "Alt+KeyZ"
const EXIT_ZEN = "Exit zen mode"
const WRITE_ROUTE = "/write-bytes"
/** The largest preview of a pasted spreadsheet, as the package sizes it. */
const PREVIEW_HEIGHT = 144
/** A spreadsheet whose charts are far wider, and whose Plain text far taller and wider, than a
 * preview shows. */
const LARGE_SHEET = Array.from({ length: 60 }, (_, row) => `${row === 0 ? "a long label ".repeat(30) : `row ${row}`}\t${row}`).join("\n")
/** How far, in the scene, an image the editor put in may sit from where it was dropped. */
const DROP_SLACK = 5
const SHARED_ID = "shared"
/** The key that picks the image tool, which opens the file picker at once. */
const IMAGE_TOOL_KEY = "9"
const SPLIT_RIGHT = "Split right"
/** The text chunk Excalidraw keeps a drawing in inside a PNG, under its keyword, and the bytes of
 * the chunk that ends a PNG. */
const PNG_TEXT_CHUNK = "tEXt"
const SCENE_PNG_KEYWORD = "application/vnd.excalidraw+json"
const PNG_END_BYTES = 12
const INHERITED_ID = "constructor"
/** Why a test of a picture of a drawing someone may edit runs only on a phone. */
const EDITED_ON_DESKTOP = "a desktop opens a drawing someone may edit in the editor, so only a phone shows its picture"
const EDITOR_CANVAS = "canvas.interactive"
/** A box above a note, filled so a click inside either selects it, which the editor opens with the
 * centre of the two at the centre of its canvas, each `SHAPE_OFFSET` from it. */
const FILLED_BOX = { ...BOX, backgroundColor: "#a5d8ff", fillStyle: "solid" }
const FILLED_NOTE = { ...NOTE, backgroundColor: "#ffc9c9", fillStyle: "solid" }
const SHAPE_OFFSET = 80
const CORNER = 10
const ADDED_TWO = "Added 2 files to the chat"
const ADDED_DRAWING = "What does the attached drawing show?"
const ADDED_BOX = "What does the selected box show?"
const ADDED_NOTE = "What does the selected note show?"
const ADDED_EDITED = "What does the drawing show now?"
const TINY_PNG = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAYAAAD0In+KAAAADklEQVR4nGMwTpv5H4QBESsEY8JFerUAAAAASUVORK5CYII="

type Size = { width: number; height: number }
type Mismatch = { x: number; y: number; photo: number[]; picture: number[] }

function drawingFile(elements: unknown[], files: Record<string, unknown> = {}): string {
  return JSON.stringify({ type: "excalidraw", version: 2, source: "e2e", elements, appState: {}, files })
}

/** Signs in with every request to another origin refused, writes `files` into a new repository
 * named for `name`, sends `prompt` there and waits for `reply`, and answers the repository, the page
 * errors and policy violations, the refused requests, the status of each font file the page fetched,
 * and the prompts it sends. */
async function drawFlow(page: Page, context: BrowserContext, info: TestInfo, name: string, { prompt = DRAWING_PROMPT, reply = DRAWING_REPLY, files = {} }: { prompt?: string; reply?: string; files?: Record<string, string> } = {}) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `${name}-${info.project.name}-${info.repeatEachIndex}`)
  await mkdir(root)
  await exec("git", ["init", "-b", name], { cwd: root, env: runtime.env })
  for (const [path, text] of Object.entries(files)) await writeFile(join(root, path), text)
  const errors: string[] = []
  const external: string[] = []
  const fonts: { path: string; status: number }[] = []
  const prompts = recordPrompts(page)
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("console", (message) => {
    if (message.text().startsWith(CSP_VIOLATION) || /Content Security Policy|violates.*directive/i.test(message.text())) errors.push(message.text())
  })
  page.on("response", (response) => {
    const { pathname } = new URL(response.url())
    if (FONT_PATH.test(pathname)) fonts.push({ path: pathname, status: response.status() })
  })
  await context.route("**/*", async (route) => {
    const url = route.request().url()
    if (new URL(url).origin === runtime.origin) return route.continue()
    external.push(url)
    await route.abort()
  })
  await page.addInitScript((prefix) => {
    document.addEventListener("securitypolicyviolation", (event) => console.error(`${prefix} ${event.violatedDirective} ${event.blockedURI}`))
  }, CSP_VIOLATION)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
  await expect(page.getByText(reply, { exact: true })).toBeVisible()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  return { root, errors, external, fonts, prompts }
}

/** Expects `picture` to show an image the page decoded. */
async function expectDrawn(picture: Locator) {
  await expect(picture).toBeVisible()
  await expect.poll(() => picture.evaluate((image: HTMLImageElement) => image.complete && image.naturalWidth > 0)).toBe(true)
}

function naturalSize(picture: Locator): Promise<Size> {
  return picture.evaluate((image: HTMLImageElement) => ({ width: image.naturalWidth, height: image.naturalHeight }))
}

function aspect({ width, height }: Size): number {
  return width / height
}

/** The width and height the header of the PNG in `block` declares. */
function pngSize({ data }: Block): Size {
  const header = Buffer.from(data!.slice(0, PNG_HEADER_CHARS), "base64")
  return { width: header.readUInt32BE(PNG_WIDTH_AT), height: header.readUInt32BE(PNG_HEIGHT_AT) }
}

/** Attaches the drawing the Artifacts panel shows, sends `ATTACHED_PROMPT` with it, and answers the
 * images that prompt carried among the `prompts` the page sent. */
async function attachAndSend(page: Page, prompts: Block[][], panel: Locator, name: string): Promise<Block[]> {
  await panel.getByRole("button", { name: "Attach to chat", exact: true }).click()
  const added = page.locator("[data-sonner-toast]").filter({ hasText: `Added ${name}${PICTURE_EXTENSION} to the chat` })
  await added.getByRole("button", { name: "Open chat", exact: true }).click()
  await expect(page.getByTestId("attachment-chip").filter({ visible: true }).filter({ hasText: `${name}${PICTURE_EXTENSION}` })).toHaveCount(1)
  const input = page.getByTestId("prompt")
  await input.fill(ATTACHED_PROMPT)
  await input.press("Enter")
  const sent = () => prompts.find((prompt) => prompt.some((block) => block.text === ATTACHED_PROMPT))
  await expect.poll(sent).toBeTruthy()
  return sent()!.filter((block) => block.type === "image")
}

/** A PNG of `width` by `height` pixels that varies the way a photo does, so it compresses no better
 * than one: the review's 1,024 by 768 photo made a 2.8 MB drawing. */
function photoUrl({ width, height }: Size): string {
  const canvas = Object.assign(document.createElement("canvas"), { width, height })
  const context = canvas.getContext("2d")!
  const pixels = context.createImageData(width, height)
  let seed = 1
  const noise = () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) % 33) - 16
  for (let y = 0; y < height; y++)
    for (let x = 0; x < width; x++) {
      const at = (y * width + x) * 4
      pixels.data[at] = 120 + 100 * Math.sin(x / 90) + noise()
      pixels.data[at + 1] = 110 + 80 * Math.cos(y / 70) + noise()
      pixels.data[at + 2] = 140 + 60 * Math.sin((x + y) / 120) + noise()
      pixels.data[at + 3] = 255
    }
  context.putImageData(pixels, 0, 0)
  return canvas.toDataURL("image/png")
}

/** The points of a grid over the photo where the picture draws a colour other than the photo's own,
 * as the page decodes both PNGs from their base64. The picture holds the photo at its own size,
 * centred. */
async function photoMismatches({ photo, picture, across, down, tolerance }: { photo: string; picture: string; across: number; down: number; tolerance: number }): Promise<Mismatch[]> {
  const decoded = async (base64: string) => {
    const bitmap = await createImageBitmap(new Blob([Uint8Array.from(atob(base64), (character) => character.charCodeAt(0))], { type: "image/png" }))
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!
    context.drawImage(bitmap, 0, 0)
    return context.getImageData(0, 0, bitmap.width, bitmap.height)
  }
  const colour = (image: ImageData, x: number, y: number) => [...image.data.subarray((y * image.width + x) * 4, (y * image.width + x) * 4 + 3)]
  const [source, drawn] = await Promise.all([decoded(photo), decoded(picture)])
  const left = Math.round((drawn.width - source.width) / 2)
  const top = Math.round((drawn.height - source.height) / 2)
  const mismatches: Mismatch[] = []
  for (let row = 0; row < down; row++)
    for (let column = 0; column < across; column++) {
      const x = Math.floor(((column + 0.5) * source.width) / across)
      const y = Math.floor(((row + 0.5) * source.height) / down)
      const [expected, shown] = [colour(source, x, y), colour(drawn, x + left, y + top)]
      if (expected.some((value, channel) => Math.abs(value - shown[channel]) > tolerance)) mismatches.push({ x, y, photo: expected, picture: shown })
    }
  return mismatches
}

/** How many pixels of `picture` past `cropped`, a share of its width or of its height, the page
 * decodes in a colour other than its top left pixel's background. */
function inkPast(picture: Locator, cropped: Size): Promise<number> {
  return picture.evaluate(
    async (image: HTMLImageElement, [share, ink]) => {
      const bitmap = await createImageBitmap(image)
      const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!
      context.drawImage(bitmap, 0, 0)
      const { data, width, height } = context.getImageData(0, 0, bitmap.width, bitmap.height)
      let count = 0
      for (let row = 0; row < height; row++)
        for (let column = 0; column < width; column++) {
          const at = (row * width + column) * 4
          const past = column >= share.width * width || row >= share.height * height
          if (past && [0, 1, 2].some((channel) => Math.abs(data[at + channel] - data[channel]) > ink)) count++
        }
      return count
    },
    [cropped, INK] as const
  )
}

/** How many pixels on the edges of `picture` the page decodes in a colour other than its top left
 * pixel's background. */
function inkOnEdges(picture: Locator): Promise<number> {
  return picture.evaluate(async (image: HTMLImageElement, ink) => {
    const bitmap = await createImageBitmap(image)
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!
    context.drawImage(bitmap, 0, 0)
    const { data, width, height } = context.getImageData(0, 0, bitmap.width, bitmap.height)
    let count = 0
    for (let row = 0; row < height; row++)
      for (let column = 0; column < width; column++) {
        const at = (row * width + column) * 4
        const edge = row === 0 || row === height - 1 || column === 0 || column === width - 1
        if (edge && [0, 1, 2].some((channel) => Math.abs(data[at + channel] - data[channel]) > ink)) count++
      }
    return count
  }, INK)
}

/** The rightmost pixel column of `picture` that the page decodes in a colour other than its top left
 * pixel's background, among the rows from `top` to `bottom` pixels down, or -1. */
function inkRight(picture: Locator, [top, bottom]: readonly [number, number]): Promise<number> {
  return picture.evaluate(
    async (image: HTMLImageElement, [rows, ink]) => {
      const bitmap = await createImageBitmap(image)
      const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!
      context.drawImage(bitmap, 0, 0)
      const { data, width } = context.getImageData(0, 0, bitmap.width, bitmap.height)
      let right = -1
      for (let row = Math.ceil(rows[0]); row <= Math.floor(rows[1]); row++)
        for (let column = right + 1; column < width; column++) {
          const at = (row * width + column) * 4
          if ([0, 1, 2].some((channel) => Math.abs(data[at + channel] - data[channel]) > ink)) right = column
        }
      return right
    },
    [[top, bottom], INK] as const
  )
}

/** Loads the open session's page with `path` in a Files tab, and answers its drawing viewer. */
async function openInFiles(page: Page, path: string): Promise<Locator> {
  await page.goto(`${new URL(page.url()).pathname}?file=${path}`)
  return page.getByTestId("center-pane").getByTestId("drawing-viewer")
}

/** Expects the page to have drawn text in fonts it serves itself, each fetched whole. */
function expectFontsServed(fonts: { path: string; status: number }[]) {
  expect(fonts.length, "a label draws in a font the page serves").toBeGreaterThan(0)
  expect(fonts.filter(({ status }) => status !== OK)).toEqual([])
}

test("a drawing the agent draws shows on its chat card, and its stored versions open read-only in Artifacts and attach as a picture", async ({ page, context }, info) => {
  const { errors, external, fonts, prompts } = await drawFlow(page, context, info, "drawings")

  const card = await latestDrawing(page)
  await expectDrawn(card.getByTestId("drawing-thumbnail").getByRole("img", { name: DRAWING_FILE, exact: true }))
  await expect(card.getByText(DRAWING_FILE, { exact: true })).toBeVisible()
  await expect(card.getByRole("list", { name: CALL_CHANGES, exact: true }).getByRole("listitem"), "the card lists what the call changed").toHaveText([MARK_ADDED])
  await shoot(page, info, SHOTS, "card", card)

  await card.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = page.getByTestId("media-panel")
  const viewer = panel.getByTestId("drawing-viewer")
  const picture = viewer.getByRole("img", { name: DRAWING_FILE, exact: true })
  await expect(viewer.getByRole("status"), "a chat card opens the version it shows").toHaveText(readOnlyText([STORED_VERSION]))
  await expectDrawn(picture)
  const latest = await naturalSize(picture)
  const version = panel.getByRole("combobox", { name: "Version" })
  await expect(version, "create and add each left a version").toHaveValue("1")
  await shoot(page, info, SHOTS, "artifacts")

  await version.selectOption({ label: "Version 1" })
  await expect(viewer.getByRole("status")).toHaveText(readOnlyText([STORED_VERSION]))
  await expectDrawn(picture)
  await expect.poll(async () => aspect(await naturalSize(picture)), "the first version has no mark under its check").toBeGreaterThan(aspect(latest) * WIDER)
  const first = await naturalSize(picture)

  const images = await attachAndSend(page, prompts, panel, DRAWING_FILE)
  expect(images).toHaveLength(1)
  expect(aspect(pngSize(images[0]!)), "Attach sends the version the panel shows").toBeCloseTo(aspect(first), 1)
  expectFontsServed(fonts)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a drawing holding a photo shows on its card and attaches at the photo's own size", async ({ page, context }, info) => {
  const photo = await page.evaluate(photoUrl, { width: PHOTO.width, height: PHOTO.height })
  const files = { [DRAWING_PHOTO_FILE]: drawingFile([PHOTO], { [PHOTO.fileId]: { id: PHOTO.fileId, mimeType: "image/png", dataURL: photo, created: 1 } }) }
  const { errors, external, prompts } = await drawFlow(page, context, info, "drawing-photo", { prompt: DRAWING_PHOTO_PROMPT, reply: DRAWING_PHOTO_REPLY, files })
  await page.locator('[data-testid="nested-call"][data-tool="drawing"] .tool-toggle').click()

  const card = await latestDrawing(page)
  await expectDrawn(card.getByTestId("drawing-thumbnail").getByRole("img", { name: DRAWING_PHOTO_FILE, exact: true }))
  await card.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = page.getByTestId("media-panel")
  await expectDrawn(panel.getByTestId("drawing-viewer").getByRole("img", { name: DRAWING_PHOTO_FILE, exact: true }))

  const images = await attachAndSend(page, prompts, panel, DRAWING_PHOTO_FILE)
  expect(images).toHaveLength(1)
  const { width, height } = pngSize(images[0]!)
  expect(width / PHOTO.width, "the photo is never enlarged").toBeCloseTo(1, 1)
  expect(height / PHOTO.height).toBeCloseTo(1, 1)
  expect(Buffer.from(images[0]!.data!, "base64").byteLength).toBeLessThanOrEqual(MAX_IMAGE_BYTES)
  const mismatches = await page.evaluate(photoMismatches, { photo: photo.slice(photo.indexOf(",") + 1), picture: images[0]!.data!, ...PHOTO_SAMPLES, tolerance: COLOUR_TOLERANCE })
  expect(mismatches, "the picture draws the photo's own pixels").toEqual([])
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a drawing in the project draws in a Files tab, read-only with why, and as text with why when it cannot draw whole", async ({ page, context }, info) => {
  const { root, errors, external, fonts } = await drawFlow(page, context, info, "drawing-files")
  await writeFile(join(root, BOUND_FILE), drawingFile([BOX, OLDER_ARROW]))
  await writeFile(join(root, UNKNOWN_FILE), drawingFile([BOX, { ...BOX, id: "shape", type: UNKNOWN_TYPE }]))
  await writeFile(join(root, COMPLEX_FILE), drawingFile([FINE_HATCH]))
  await writeFile(join(root, CUT_FILE), drawingFile([BOX, UNREAD_FONT]))
  await writeFile(join(root, EMBED_FILE), drawingFile([BOX, EMBED]))
  const pane = page.getByTestId("center-pane")

  const viewer = await openInFiles(page, DRAWING_FILE)
  const opened = async () => {
    if (info.project.name === "desktop") await expect(viewer.locator(EDITOR_CANVAS), "the file the agent wrote opens in the editor").toBeVisible()
    else await expectDrawn(viewer.getByRole("img"))
    await expect(viewer.getByRole("status"), "with nothing to say").toHaveText(info.project.name === "desktop" ? SAVED : "")
  }
  await opened()
  await shoot(page, info, SHOTS, "files")
  await pane.getByRole("button", { name: "Source", exact: true }).click()
  await expect(viewer).toHaveCount(0)
  await pane.getByRole("button", { name: "Preview", exact: true }).click()
  await opened()

  await openInFiles(page, BOUND_FILE)
  await expect(viewer.getByRole("status")).toHaveText(readOnlyText([OTHER_BINDINGS]))
  await expectDrawn(viewer.getByRole("img"))

  await openInFiles(page, EMBED_FILE)
  await expect(viewer.getByRole("status"), "an embed draws as an empty box, and the viewer says so").toHaveText(readOnlyText([leftOutText("embeds", 1)]))
  await expectDrawn(viewer.getByRole("img"))

  await openInFiles(page, UNKNOWN_FILE)
  await expect(viewer.getByRole("status")).toHaveText(shownAsText(`${UNKNOWN_TYPES}: "${UNKNOWN_TYPE}"`))
  await expect(viewer.getByTestId("drawing-text")).toContainText(`"type":"${UNKNOWN_TYPE}"`)
  await expect(viewer.getByRole("img"), "a drawing that cannot draw whole never draws in part").toHaveCount(0)
  await shoot(page, info, SHOTS, "as-text")

  await openInFiles(page, COMPLEX_FILE)
  await expect(viewer.getByRole("status")).toHaveText(shownAsText(`${TOO_COMPLEX} ${FILL_PATTERNS}`))
  await expect(viewer.getByTestId("drawing-text")).toContainText(`"id":"${FINE_HATCH.id}"`)
  await expect(viewer.getByRole("img")).toHaveCount(0)

  await openInFiles(page, CUT_FILE)
  await expect(viewer.getByRole("status"), "a text the pinned Excalidraw would leave out keeps the drawing from drawing").toHaveText(shownAsText(`element "${UNREAD_FONT.id}" has its font ${UNACCEPTED}`))
  await expect(viewer.getByTestId("drawing-text")).toContainText(`"id":"${UNREAD_FONT.id}"`)
  await expect(viewer.getByRole("img")).toHaveCount(0)
  expectFontsServed(fonts)
  expect(errors).toEqual([])
  expect(external, "an embed never loads its page").toEqual([])
})

test("a picture holds what the editor shows at the scene's edge: an arrow that leaves its frame, and a text past its box", async ({ page, context }, info) => {
  test.skip(info.project.name === "desktop", EDITED_ON_DESKTOP)
  const { root, errors, external } = await drawFlow(page, context, info, "drawing-edges")
  await writeFile(join(root, ARROW_FILE), drawingFile([FRAME, LEAVING_ARROW]))
  await writeFile(join(root, TEXT_FILE), drawingFile([CRAMPED_TEXT]))

  for (const [file, area, cropped] of [[ARROW_FILE, ARROW_AREA, ARROW_CROPPED_AT], [TEXT_FILE, TEXT_AREA, TEXT_CROPPED_AT]] as const) {
    const viewer = await openInFiles(page, file)
    const picture = viewer.getByRole("img")
    await expectDrawn(picture)
    await expect(viewer.getByRole("status")).toHaveText("")
    expect(await naturalSize(picture)).toEqual({ width: area.width * SMALL_SCALE, height: area.height * SMALL_SCALE })
    expect(await inkPast(picture, cropped), `${file} draws past where the export cropped it`).toBeGreaterThan(0)
  }
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a picture holds what the editor shows below a device pixel ratio of 1, a stroke past the canvas's margin, and names a frame's name the export cuts", async ({ page, context }, info) => {
  test.skip(info.project.name === "desktop", EDITED_ON_DESKTOP)
  const { root, errors, external } = await drawFlow(page, context, info, "drawing-scales")
  await writeFile(join(root, WIDE_FILE), drawingFile([WIDE_STROKE]))
  await writeFile(join(root, NAMES_FILE), drawingFile(NAMED_FRAMES))

  const viewer = await openInFiles(page, WIDE_FILE)
  const picture = viewer.getByRole("img")
  await expectDrawn(picture)
  await expect(viewer.getByRole("status")).toHaveText("")
  expect(await naturalSize(picture)).toEqual({ width: WIDE_AREA.width * SMALL_SCALE, height: WIDE_AREA.height * SMALL_SCALE })
  expect(await inkOnEdges(picture), "the stroke's ink ends inside the picture").toBe(0)

  await openInFiles(page, NAMES_FILE)
  await expectDrawn(picture)
  await expect(viewer.getByRole("status")).toHaveText(readOnlyText([leftOutText("frameNames", 1)]))
  expect(await naturalSize(picture)).toEqual({ width: NAMES_AREA.width * SMALL_SCALE, height: NAMES_AREA.height * SMALL_SCALE })
  const scaled = (rows: readonly [number, number]) => [rows[0] * SMALL_SCALE, rows[1] * SMALL_SCALE] as const
  const [roomy, narrow] = [await inkRight(picture, scaled(NAME_ROWS.roomy)), await inkRight(picture, scaled(NAME_ROWS.narrow))]
  expect(narrow, "the narrow frame's name draws cut to fit it").toBeGreaterThan(0)
  expect(narrow, "the narrow frame's name draws cut to fit it").toBeLessThanOrEqual(NARROW_RIGHT * SMALL_SCALE + BLUR)
  expect(roomy, "the same name over the roomy frame draws past the narrow frame's width").toBeGreaterThan(NARROW_RIGHT * SMALL_SCALE + BLUR)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test.describe("zoomed out", () => {
  test.use({ deviceScaleFactor: ZOOMED_OUT })

  test("a picture holds every glyph of a text whose lines pass its box, which the editor shows below a device pixel ratio of 1", async ({ page, context }, info) => {
    test.skip(info.project.name === "desktop", EDITED_ON_DESKTOP)
    const { root, errors, external } = await drawFlow(page, context, info, "drawing-zoomed")
    await writeFile(join(root, TEXT_FILE), drawingFile([CRAMPED_TEXT]))
    await writeFile(join(root, NARROW_FILE), drawingFile([NARROW_TEXT]))

    for (const file of [TEXT_FILE, NARROW_FILE]) {
      const viewer = await openInFiles(page, file)
      const picture = viewer.getByRole("img")
      await expectDrawn(picture)
      await expect(viewer.getByRole("status")).toHaveText("")
      expect(await inkOnEdges(picture), `${file}'s glyphs end inside the picture`).toBe(0)
    }
    expect(errors).toEqual([])
    expect(external).toEqual([])
  })
})

test("a picture names the images the package fails to load, though this browser's check decoded them", async ({ page, context }, info) => {
  const { root, errors, external } = await drawFlow(page, context, info, "drawing-unloaded")
  await writeFile(join(root, UNLOADED_FILE), drawingFile(UNLOADED_PHOTOS, { [UNLOADED_IMAGE.id]: UNLOADED_IMAGE }))
  await page.addInitScript((url) => {
    const accepted = atob(url.slice(url.indexOf(",") + 1))
    const decode = window.createImageBitmap.bind(window)
    window.createImageBitmap = (async (source: ImageBitmapSource, options?: ImageBitmapOptions) =>
      source instanceof Blob && String.fromCharCode(...new Uint8Array(await source.arrayBuffer())) === accepted
        ? ({ width: 2, height: 2, close: () => {} } as ImageBitmap)
        : decode(source, options)) as typeof createImageBitmap
  }, BAD_HEADER_PNG)

  const viewer = await openInFiles(page, UNLOADED_FILE)
  await expectDrawn(viewer.getByRole("img"))
  await expect(viewer.getByRole("status")).toHaveText(readOnlyText([leftOutText("unread", UNLOADED_PHOTOS.length)]))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** A JPEG of `size` in noise from `seed`, which compresses as a photo does, each seed's its own. */
function jpegUrl({ width, height, seed }: Size & { seed: number }): string {
  const canvas = Object.assign(document.createElement("canvas"), { width, height })
  const context = canvas.getContext("2d")!
  const pixels = context.createImageData(width, height)
  let state = seed + 1
  for (let at = 0; at < pixels.data.length; at++) {
    state = (state * 1_103_515_245 + 12_345) >>> 0
    pixels.data[at] = at % 4 === 3 ? 255 : state >>> 24
  }
  context.putImageData(pixels, 0, 0)
  return canvas.toDataURL("image/jpeg", 0.85)
}

/** A PNG of `size` shading across, which compresses as a diagram's screenshot does. */
function shadedUrl({ width, height }: Size): string {
  const canvas = Object.assign(document.createElement("canvas"), { width, height })
  const context = canvas.getContext("2d")!
  const shade = context.createLinearGradient(0, 0, width, height)
  shade.addColorStop(0, "#1e66f5")
  shade.addColorStop(1, "#fab387")
  context.fillStyle = shade
  context.fillRect(0, 0, width, height)
  return canvas.toDataURL("image/png")
}

/** Drops on the middle of `target` what a person drops: the bytes the data URL `url` holds as a
 * file named `name`, of the type `type` or else the URL's, or else the link `link`. */
async function drop(target: Locator, { url, link, name = "dropped", type }: { url?: string; link?: string; name?: string; type?: string }) {
  await target.evaluate(
    (element, { url, link, name, type }) => {
      const transfer = new DataTransfer()
      if (url) transfer.items.add(new File([Uint8Array.from(atob(url.slice(url.indexOf(",") + 1)), (char) => char.charCodeAt(0))], name, { type: type ?? url.slice("data:".length, url.indexOf(";")) }))
      if (link) transfer.setData("text/uri-list", link)
      const { x, y, width, height } = element.getBoundingClientRect()
      element.dispatchEvent(new DragEvent("drop", { bubbles: true, cancelable: true, clientX: x + width / 2, clientY: y + height / 2, dataTransfer: transfer }))
    },
    { url, link, name, type }
  )
}

/** Pastes on the middle of `canvas`, where the pointer rests, `text`, or the bytes the data URL
 * `url` holds as a file named `name`, as the system clipboard hands them to the page. */
async function paste(page: Page, canvas: Locator, pasted: string | { url: string; name: string }) {
  const { x, y, width, height } = (await canvas.boundingBox())!
  await page.mouse.move(x + width / 2, y + height / 2)
  await canvas.evaluate((element, pasted) => {
    const clipboardData = new DataTransfer()
    if (typeof pasted === "string") clipboardData.setData("text/plain", pasted)
    else {
      const { url, name } = pasted
      clipboardData.items.add(new File([Uint8Array.from(atob(url.slice(url.indexOf(",") + 1)), (char) => char.charCodeAt(0))], name, { type: url.slice("data:".length, url.indexOf(";")) }))
    }
    element.dispatchEvent(new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData }))
  }, pasted)
}

/** What Excalidraw puts on the clipboard when it copies `elements` showing `files`. */
function clipboard(elements: unknown[], files: Record<string, unknown> = {}): string {
  return JSON.stringify({ type: "excalidraw/clipboard", elements, files })
}

type Filed = { elements: { id: string; type: string; fileId?: string; isDeleted?: boolean; status?: string; backgroundColor?: string }[]; files: Record<string, { mimeType: string; dataURL: string }> }

/** The elements of the file `name` that are not deleted. */
async function liveElements(root: string, name = EDITED_FILE): Promise<Filed["elements"]> {
  return (await filed(root, name)).elements.filter(({ isDeleted }) => !isDeleted)
}

/** Draws a rectangle from the middle of the editor's `canvas` with the rectangle tool. */
async function drawRectangle(viewer: Locator, canvas: Locator) {
  const page = viewer.page()
  await viewer.getByTestId("toolbar-rectangle").click()
  const { x, y, width, height } = (await canvas.boundingBox())!
  await page.mouse.move(x + width / 2, y + height / 2)
  await page.mouse.down()
  await page.mouse.move(x + width / 2 + 120, y + height / 2 + 80, { steps: 4 })
  await page.mouse.up()
}

async function filed(root: string, name = EDITED_FILE): Promise<Filed> {
  return JSON.parse(await readFile(join(root, name), "utf8"))
}

/** How many images the file `name` shows. */
async function shownImages(root: string, name: string): Promise<number> {
  const { elements, files } = await filed(root, name)
  return elements.filter(({ type, fileId, isDeleted }) => type === "image" && !isDeleted && fileId !== undefined && files[fileId] !== undefined).length
}

/** Closes the tab of the drawing `name`. */
async function closeTab(page: Page, name = EDITED_FILE) {
  await page.getByRole("button", { name: `Close ${name}`, exact: true }).click()
}

test("a drawing in a Files tab opens straight in the editor, which saves a shape and a dropped screenshot into the file, and closing its tab writes nothing unless it holds an edit, which it saves at once", async ({ page, context }, info) => {
  const { root, errors, external } = await drawFlow(page, context, info, "drawing-edit")
  const original = drawingFile([BOX])
  await writeFile(join(root, EDITED_FILE), original)
  const viewer = await openInFiles(page, EDITED_FILE)
  const canvas = viewer.locator(EDITOR_CANVAS)
  if (info.project.name !== "desktop") {
    await expectDrawn(viewer.getByRole("img"))
    await expect(canvas, "a phone gets no editor").toHaveCount(0)
    return
  }

  await expect(canvas).toBeVisible()
  await expect(viewer.locator(".media-toolbar button"), "nothing to press to start or end editing").toHaveText([ADD_TO_CHAT, ADD_SELECTION])
  await expect(page.locator(".default-sidebar-trigger"), "the Library stays out").toBeHidden()
  await closeTab(page)
  await expect(viewer).toHaveCount(0)
  expect(await readFile(join(root, EDITED_FILE), "utf8"), "opening and closing the editor writes nothing").toBe(original)

  await openInFiles(page, EDITED_FILE)
  await expect(canvas).toBeVisible()
  await viewer.getByTestId("toolbar-rectangle").click()
  const { x, y } = (await canvas.boundingBox())!
  await page.mouse.move(x + 300, y + 300)
  await page.mouse.down()
  await page.mouse.move(x + 420, y + 380, { steps: 4 })
  await page.mouse.up()
  await expect.poll(async () => (await filed(root)).elements.filter(({ type }) => type === "rectangle").length, "the editor saves the shape a second after it").toBe(2)

  await drop(canvas, { link: DROPPED_LINK })
  await expect(page.locator("[data-sonner-toast]").filter({ hasText: DROP_REFUSED })).toBeVisible()
  await drop(canvas, { url: await page.evaluate(shadedUrl, SCREENSHOT) })
  await expect.poll(async () => {
    const { elements, files } = await filed(root)
    return elements.filter(({ type, fileId }) => type === "image" && fileId !== undefined && files[fileId] !== undefined).length
  }, "the editor saves the screenshot into the file").toBe(1)
  const { elements, files } = await filed(root)
  expect(elements.filter(({ type }) => type === "embeddable"), "a dropped link embeds no page").toEqual([])
  expect(elements.find(({ type }) => type === "image")?.status, "the file holds the image, so it is saved").toBe("saved")
  const [image] = Object.values(files)
  expect(image!.mimeType).toBe("image/png")
  expect(pngSize({ data: image!.dataURL.slice(image!.dataURL.indexOf(",") + 1) } as Block), "the editor shrinks a screenshot to its longest side").toEqual({ width: KEPT_SIDE, height: KEPT_SIDE / 2 })

  await canvas.click({ position: { x: 10, y: 10 } })
  await drawRectangle(viewer, canvas)
  await closeTab(page)
  await expect.poll(async () => (await filed(root)).elements.filter(({ type }) => type === "rectangle").length, "closing the tab saves the last shape").toBe(3)
  await openInFiles(page, EDITED_FILE)
  await expect(canvas, "the saved drawing opens in the editor again").toBeVisible()
  await expect(viewer.getByRole("status")).toHaveText(SAVED)
  await shoot(page, info, SHOTS, "edited")
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("the editor takes dropped photos into a drawing past 8 MiB until one would keep it from showing, which it leaves out, and the drawing stays editable", async ({ page, context }, info) => {
  test.slow()
  const { root, errors, external } = await drawFlow(page, context, info, "drawing-heavy")
  await writeFile(join(root, HEAVY_FILE), drawingFile([BOX]))
  const viewer = await openInFiles(page, HEAVY_FILE)
  if (info.project.name !== "desktop") return
  const canvas = viewer.locator(EDITOR_CANVAS)
  await expect(canvas).toBeVisible()
  await canvas.click({ position: { x: 10, y: 10 } })
  const refused = page.locator("[data-sonner-toast]").filter({ hasText: IMAGE_TOO_HEAVY })
  let taken = 0
  while (taken < MOST_PHOTOS && !(await refused.isVisible())) {
    await drop(canvas, { url: await page.evaluate(jpegUrl, { ...PHOTO_SIZE, seed: taken }) })
    await expect.poll(async () => (await refused.isVisible()) || (await shownImages(root, HEAVY_FILE)) === taken + 1, "each photo is saved or refused").toBe(true)
    if (!(await refused.isVisible())) taken++
  }
  await expect(refused, "a photo too many is refused").toBeVisible()
  await expect(viewer.getByRole("status")).toHaveText(SAVED)
  expect(await shownImages(root, HEAVY_FILE), "the file keeps the photos taken and leaves out the refused one").toBe(taken)
  expect((await stat(join(root, HEAVY_FILE))).size, "the drawing holds more than any other file may").toBeGreaterThan(FILE_BYTES)

  await openInFiles(page, HEAVY_FILE)
  await expect(canvas, "the drawing draws whole, so it opens in the editor again").toBeVisible()
  await expect(viewer.getByRole("status")).toHaveText(SAVED)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Opens the drawing `name`, which holds `elements`, in the editor of a Files tab, and has the person
 * point on its canvas. Answers nothing on a phone, which gets no editor. */
async function editing(page: Page, context: BrowserContext, info: TestInfo, name: string, elements: unknown[] = [BOX], files: Record<string, unknown> = {}) {
  const flow = await drawFlow(page, context, info, name)
  const original = drawingFile(elements, files)
  await writeFile(join(flow.root, EDITED_FILE), original)
  const viewer = await openInFiles(page, EDITED_FILE)
  if (info.project.name !== "desktop") return null
  const canvas = viewer.locator(EDITOR_CANVAS)
  await expect(canvas).toBeVisible()
  await canvas.click({ position: { x: 10, y: 10 } })
  return { ...flow, original, viewer, canvas }
}

const toast = (page: Page, text: string) => page.locator("[data-sonner-toast]").filter({ hasText: text })
const LINKED = { ...BOX, backgroundColor: "#a5d8ff", fillStyle: "solid", link: "https://example.com/spec" }
const PAGE_LINKED = { ...LINKED, id: "page-link", x: 300, link: "/api/workbench/tree" }

test("the editor's Search sidebar, context menu, and keys reach no library, export, or file opening, and a link's anchor holds only a URL it may open", async ({ page, context }, info) => {
  await page.addInitScript(() => {
    const reached: string[] = ((window as unknown as { __reached: string[] }).__reached = [])
    for (const name of ["showSaveFilePicker", "showOpenFilePicker"]) Object.assign(window, { [name]: async () => (reached.push(name), Promise.reject(new DOMException("", "AbortError"))) })
    navigator.clipboard.write = async () => void reached.push("clipboard.write")
  })
  const opened = await editing(page, context, info, "drawing-lockdown", [LINKED, PAGE_LINKED])
  if (!opened) return
  const { root, original, viewer, canvas, errors, external } = opened
  const downloads: string[] = []
  page.on("download", (download) => downloads.push(download.suggestedFilename()))

  await page.keyboard.press("Control+F")
  const sidebar = viewer.locator(".default-sidebar")
  await expect(sidebar, "Search opens the default sidebar").toBeVisible()
  await expect(sidebar.locator(".sidebar-tab-trigger"), "whose header offers Search alone").toHaveCount(1)
  await expect(viewer.locator(".layer-ui__library")).toHaveCount(0)
  await page.keyboard.press("Escape")

  await page.keyboard.press("Control+A")
  const { x, y, width, height } = (await canvas.boundingBox())!
  await canvas.click({ button: "right", position: { x: width / 2 - 150, y: height / 2 } })
  const menu = viewer.locator(".context-menu")
  await expect(menu.locator('[data-testid="copy"]'), "the context menu still copies").toBeVisible()
  await expect(menu.locator('[data-testid="copyAsPng"], [data-testid="copyAsSvg"], [data-testid="addToLibrary"]')).toHaveCount(0)
  await page.keyboard.press("Escape")

  for (const keys of ["Control+S", "Control+Shift+S", "Control+O", "Shift+Alt+C"]) await page.keyboard.press(keys)
  await viewer.locator(".help-icon").click()
  const help = page.locator(".HelpDialog")
  await expect(help, "Help opens outside the editor's own elements").toBeVisible()
  await expect(help.locator("a"), "with no link to the web").toHaveCount(0)
  await help.locator(".Modal__background").click({ position: { x: 1, y: 1 } })
  await expect(help).toHaveCount(0)
  const showLink = async (at: number) => {
    await canvas.click({ position: { x: width / 2 + at, y: height / 2 } })
    await page.mouse.move(x + width / 2 + at + 10, y + height / 2, { steps: 4 })
  }
  await showLink(-150)
  const anchor = viewer.locator("a.excalidraw-hyperlinkContainer-link")
  await expect(anchor).toHaveAttribute("href", LINKED.link)
  await page.keyboard.press("Escape")
  await showLink(150)
  await expect(anchor).toHaveText(PAGE_LINKED.link)
  await expect(anchor, "a link no tab may open has no URL to open in one").not.toHaveAttribute("href")
  const pages = context.pages().length
  await anchor.click({ button: "middle" })
  await anchor.click({ modifiers: ["Control"] })

  expect(context.pages(), "no link opened a tab").toHaveLength(pages)
  expect(await page.evaluate(() => (window as unknown as { __reached: string[] }).__reached), "nothing saved, opened, or copied a picture").toEqual([])
  expect(downloads).toEqual([])
  await closeTab(page)
  await expect(viewer).toHaveCount(0)
  expect(await readFile(join(root, EDITED_FILE), "utf8")).toBe(original)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Has `add` add a picture and its block to the chat, opens the chat from the toast, sends `prompt`
 * there, and answers the texts and the sizes of the pictures that prompt carried. */
async function addAndSend(page: Page, prompts: Block[][], add: () => Promise<void>, prompt: string): Promise<{ texts: string[]; pictures: Size[] }> {
  await add()
  await toast(page, ADDED_TWO).last().getByRole("button", { name: "Open chat", exact: true }).click()
  await expect(page.getByTestId("attachment-chip").filter({ visible: true })).toHaveCount(2)
  const input = page.getByTestId("prompt")
  await input.fill(prompt)
  await input.press("Enter")
  const sent = () => prompts.find((blocks) => blocks.some((block) => block.text === prompt))
  await expect.poll(sent).toBeTruthy()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  return { texts: sent()!.flatMap((block) => block.resource?.text ?? []), pictures: sent()!.filter((block) => block.type === "image").map(pngSize) }
}

test("Add to chat in a drawing's tab adds a picture of the drawing and a block that names its file, and Add selection to chat, from the toolbar or the context menu, a picture of the selected shapes and a block that names each", async ({ page, context }, info) => {
  const { root, prompts, errors, external } = await drawFlow(page, context, info, "drawing-add-to-chat")
  const original = drawingFile([FILLED_BOX, FILLED_NOTE])
  const path = join(root, EDITED_FILE)
  await writeFile(path, original)
  const viewer = await openInFiles(page, EDITED_FILE)
  const addSelection = viewer.getByRole("button", { name: ADD_SELECTION, exact: true })
  const addDrawing = () => viewer.getByRole("button", { name: ADD_TO_CHAT, exact: true }).click()
  if (info.project.name !== "desktop") {
    await expectDrawn(viewer.locator("img"))
    await expect(addSelection, "a picture has no selection").toHaveCount(0)
    const { texts, pictures } = await addAndSend(page, prompts, addDrawing, ADDED_DRAWING)
    expect(texts).toEqual([drawingBlock(path)])
    expect(aspect(pictures[0]), "a picture of both shapes, one above the other").toBeLessThan(1)
    return
  }
  const canvas = viewer.locator(EDITOR_CANVAS)
  const backToDrawing = async () => {
    await page.locator(`[data-testid="file-tab"][data-path="${EDITED_FILE}"]`).click()
    await expect(canvas).toBeVisible()
  }
  await expect(canvas).toBeVisible()
  await expect(addSelection, "nothing is selected yet").toBeDisabled()
  const { width, height } = (await canvas.boundingBox())!

  const whole = await addAndSend(page, prompts, addDrawing, ADDED_DRAWING)
  expect(whole.texts).toEqual([drawingBlock(path)])
  expect(aspect(whole.pictures[0]), "a picture of both shapes, one above the other").toBeLessThan(1)

  await backToDrawing()
  await canvas.click({ position: { x: width / 2, y: height / 2 - SHAPE_OFFSET } })
  const box = await addAndSend(page, prompts, () => addSelection.click(), ADDED_BOX)
  expect(box.texts).toEqual([selectionBlock(path, [FILLED_BOX])])
  expect(aspect(box.pictures[0]), "a picture of one shape").toBeGreaterThan(1)

  await backToDrawing()
  await canvas.click({ button: "right", position: { x: width / 2, y: height / 2 + SHAPE_OFFSET } })
  const offered = viewer.locator(`.context-menu [data-testid="${OFFERED_ITEM}"]`)
  await expect(offered).toHaveText(ADD_SELECTION)
  const note = await addAndSend(page, prompts, () => offered.click(), ADDED_NOTE)
  expect(note.texts).toEqual([selectionBlock(path, [FILLED_NOTE])])

  await backToDrawing()
  await canvas.click({ button: "right", position: { x: CORNER, y: CORNER } })
  await expect(viewer.locator(".context-menu"), "the canvas's own menu").toBeVisible()
  await expect(offered, "offers no selection").toHaveCount(0)
  await page.keyboard.press("Escape")
  await closeTab(page)
  expect(await readFile(path, "utf8"), "adding to the chat writes nothing").toBe(original)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("Add to chat in a drawing tab's menu adds the picture of the drawing and the block the toolbar's does, with the shape just drawn", async ({ page, context }, info) => {
  const { root, prompts, errors, external } = await drawFlow(page, context, info, "drawing-tab-add-to-chat")
  const path = join(root, EDITED_FILE)
  await writeFile(path, drawingFile([FILLED_BOX, FILLED_NOTE]))
  const viewer = await openInFiles(page, EDITED_FILE)
  if (info.project.name !== "desktop") return
  const canvas = viewer.locator(EDITOR_CANVAS)
  await expect(canvas).toBeVisible()
  await expect(page.getByTestId("chat"), "the drawing's turn ended, so the prompts below go at once").toHaveAttribute("data-busy", "false")
  const tab = page.locator(`[data-testid="file-tab"][data-path="${EDITED_FILE}"]`)
  const fromToolbar = await addAndSend(page, prompts, () => viewer.getByRole("button", { name: ADD_TO_CHAT, exact: true }).click(), ADDED_DRAWING)
  await tab.click()
  await expect(canvas).toBeVisible()
  await drawRectangle(viewer, canvas)
  const fromMenu = await addAndSend(page, prompts, async () => {
    await tab.click({ button: "right" })
    await page.getByRole("menuitem", { name: ADD_TO_CHAT, exact: true }).click()
  }, ADDED_EDITED)

  expect(fromMenu.texts).toEqual(fromToolbar.texts)
  expect(fromMenu.pictures[0], "the picture holds the shape drawn just before").not.toEqual(fromToolbar.pictures[0])
  expect((await liveElements(root)).filter(({ type }) => type === "rectangle")).toHaveLength(2)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** The PNG `url` with the drawing `scene` in a text chunk, as Excalidraw exports a picture that
 * opens as the drawing it shows. */
function withScene(url: string, scene: string): string {
  const bytes = Buffer.from(url.slice(url.indexOf(",") + 1), "base64")
  const body = Buffer.from(`${SCENE_PNG_KEYWORD}\0${scene}`, "latin1")
  const chunk = Buffer.concat([Buffer.from(PNG_TEXT_CHUNK, "latin1"), body])
  const length = Buffer.alloc(4)
  length.writeUInt32BE(body.length)
  const checksum = Buffer.alloc(4)
  checksum.writeUInt32BE(crc32(chunk))
  const end = bytes.length - PNG_END_BYTES
  return `data:image/png;base64,${Buffer.concat([bytes.subarray(0, end), length, chunk, checksum, bytes.subarray(end)]).toString("base64")}`
}

test("the editor puts a dropped file in as an image only when its bytes are one of the type it claims, whatever its name, and a refused drop leaves the drawing and its file as they were", async ({ page, context }, info) => {
  const opened = await editing(page, context, info, "drawing-dropped")
  if (!opened) return
  const { root, original, viewer, canvas, errors, external } = opened
  const png = await page.evaluate(shadedUrl, { width: 40, height: 20 })

  await drop(canvas, { url: `data:image/png;base64,${Buffer.from(original).toString("base64")}`, name: "flow.png" })
  await expect(toast(page, IMAGE_REFUSED), "a drawing that claims to be a PNG").toBeVisible()
  await drop(canvas, { url: png, name: "photo.jpg", type: "image/jpeg" })
  await expect(toast(page, IMAGE_REFUSED).nth(1), "a PNG that claims to be a JPEG").toBeVisible()
  await expect(viewer.getByRole("status")).toHaveText(SAVED)
  expect(await readFile(join(root, EDITED_FILE), "utf8"), "a refused drop changes nothing").toBe(original)

  await drop(canvas, { url: png, name: "scene.excalidraw" })
  await expect.poll(() => shownImages(root, EDITED_FILE), "a PNG named as a drawing goes in as an image").toBe(1)
  expect((await filed(root)).elements.map(({ type }) => type)).toEqual(["rectangle", "image"])

  await drop(canvas, { url: withScene(png, drawingFile([{ ...BOX, id: "embedded", x: 500 }])), name: "flow.excalidraw.png" })
  await expect.poll(() => shownImages(root, EDITED_FILE), "a PNG that holds a whole drawing goes in as an image too").toBe(2)
  expect((await filed(root)).elements.map(({ id }) => id), "and leaves the drawing it went into as it was").not.toContain("embedded")
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a paste goes in only when the editor reads it whole: text and a spreadsheet do, and images without their files, from a URL, or over the bytes do not", async ({ page, context }, info) => {
  const requested: string[] = []
  page.on("request", (request) => requested.push(new URL(request.url()).pathname))
  const opened = await editing(page, context, info, "drawing-pasted")
  if (!opened) return
  const { root, original, canvas, errors, external } = opened
  const photo = { ...BOX, id: "pasted", type: "image", fileId: "pasted-file" }
  const big = await page.evaluate(photoUrl, { width: 1600, height: 1200 })

  await paste(page, canvas, clipboard([photo]))
  await expect(toast(page, UNFILED_IMAGE)).toBeVisible()
  await paste(page, canvas, clipboard([photo], { [photo.fileId]: { id: photo.fileId, mimeType: "image/png", dataURL: "/e2e/pasted.png" } }))
  await expect(toast(page, IMAGE_REFUSED)).toBeVisible()
  await paste(page, canvas, clipboard([photo], { [photo.fileId]: { id: photo.fileId, mimeType: "image/png", dataURL: big } }))
  await expect(toast(page, imageTooLarge(4 * 1024 * 1024))).toBeVisible()
  expect(await readFile(join(root, EDITED_FILE), "utf8")).toBe(original)
  expect(requested.filter((path) => path.startsWith("/e2e/")), "no pasted image loads from a URL").toEqual([])

  await paste(page, canvas, "a pasted note")
  await expect.poll(async () => (await filed(root)).elements.map(({ type }) => type), "plain text goes in as a text").toEqual(["rectangle", "text"])
  expect(errors).toEqual([])

  await canvas.click({ position: { x: 10, y: 10 } })
  await paste(page, canvas, "a\t1\nb\t2")
  const charts = page.locator(".PasteChartDialog")
  await expect(charts, "a spreadsheet offers its chart").toBeVisible()
  await charts.getByRole("button", { name: "Plain text", exact: true }).click()
  await expect.poll(async () => (await filed(root)).elements.map(({ type }) => type), "or goes in as its text").toEqual(["rectangle", "text", "text"])
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("an image pasted with elements that the package cannot load, though this browser decodes it, goes again with why, and the drawing stays editable", async ({ page, context }, info) => {
  await page.addInitScript((url) => {
    const accepted = atob(url.slice(url.indexOf(",") + 1))
    const decode = window.createImageBitmap.bind(window)
    window.createImageBitmap = (async (source: ImageBitmapSource, options?: ImageBitmapOptions) =>
      source instanceof Blob && String.fromCharCode(...new Uint8Array(await source.arrayBuffer())) === accepted
        ? ({ width: 2, height: 2, close: () => {} } as ImageBitmap)
        : decode(source, options)) as typeof createImageBitmap
  }, BAD_HEADER_PNG)
  const opened = await editing(page, context, info, "drawing-unloadable")
  if (!opened) return
  const { root, viewer, canvas, errors, external } = opened

  await paste(page, canvas, clipboard([{ ...UNLOADED_PHOTOS[0], x: 300 }], { [UNLOADED_IMAGE.id]: UNLOADED_IMAGE }))
  await expect(toast(page, IMAGE_UNREADABLE)).toBeVisible()
  await expect(viewer.getByRole("status")).toHaveText(SAVED)
  expect(await shownImages(root, EDITED_FILE)).toBe(0)
  await openInFiles(page, EDITED_FILE)
  await expect(canvas, "the drawing draws whole, so it opens in the editor again").toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("Reload after a conflict reads the file another program wrote, a picture with why while the editor cannot edit it, and the editor opens again once it can, and follows the file while it holds no edit", async ({ page, context }, info) => {
  const opened = await editing(page, context, info, "drawing-reload")
  if (!opened) return
  const { root, original, viewer, canvas, errors, external } = opened
  const status = viewer.getByRole("status")

  await writeFile(join(root, EDITED_FILE), drawingFile([BOX, EMBED]))
  await drawRectangle(viewer, canvas)
  const conflict = viewer.getByTestId("drawing-conflict")
  await conflict.getByRole("button", { name: RELOAD, exact: true }).click()
  await page.getByRole("dialog").getByRole("button", { name: RELOAD, exact: true }).click()
  await expect(status, "Reload reads the file from disk").toHaveText(readOnlyText([leftOutText("embeds", 1)]))
  await expectDrawn(viewer.getByRole("img"))

  await writeFile(join(root, EDITED_FILE), original)
  await expect(canvas, "the file another program put back opens in the editor").toBeVisible()
  await expect(status).toHaveText(SAVED)
  await canvas.click({ position: { x: 10, y: 10 } })
  await drawRectangle(viewer, canvas)
  await expect.poll(async () => (await filed(root)).elements.length).toBe(2)
  const shown = await canvas.elementHandle()
  await writeFile(join(root, EDITED_FILE), drawingFile([BOX, NOTE]))
  await expect.poll(() => shown!.evaluate((element) => element.isConnected), "the editor opens the file another program wrote").toBe(false)
  await canvas.click({ position: { x: 10, y: 10 } })
  await drawRectangle(viewer, canvas)
  await expect.poll(async () => (await liveElements(root)).map(({ type }) => type).sort(), "and saves the next shape over it").toEqual(["ellipse", "rectangle", "rectangle"])
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Lets every turn the scripted model holds go on. */
async function releaseModel(page: Page) {
  const { modelOrigin } = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  await page.request.post(`${modelOrigin}/release`)
}

/** The results of the tool calls the scripted model has been sent. */
async function toolResults(): Promise<string[]> {
  const log = await readFile(join(process.env.E2E_ARTIFACTS!, "model.jsonl"), "utf8").catch(() => "")
  return log.split("\n").filter(Boolean).flatMap((line) => (JSON.parse(line) as { toolResults: string[] }).toolResults)
}

/** Sends `prompt` from the chat beside the editor. */
async function sendBeside(page: Page, prompt: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
}

/** Holds each file write the page sends from here on until the function this answers runs. */
async function holdWrites(page: Page): Promise<() => void> {
  let letGo = () => {}
  const held = new Promise<void>((resolve) => (letGo = resolve))
  await page.route(
    (url) => url.pathname.endsWith(WRITE_ROUTE),
    async (route) => {
      await held
      await route.continue()
    },
  )
  return letGo
}

/** Settles once the server asks the page's editors to save, on a socket the page opens from here on. */
function editorSaveAsked(page: Page): Promise<void> {
  return new Promise((resolve) => page.on("websocket", (socket) => socket.on("framereceived", ({ payload }) => String(payload).includes(EDITOR_SAVE) && resolve())))
}

test("an agent's call that writes the drawing open in the editor holds it view-only, waits for the person's last shape to save, and its version merges in, which the person's undo, redo and save keep", async ({ page, context }, info) => {
  const asked = editorSaveAsked(page)
  const opened = await editing(page, context, info, "drawing-turns", [BOX, NOTE])
  if (!opened) return
  const { root, viewer, canvas, errors, external } = opened
  const status = viewer.getByRole("status")
  const tools = viewer.getByTestId("toolbar-rectangle")
  const shapes = async () => (await liveElements(root)).map(({ id, type, backgroundColor }) => (id === BOX.id ? `${type} ${backgroundColor}` : type)).sort()
  await canvas.click({ position: { x: 10, y: 10 } })
  await page.keyboard.press("Control+a")
  await viewer.locator('[data-openpopup="elementBackground"]').click()
  await viewer.locator(`button[title*="${PERSON_FILL}"]`).first().click()
  await page.keyboard.press("Escape")
  await expect.poll(shapes, "the person's fill saves").toEqual(["ellipse", `rectangle ${PERSON_FILL}`])
  await besideChat(page, canvas)

  try {
    await sendBeside(page, DRAWING_TURNS_PROMPT)
    await expect(page.getByText(DRAWING_TURNS_WAIT, { exact: true })).toBeVisible()
    const letWritesGo = await holdWrites(page)
    await canvas.click({ position: { x: 10, y: 10 } })
    await drawRectangle(viewer, canvas)
    await releaseModel(page)
    await expect(status, "the snippet the model writes holds the editor").toHaveText(AGENT_EDITING)
    await expect(tools, "view-only").toBeHidden()
    await expect(viewer.getByRole("button", { name: STOP, exact: true })).toBeVisible()
    await shoot(page, info, SHOTS, "agent-editing")

    await releaseModel(page)
    const replied = page.getByText(DRAWING_TURNS_REPLY, { exact: true })
    await Promise.race([asked, replied.waitFor()])
    expect((await liveElements(root)).length, "the person's shape is still on its way to the file as the call asks for it").toBe(2)
    letWritesGo()
    await expect(replied).toBeVisible()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    expect(await toolResults(), "the call read the person's shape").toContainEqual(expect.stringContaining(`${DRAWING_SEEN}3`))
    await expect(status, "the editor takes edits once the call ends").toHaveText(SAVED)
    await expect(tools).toBeVisible()
    expect(await shapes(), "the agent's version, with the person's shape").toEqual(["rectangle", `rectangle ${DRAWING_AGENT_FILL}`])

    await viewer.getByTestId("button-undo").click()
    await expect.poll(shapes, "undo takes back the person's shape alone, and the save keeps the deleted note deleted").toEqual([`rectangle ${DRAWING_AGENT_FILL}`])
    for (let step = 0; step < HISTORY_STEPS; step++) await viewer.getByTestId("button-undo").click({ force: true })
    await expect(status).toHaveText(SAVED)
    expect(await shapes(), "undo skips the person's fill, which the agent's changed since").toEqual([`rectangle ${DRAWING_AGENT_FILL}`])
    for (let step = 0; step <= HISTORY_STEPS; step++) await viewer.getByTestId("button-redo").click({ force: true })
    await expect.poll(shapes, "redo brings the person's shape back beside the agent's fill").toEqual(["rectangle", `rectangle ${DRAWING_AGENT_FILL}`])
    await expect(status).toHaveText(SAVED)
  } finally {
    await releaseModel(page)
  }
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("Stop on an editor an agent's call holds view-only stops the turn, and the editor takes edits again", async ({ page, context }, info) => {
  const opened = await editing(page, context, info, "drawing-stop")
  if (!opened) return
  const { root, viewer, canvas, errors, external } = opened
  const status = viewer.getByRole("status")
  await besideChat(page, canvas)

  try {
    await sendBeside(page, DRAWING_STOP_PROMPT)
    await expect(status).toHaveText(AGENT_EDITING)
    await expect(viewer.getByTestId("toolbar-rectangle"), "view-only").toBeHidden()
    await viewer.getByRole("button", { name: STOP, exact: true }).click()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
    await expect(status, "the editor takes edits once the turn stops").toHaveText(SAVED)
    await canvas.click({ position: { x: 10, y: 10 } })
    await drawRectangle(viewer, canvas)
    await expect.poll(async () => (await liveElements(root)).length, "the editor saves the shape").toBe(2)
    const box = (await liveElements(root)).find(({ id }) => id === BOX.id)
    expect(box?.backgroundColor, "the stopped call wrote nothing").not.toBe(DRAWING_AGENT_FILL)
  } finally {
    await releaseModel(page)
  }
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("an agent's drawing between 8 and 16 MiB keeps a whole stored version, which opens in Artifacts as its text and Save to project copies whole", async ({ page, context }, info) => {
  test.slow()
  const photo = await page.evaluate(photoUrl, { width: PHOTO.width, height: PHOTO.height })
  const photos = [0, 1, 2, 3].map((at) => ({ ...PHOTO, id: `photo-${at}`, x: at * PHOTO.width, fileId: `photo-file-${at}` }))
  const text = drawingFile(photos, Object.fromEntries(photos.map(({ fileId }) => [fileId, { id: fileId, mimeType: "image/png", dataURL: photo, created: 1 }])))
  expect(Buffer.byteLength(text), "the drawing holds more than any other file may").toBeGreaterThan(FILE_BYTES)
  const files = { [DRAWING_PHOTO_FILE]: text }
  const { root, errors, external } = await drawFlow(page, context, info, "drawing-stored", { prompt: DRAWING_PHOTO_PROMPT, reply: DRAWING_PHOTO_REPLY, files })
  await page.locator('[data-testid="nested-call"][data-tool="drawing"] .tool-toggle').click()

  const card = await latestDrawing(page)
  await card.getByRole("button", { name: "Open in Artifacts", exact: true }).click()
  const panel = page.getByTestId("media-panel")
  const viewer = panel.getByTestId("drawing-viewer")
  await expect(viewer.getByRole("status"), "too heavy to draw, it shows as its text").toHaveText(shownAsText(`${TOO_COMPLEX} images`))
  await panel.getByRole("button", { name: "Save to project", exact: true }).click()
  const dialog = page.getByTestId("save-as")
  const name = dialog.getByRole("textbox", { name: "File name" })
  // The phone opens the dialog unfocused, and the first focus selects only the name's stem.
  await name.focus()
  await name.fill(STORED_COPY)
  await expect(dialog.getByTestId("save-as-path")).toHaveText(join(root, STORED_COPY))
  await dialog.getByRole("button", { name: "Save", exact: true }).click()
  await expect(dialog).toHaveCount(0)
  expect(await readFile(join(root, STORED_COPY), "utf8"), "the copy is the drawing, whole").toBe(text)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Whether `canvas` holds any pixel that is not transparent. */
/** Whether `image` shows anything but the background in `band`, the colour at `background`: both
 * as shares of the image's sides, and a pixel counts as background within `slack` of it on each
 * channel. */
function drawnIn(image: HTMLImageElement, { band, background, slack }: { band: { left: number; top: number; width: number; height: number }; background: { left: number; top: number }; slack: number }): boolean {
  const canvas = document.createElement("canvas")
  canvas.width = image.naturalWidth
  canvas.height = image.naturalHeight
  const context = canvas.getContext("2d")!
  context.drawImage(image, 0, 0)
  const at = (share: number, side: number) => Math.floor(share * side)
  const base = context.getImageData(at(background.left, canvas.width), at(background.top, canvas.height), 1, 1).data
  const { data } = context.getImageData(at(band.left, canvas.width), at(band.top, canvas.height), at(band.width, canvas.width), at(band.height, canvas.height))
  for (let pixel = 0; pixel < data.length; pixel += 4) {
    for (let channel = 0; channel < 3; channel++) if (Math.abs(data[pixel + channel] - base[channel]) > slack) return true
  }
  return false
}

function painted(canvas: HTMLCanvasElement): boolean {
  const { data } = canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height)
  for (let at = 3; at < data.length; at += 4) if (data[at] > 0) return true
  return false
}

test("a pasted spreadsheet's chart and Plain text previews draw on canvases, within the page's style policy", async ({ page, context }, info) => {
  const opened = await editing(page, context, info, "drawing-charts")
  if (!opened) return
  const { canvas, errors, external } = opened

  await paste(page, canvas, "a\t1\nb\t2\nc\t3")
  const previews = page.locator(".PasteChartDialog .ChartPreview")
  await expect(previews.first()).toBeVisible()
  const count = await previews.count()
  expect(count, "the charts and Plain text each have a preview").toBeGreaterThan(1)
  for (let at = 0; at < count; at++) {
    const preview = previews.nth(at).locator("canvas")
    await expect(preview).toHaveCount(1)
    await expect.poll(() => preview.evaluate(painted), `${await previews.nth(at).getAttribute("aria-label")} draws`).toBe(true)
    const { height } = (await preview.boundingBox())!
    expect(height).toBeLessThanOrEqual(PREVIEW_HEIGHT)
  }
  await expect(page.locator(".PasteChartDialog svg.ChartPreview, .PasteChartDialog .ChartPreview__canvas svg")).toHaveCount(0)
  expect(errors, "the page's policy refuses nothing").toEqual([])
  expect(external).toEqual([])
})

test("a pasted spreadsheet's chart and Plain text previews of a large sheet draw on canvases of no more pixels than they show", async ({ page, context }, info) => {
  const opened = await editing(page, context, info, "drawing-large-charts")
  if (!opened) return
  const { canvas, errors, external } = opened

  await paste(page, canvas, LARGE_SHEET)
  const previews = page.locator(".PasteChartDialog .ChartPreview")
  await expect(previews.first()).toBeVisible()
  const count = await previews.count()
  expect(count, "the charts and Plain text each have a preview").toBeGreaterThan(1)
  for (let at = 0; at < count; at++) {
    const preview = previews.nth(at).locator("canvas")
    const name = await previews.nth(at).getAttribute("aria-label")
    await expect.poll(() => preview.evaluate(painted), `${name} draws`).toBe(true)
    const pixels = await preview.evaluate((drawn: HTMLCanvasElement, tallest) => {
      const ratio = window.devicePixelRatio
      return { width: drawn.width, height: drawn.height, most: { width: Math.ceil(drawn.parentElement!.clientWidth * ratio), height: Math.ceil(tallest * ratio) } }
    }, PREVIEW_HEIGHT)
    expect(pixels.width, `${name} is no wider than it shows`).toBeLessThanOrEqual(pixels.most.width)
    expect(pixels.height, `${name} is no taller than it shows`).toBeLessThanOrEqual(pixels.most.height)
  }
  expect(errors, "the page's policy refuses nothing").toEqual([])
  expect(external).toEqual([])
})

/** Holds the bytes of every file named `HELD`, and of every part of a file named `HELD_PASTE`, from
 * being read until the page runs `__releaseHeld`. */
async function holdFiles(page: Page) {
  await page.addInitScript(({ name, pasted }) => {
    const read = Blob.prototype.arrayBuffer
    const slice = Blob.prototype.slice
    const parts = new WeakSet<Blob>()
    let release = () => {}
    const held = new Promise<void>((resolve) => (release = resolve))
    const state = { __releaseHeld: () => release(), __heldReads: 0 }
    Object.assign(window, state)
    Blob.prototype.slice = function (this: Blob, ...range: Parameters<Blob["slice"]>) {
      const part = slice.apply(this, range)
      if (this instanceof File && this.name === pasted) parts.add(part)
      return part
    }
    Blob.prototype.arrayBuffer = function (this: Blob) {
      if (!parts.has(this) && !(this instanceof File && this.name === name)) return read.call(this)
      ;(window as unknown as typeof state).__heldReads++
      return held.then(() => read.call(this))
    }
  }, { name: HELD, pasted: HELD_PASTE })
}

/** Whether `HELD_PROMPT` was among the `prompts` the page sent, as each write of a file ends. */
function writes(page: Page, prompts: Block[][]): boolean[] {
  const sent: boolean[] = []
  page.on("requestfinished", (request) => {
    if (request.url().includes(WRITE_ROUTE)) sent.push(heldPromptSent(prompts))
  })
  return sent
}

const heldPromptSent = (prompts: Block[][]) => prompts.some((prompt) => prompt.some((block) => block.text === HELD_PROMPT))
const releaseHeld = (page: Page) => page.evaluate(() => (window as unknown as { __releaseHeld: () => void }).__releaseHeld())
const heldReads = (page: Page) => page.evaluate(() => (window as unknown as { __heldReads: number }).__heldReads)

test("a prompt sent while the editor verifies an image waits until the file holds it", async ({ page, context }, info) => {
  await holdFiles(page)
  const opened = await editing(page, context, info, "drawing-send-held")
  if (!opened) return
  const { root, canvas, prompts, errors, external } = opened
  const sentBeforeWrite = writes(page, prompts)
  await besideChat(page, canvas)

  await drop(canvas, { url: await page.evaluate(shadedUrl, { width: 40, height: 20 }), name: HELD })
  await expect.poll(() => heldReads(page), "the editor verifies the dropped image").toBe(1)
  await page.getByTestId("prompt").fill(HELD_PROMPT)
  await page.getByTestId("prompt").press("Enter")
  await releaseHeld(page)
  await expect.poll(() => heldPromptSent(prompts)).toBe(true)
  expect(await shownImages(root, EDITED_FILE)).toBe(1)
  expect(sentBeforeWrite.at(0), "the file took the image before the prompt went").toBe(false)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Splits the chat beside the drawing's tab, whose editor goes on there. */
async function besideChat(page: Page, canvas: Locator) {
  await page.locator(`[data-testid="file-tab"][data-path="${EDITED_FILE}"]`).click({ button: "right" })
  await page.getByRole("menuitem", { name: SPLIT_RIGHT, exact: true }).click()
  await expect(page.getByTestId("center-pane")).toHaveCount(2)
  await expect(canvas, "the editor goes on beside the chat").toBeVisible()
}

test("a prompt sent while the editor reads what type a pasted image is waits until the file holds it", async ({ page, context }, info) => {
  await holdFiles(page)
  const opened = await editing(page, context, info, "drawing-send-pasting")
  if (!opened) return
  const { root, canvas, prompts, errors, external } = opened
  const sentBeforeWrite = writes(page, prompts)
  await besideChat(page, canvas)
  await canvas.click({ position: { x: 10, y: 10 } })

  await paste(page, canvas, { url: await page.evaluate(shadedUrl, { width: 40, height: 20 }), name: HELD_PASTE })
  await expect.poll(() => heldReads(page), "the editor reads the pasted image's type").toBe(1)
  await page.getByTestId("prompt").fill(HELD_PROMPT)
  await page.getByTestId("prompt").press("Enter")
  await releaseHeld(page)
  await expect.poll(() => heldPromptSent(prompts)).toBe(true)
  expect(await shownImages(root, EDITED_FILE)).toBe(1)
  expect(sentBeforeWrite.at(0), "the file took the image before the prompt went").toBe(false)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Holds each read of the system clipboard, which hands the page `text`, or else fails as when the
 * clipboard holds nothing the page may read, until the page runs `__releaseHeld`. */
async function holdClipboard(page: Page, text?: string) {
  await page.addInitScript((text) => {
    let release = () => {}
    const held = new Promise<void>((resolve) => (release = resolve))
    const state = { __releaseHeld: () => release(), __heldReads: 0 }
    Object.assign(window, state)
    navigator.clipboard.read = async () => {
      ;(window as unknown as typeof state).__heldReads++
      await held
      if (text === undefined) throw new Error("The clipboard holds nothing to read")
      return [new ClipboardItem({ "text/plain": new Blob([text], { type: "text/plain" }) })]
    }
    navigator.clipboard.readText = async () => ""
  }, text)
}

/** Chooses Paste in the context menu of `canvas`, whose editor `viewer` shows, and waits until it
 * reads the clipboard. */
async function pasteFromMenu(page: Page, viewer: Locator, canvas: Locator) {
  const { width, height } = (await canvas.boundingBox())!
  await canvas.click({ button: "right", position: { x: width / 2 - 150, y: height / 2 } })
  await viewer.locator('.context-menu [data-testid="paste"]').click()
  await expect.poll(() => heldReads(page), "Paste reads the clipboard").toBe(1)
}

const shownTypes = ({ elements }: Filed) => elements.filter(({ isDeleted }) => !isDeleted).map(({ type }) => type)

test("a prompt sent while a paste the context menu chose reads the clipboard waits until the file holds it", async ({ page, context }, info) => {
  await holdClipboard(page, MENU_PASTED)
  const opened = await editing(page, context, info, "drawing-send-menu-paste")
  if (!opened) return
  const { root, viewer, canvas, prompts, errors, external } = opened
  const sentBeforeWrite = writes(page, prompts)
  await besideChat(page, canvas)

  await pasteFromMenu(page, viewer, canvas)
  await page.getByTestId("prompt").fill(HELD_PROMPT)
  await page.getByTestId("prompt").press("Enter")
  await releaseHeld(page)
  await expect.poll(() => heldPromptSent(prompts)).toBe(true)
  expect(sentBeforeWrite.at(0), "the file took the paste before the prompt went").toBe(false)
  expect(shownTypes(await filed(root)), "the file holds the text Paste read").toEqual(["rectangle", "text"])
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("an edit made and a mode turned on while a paste the context menu chose reads the clipboard stay when the read fails", async ({ page, context }, info) => {
  await holdClipboard(page)
  const opened = await editing(page, context, info, "drawing-failed-menu-paste")
  if (!opened) return
  const { root, viewer, canvas, errors, external } = opened

  await pasteFromMenu(page, viewer, canvas)
  await page.keyboard.press(GRID_KEYS)
  await page.keyboard.press(ZEN_KEYS)
  const exitZen = viewer.getByRole("button", { name: EXIT_ZEN, exact: true })
  await expect(exitZen, "the editor is in zen mode").toBeVisible()
  await releaseHeld(page)
  const failure = page.getByText(CLIPBOARD_UNREAD, { exact: true })
  await expect(failure, "the editor says the paste failed").toBeVisible()
  await page.locator(".Modal__background").click({ position: { x: 1, y: 1 } })
  await expect(failure).toHaveCount(0)
  await expect(exitZen, "the editor stays in zen mode").toBeVisible()
  const grid = async () => (JSON.parse(await readFile(join(root, EDITED_FILE), "utf8")) as { appState: { gridModeEnabled?: boolean } }).appState.gridModeEnabled
  await expect.poll(grid, "the file keeps the grid turned on during the read").toBe(true)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("a paste the context menu chose that reads the clipboard until the drawing's tab is closed leaves the file as it was", async ({ page, context }, info) => {
  await holdClipboard(page, MENU_PASTED)
  const opened = await editing(page, context, info, "drawing-closed-menu-paste")
  if (!opened) return
  const { root, original, viewer, canvas, errors, external } = opened

  await pasteFromMenu(page, viewer, canvas)
  await closeTab(page)
  await expect(viewer).toHaveCount(0)
  await releaseHeld(page)
  await openInFiles(page, EDITED_FILE)
  await expect(canvas).toBeVisible()
  expect(await readFile(join(root, EDITED_FILE), "utf8")).toBe(original)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** The point in the scene at the middle of the image the drawing `name` in `root` shows. */
async function imageCentre(root: string, name = EDITED_FILE): Promise<{ x: number; y: number }> {
  const image = (await filed(root, name)).elements.find(({ type, isDeleted }) => type === "image" && !isDeleted) as unknown as { x: number; y: number; width: number; height: number }
  return { x: image.x + image.width / 2, y: image.y + image.height / 2 }
}

/** Expects `centre` where a drop on the middle of the editor that opened `BOX` lands: the middle of
 * `BOX`, which the editor framed there. */
function expectDroppedOnBox(centre: { x: number; y: number }) {
  expect(Math.abs(centre.x - (BOX.x + BOX.width / 2)), "the image sits where it was dropped").toBeLessThanOrEqual(DROP_SLACK)
  expect(Math.abs(centre.y - (BOX.y + BOX.height / 2)), "the image sits where it was dropped").toBeLessThanOrEqual(DROP_SLACK)
}

test("an image dropped before the person pans and zooms, while the editor verifies it, goes in where it was dropped", async ({ page, context }, info) => {
  await holdFiles(page)
  const opened = await editing(page, context, info, "drawing-panned-held")
  if (!opened) return
  const { root, canvas, errors, external } = opened

  await drop(canvas, { url: await page.evaluate(shadedUrl, { width: 40, height: 20 }), name: HELD })
  await expect.poll(() => heldReads(page), "the editor verifies the dropped image").toBe(1)
  await page.mouse.wheel(300, 200)
  await page.keyboard.down("Control")
  await page.mouse.wheel(0, -300)
  await page.keyboard.up("Control")
  await releaseHeld(page)
  await expect.poll(() => shownImages(root, EDITED_FILE)).toBe(1)
  expectDroppedOnBox(await imageCentre(root))
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("an image dropped into a drawing whose tab is hidden before the editor verifies it goes in at a size it shows at, before a prompt sent meanwhile", async ({ page, context }, info) => {
  await holdFiles(page)
  const opened = await editing(page, context, info, "drawing-hidden-held")
  if (!opened) return
  const { root, viewer, canvas, prompts, errors, external } = opened
  const sentBeforeWrite = writes(page, prompts)

  await drop(canvas, { url: await page.evaluate(shadedUrl, { width: 40, height: 20 }), name: HELD })
  await expect.poll(() => heldReads(page), "the editor verifies the dropped image").toBe(1)
  await page.getByTestId("chat-tab").click()
  await expect(canvas, "the drawing's tab is hidden").toBeHidden()
  await page.getByTestId("prompt").fill(HELD_PROMPT)
  await page.getByTestId("prompt").press("Enter")
  await releaseHeld(page)
  await expect.poll(() => heldPromptSent(prompts)).toBe(true)
  expect(sentBeforeWrite.at(0), "the file took the image before the prompt went").toBe(false)
  const image = (await filed(root)).elements.find(({ type, isDeleted }) => type === "image" && !isDeleted) as { width: number; height: number } | undefined
  expect(image, "the file holds the image").toBeDefined()
  expect(Math.min(image!.width, image!.height), "at a size it shows at").toBeGreaterThan(0)
  expectDroppedOnBox(await imageCentre(root))

  await page.locator(`[data-testid="file-tab"][data-path="${EDITED_FILE}"]`).click()
  await expect(canvas).toBeVisible()
  await expect(viewer.getByRole("status")).toHaveText(SAVED)
  expect(await shownImages(root, EDITED_FILE), "the drawing holds it when its tab is back").toBe(1)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** Makes the file picker hand the page the image `TINY_PNG` holds, named `name`, or else, without
 * `name`, end as when the person cancels it, and count how often it opened. */
async function pickerChooses(page: Page, name?: string) {
  await page.addInitScript(({ name, url }) => {
    const bytes = Uint8Array.from(atob(url.slice(url.indexOf(",") + 1)), (char) => char.charCodeAt(0))
    const state = { __pickerOpens: 0 }
    Object.assign(window, state, {
      showOpenFilePicker: async () => {
        state.__pickerOpens += 1
        Object.assign(window, state)
        if (name === undefined) throw new DOMException("The user aborted a request.", "AbortError")
        return [{ kind: "file", name, getFile: async () => new File([bytes], name, { type: "image/png" }) }]
      },
    })
  }, { name, url: TINY_PNG })
}

/** Makes the file picker open and never answer, as one the browser dismissed without telling the
 * page, and count how often it opened. */
async function pickerNeverAnswers(page: Page) {
  await page.addInitScript(() => {
    const state = { __pickerOpens: 0 }
    Object.assign(window, state, {
      showOpenFilePicker: () => {
        state.__pickerOpens += 1
        Object.assign(window, state)
        return new Promise(() => {})
      },
    })
  })
}
const pickerOpens = (page: Page) => page.evaluate(() => (window as unknown as { __pickerOpens: number }).__pickerOpens)

test.describe("a prompt sent right after the image tool's file picker", () => {
  for (const [ended, answer] of [["is cancelled", pickerChooses], ["went away without an answer", pickerNeverAnswers]] as const)
    test(`${ended} goes at once and leaves the file as it was`, async ({ page, context }, info) => {
      await answer(page)
      const opened = await editing(page, context, info, `drawing-unpicked-${answer.name}`)
      if (!opened) return
      const { root, original, canvas, prompts, errors, external } = opened
      await besideChat(page, canvas)
      await canvas.click({ position: { x: 10, y: 10 } })

      await page.keyboard.press(IMAGE_TOOL_KEY)
      await expect.poll(() => pickerOpens(page), "the image tool opened the file picker").toBe(1)
      await page.getByTestId("prompt").fill(HELD_PROMPT)
      await page.getByTestId("prompt").press("Enter")
      await expect.poll(() => heldPromptSent(prompts)).toBe(true)
      expect(await readFile(join(root, EDITED_FILE), "utf8")).toBe(original)
      expect(errors).toEqual([])
      expect(external).toEqual([])
    })
})

test("an editor closed while an image it took from the image tool waits for its file holds no prompt afterwards", async ({ page, context }, info) => {
  await holdFiles(page)
  await pickerChooses(page, HELD)
  const opened = await editing(page, context, info, "drawing-closed-held")
  if (!opened) return
  const { root, viewer, prompts, errors, external } = opened

  await page.keyboard.press(IMAGE_TOOL_KEY)
  await expect.poll(() => heldReads(page), "the image tool put in a placeholder and verifies the image").toBe(1)
  await closeTab(page)
  await expect(viewer).toHaveCount(0)
  await page.getByTestId("prompt").fill(HELD_PROMPT)
  await page.getByTestId("prompt").press("Enter")
  await expect.poll(() => heldPromptSent(prompts), "the prompt goes at once").toBe(true)
  await expect(page.getByText(DRAWING_REPLY, { exact: true }), "and its reply comes").toHaveCount(2)
  const { elements } = await filed(root)
  expect(elements.filter(({ isDeleted }) => !isDeleted).map(({ type }) => type), "the image that never came in is not saved").toEqual(["rectangle"])
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

test("each image the editor takes shows its own bytes: a pasted one under an id the drawing gives another image, and a dropped one whose digest the drawing names another image by", async ({ page, context }, info) => {
  const resident = await page.evaluate(shadedUrl, { width: 40, height: 20 })
  const pasted = await page.evaluate(photoUrl, { width: 30, height: 30 })
  const dropped = await page.evaluate(shadedUrl, SCREENSHOT)
  const digest = createHash("sha1").update(Buffer.from(dropped.slice(dropped.indexOf(",") + 1), "base64")).digest("hex")
  const shared = { ...PHOTO, id: "resident", width: 40, height: 20, fileId: SHARED_ID }
  const named = { ...shared, id: "named", x: 100, fileId: digest }
  const flow = await drawFlow(page, context, info, "drawing-ids")
  const residentFile = (id: string) => ({ id, mimeType: "image/png", dataURL: resident, created: 1 })
  await writeFile(join(flow.root, EDITED_FILE), drawingFile([shared, named], { [SHARED_ID]: residentFile(SHARED_ID), [digest]: residentFile(digest) }))
  const viewer = await openInFiles(page, EDITED_FILE)
  if (info.project.name !== "desktop") return
  const canvas = viewer.locator(EDITOR_CANVAS)
  await expect(canvas).toBeVisible()
  await canvas.click({ position: { x: 10, y: 10 } })

  await paste(page, canvas, clipboard([{ ...shared, id: "pasted" }], { [SHARED_ID]: { id: SHARED_ID, mimeType: "image/png", dataURL: pasted } }))
  await drop(canvas, { url: dropped })
  await expect.poll(() => shownImages(flow.root, EDITED_FILE)).toBe(4)
  const { elements, files } = await filed(flow.root)
  const shown = elements.filter(({ type }) => type === "image").map(({ fileId }) => files[fileId!]!.dataURL)
  expect(shown.slice(0, 3), "the drawing's images, then the pasted one").toEqual([resident, resident, pasted])
  expect(pngSize({ data: shown[3]!.slice(shown[3]!.indexOf(",") + 1) } as Block), "the dropped image, shrunk as it went in").toEqual({ width: KEPT_SIDE, height: KEPT_SIDE / 2 })
  expect(flow.errors).toEqual([])
  expect(flow.external).toEqual([])
})

test("an image filed under an id a plain object holds as its own field keeps showing through an edit, a save, and the next opening", async ({ page, context }, info) => {
  const photo = await page.evaluate(shadedUrl, { width: 40, height: 20 })
  const opened = await editing(page, context, info, "drawing-inherited", [BOX, { ...PHOTO, x: 200, width: 40, height: 20, fileId: INHERITED_ID }], { [INHERITED_ID]: { id: INHERITED_ID, mimeType: "image/png", dataURL: photo, created: 1 } })
  if (!opened) return
  const { root, viewer, canvas, errors, external } = opened

  await viewer.getByTestId("toolbar-rectangle").click()
  const { x, y } = (await canvas.boundingBox())!
  await page.mouse.move(x + 300, y + 300)
  await page.mouse.down()
  await page.mouse.move(x + 420, y + 380, { steps: 4 })
  await page.mouse.up()
  await expect.poll(async () => (await filed(root)).elements.filter(({ type }) => type === "rectangle").length).toBe(2)
  const { elements, files } = await filed(root)
  const image = elements.find(({ type }) => type === "image")!
  expect([image.fileId === INHERITED_ID, files[image.fileId!]?.dataURL], "the image goes on under an id of its own").toEqual([false, photo])

  await openInFiles(page, EDITED_FILE)
  await expect(canvas, "and the drawing draws whole, so it opens in the editor again").toBeVisible()
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

const DECK_FILE = "deck.excalidraw"
const SLIDE_SIDE = 200
const INTRO = { id: "intro", type: "frame", x: 400, y: 0, width: SLIDE_SIDE, height: SLIDE_SIDE, name: "1 Intro" }
const GOALS = { id: "goals", type: "frame", x: 0, y: 0, width: SLIDE_SIDE, height: SLIDE_SIDE, name: "2. Goals" }
const APPENDIX = { id: "appendix", type: "frame", x: 0, y: 400, width: SLIDE_SIDE, height: SLIDE_SIDE, name: "Appendix" }
const INTRO_BOX = { ...BOX, id: "intro-box", x: 420, y: 20, width: 100, height: 60, frameId: INTRO.id }
/** An arrow from inside Intro to far past its right edge, which the slide clips at the frame. */
const CROSSING_ARROW = { id: "crossing", type: "arrow", x: 450, y: 150, width: 600, height: 0, points: [[0, 0], [600, 0]], endArrowhead: "arrow", roughness: 0, frameId: INTRO.id }
/** A filled bar Goals holds that reaches past Goals' edge into Intro's area, which the editor and
 * Intro's slide clip at Goals' edge, so it leaves Intro's slide empty there. */
const GOALS_SPILL = { id: "spill", type: "rectangle", x: 150, y: 100, width: 430, height: 30, backgroundColor: "#e03131", fillStyle: "solid", roughness: 0, frameId: GOALS.id }
/** A text in Excalidraw's own hand-drawn font, which a PDF of the deck embeds. */
const APPENDIX_TEXT = { id: "questions", type: "text", x: 20, y: 440, width: 160, height: 25, text: "Questions?", fontSize: 20, fontFamily: 5, lineHeight: 1.25, frameId: APPENDIX.id }
const DECK = [INTRO_BOX, CROSSING_ARROW, INTRO, GOALS_SPILL, GOALS, APPENDIX, APPENDIX_TEXT]
/** Parts of Intro's slide, as shares of its side: where `CROSSING_ARROW` runs, and where
 * `GOALS_SPILL` would show if it were not clipped at Goals' edge. */
const ARROW_BAND = { left: 0.3, top: 0.73, width: 0.4, height: 0.04 }
const SPILL_BAND = { left: 0.65, top: 0.52, width: 0.2, height: 0.1 }
/** Where Intro's slide shows only the background. */
const EMPTY_CORNER = { left: 0.95, top: 0.02 }
/** How far a channel may stray from the background and still count as background. */
const BACKGROUND_SLACK = 24
const DECK_CAPTIONS = ["1 / 3 1 Intro", "2 / 3 2. Goals", "3 / 3 Appendix"]
const ADDED_SLIDE = "What does this slide say?"
/** How long a held pointer stays down to point the laser, past the hold that starts it. */
const LASER_HELD_MS = 400
/** Where the page keeps the slide each deck was last presented at, as `PLACES_KEY` in `present/memory.ts`. */
const PLACES_KEY = "caudra-present-places"
const OTHER_FILE = "agenda.md"
const OTHER_TEXT = "# Agenda\n"

test("Present shows a drawing's frames as slides in number order, moved by keys, taps and swipes, with a laser that leaves the file alone, and Add slide to chat adds the slide", async ({ page, context }, info) => {
  const { root, prompts, errors, external } = await drawFlow(page, context, info, "drawing-present")
  const path = join(root, DECK_FILE)
  const text = drawingFile(DECK)
  await writeFile(path, text)
  const viewer = await openInFiles(page, DECK_FILE)
  const present = page.getByTestId("drawing-present")
  const caption = present.getByTestId("slide-caption")
  const stage = present.getByTestId("slide-stage")
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  await expect(caption).toHaveText(DECK_CAPTIONS[0])
  const picture = present.getByTestId("slide-picture")
  await expectDrawn(picture)
  expect(aspect(await naturalSize(picture)), "the slide's picture is its frame's area").toBeCloseTo(1, 1)
  expect(await picture.evaluate(drawnIn, { band: ARROW_BAND, background: EMPTY_CORNER, slack: BACKGROUND_SLACK }), "the slide draws the arrow inside it").toBe(true)
  expect(await picture.evaluate(drawnIn, { band: SPILL_BAND, background: EMPTY_CORNER, slack: BACKGROUND_SLACK }), "the pinned package clips what another frame holds at that frame's edge").toBe(false)

  const { x, y, width, height } = (await stage.boundingBox())!
  if (info.project.name === "desktop") {
    for (const [key, shown] of [["ArrowRight", 1], ["End", 2], ["PageUp", 1], ["Home", 0], [" ", 1], ["ArrowUp", 0], ["PageDown", 1], ["ArrowDown", 2], ["ArrowLeft", 1]] as const) {
      await page.keyboard.press(key)
      await expect(caption).toHaveText(DECK_CAPTIONS[shown])
    }
  } else {
    await page.touchscreen.tap(x + width - 10, y + height / 2)
    await expect(caption).toHaveText(DECK_CAPTIONS[1])
    await page.touchscreen.tap(x + 10, y + height / 2)
    await expect(caption).toHaveText(DECK_CAPTIONS[0])
    await page.mouse.move(x + width * 0.8, y + height / 2)
    await page.mouse.down()
    await page.mouse.move(x + width * 0.2, y + height / 2, { steps: 4 })
    await page.mouse.up()
    await expect(caption).toHaveText(DECK_CAPTIONS[1])
  }
  const shownBefore = await caption.textContent()

  await page.mouse.move(x + width / 2, y + height / 2)
  await page.mouse.down()
  await page.waitForTimeout(LASER_HELD_MS)
  await page.mouse.move(x + width / 2 + 40, y + height / 2 + 20, { steps: 5 })
  await expect.poll(() => present.getByTestId("laser").evaluate(painted), "the laser draws its trail").toBe(true)
  await page.mouse.up()
  await expect(caption, "pointing the laser moves no slide").toHaveText(shownBefore!)
  await expect.poll(() => present.getByTestId("laser").evaluate(painted), "the trail fades").toBe(false)
  expect(await readFile(path, "utf8"), "presenting writes nothing").toBe(text)

  await page.keyboard.press("Home")
  await expect(caption).toHaveText(DECK_CAPTIONS[0])
  const slide = await addAndSend(page, prompts, async () => {
    await present.getByRole("button", { name: ADD_SLIDE, exact: true }).click()
    await page.keyboard.press("Escape")
    await expect(present).toHaveCount(0)
  }, ADDED_SLIDE)
  expect(slide.texts, "the slide lists what it shows, not the bar Goals holds and clips").toEqual([selectionBlock(path, [INTRO_BOX, CROSSING_ARROW, INTRO])])
  expect(aspect(slide.pictures[0]), "the slide's picture, clipped to its frame").toBeCloseTo(1, 1)
  expect(await readFile(path, "utf8")).toBe(text)
  expect(errors).toEqual([])
  expect(external).toEqual([])
})

/** The deck with Intro's box shown from its first step. */
const STEPPED_DECK = DECK.map((element) => (element === INTRO_BOX ? { ...INTRO_BOX, customData: { slide: { step: 1 } } } : element))

test("Present reveals a slide's steps by key, keeps its slide and step in the address through a reload, opens the overview, the go-to box, a blank screen, and full screen by key, and moves at once when motion is reduced", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "the keys need a keyboard")
  const { root, errors } = await drawFlow(page, context, info, "drawing-present-steps")
  await writeFile(join(root, DECK_FILE), drawingFile(STEPPED_DECK))
  const viewer = await openInFiles(page, DECK_FILE)
  const present = page.getByTestId("drawing-present")
  const caption = present.getByTestId("slide-caption")
  const step = present.getByTestId("slide-step")
  const stage = present.getByTestId("slide-stage")
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  await expect(caption).toHaveText(DECK_CAPTIONS[0])
  await expect(step).toHaveText(stepPosition(0, 1))
  await expectDrawn(present.getByTestId("slide-picture"))

  await page.keyboard.press("ArrowRight")
  await expect(step).toHaveText(stepPosition(1, 1))
  await expect(stage).toHaveAttribute("data-transition", "step")
  await page.keyboard.press("ArrowRight")
  await expect(caption).toHaveText(DECK_CAPTIONS[1])
  await expect(stage).toHaveAttribute("data-transition", "fade")
  await expect(step, "Goals has no steps").toHaveCount(0)
  await page.keyboard.press("ArrowLeft")
  await expect(caption, "back from a slide's start lands on the previous slide with every step").toHaveText(DECK_CAPTIONS[0])
  await expect(step).toHaveText(stepPosition(1, 1))

  await expect.poll(() => Object.fromEntries(new URL(page.url()).searchParams)).toMatchObject({ file: DECK_FILE, present: "1", slide: "1", step: "1" })
  await page.reload()
  await expect(caption, "a reload presents the slide and step the address names").toHaveText(DECK_CAPTIONS[0])
  await expect(step).toHaveText(stepPosition(1, 1))
  await expectDrawn(present.getByTestId("slide-picture"))

  await page.keyboard.press("o")
  const overview = present.getByTestId("slide-overview")
  await expect(overview.getByRole("button")).toHaveCount(DECK_CAPTIONS.length)
  await page.keyboard.press("ArrowRight")
  await page.keyboard.press("ArrowRight")
  await page.keyboard.press("Enter")
  await expect(overview).toHaveCount(0)
  await expect(caption).toHaveText(DECK_CAPTIONS[2])

  await page.keyboard.press("g")
  await page.keyboard.type("goals")
  await page.keyboard.press("Enter")
  await expect(present.getByTestId("slide-go-to")).toHaveCount(0)
  await expect(caption).toHaveText(DECK_CAPTIONS[1])

  await page.keyboard.press("b")
  await expect(present.getByTestId("present-blank")).toHaveAttribute("data-blank", "black")
  await page.keyboard.press("ArrowRight")
  await expect(present.getByTestId("present-blank")).toHaveCount(0)
  await expect(caption, "the key that lifts the blank screen moves no slide").toHaveText(DECK_CAPTIONS[1])

  const filling = () => page.evaluate(() => document.fullscreenElement !== null)
  await page.keyboard.press("f")
  await expect.poll(filling).toBe(true)
  await page.keyboard.press("f")
  await expect.poll(filling).toBe(false)

  await page.emulateMedia({ reducedMotion: "reduce" })
  await page.keyboard.press("ArrowRight")
  await expect(caption).toHaveText(DECK_CAPTIONS[2])
  await expect(stage).toHaveAttribute("data-transition", "none")
  await expect(present.getByTestId("slide-leaving")).toHaveCount(0)

  await page.keyboard.press("Escape")
  await expect(present).toHaveCount(0)
  await expect.poll(() => new URL(page.url()).searchParams.has("present"), "leaving Present drops it from the address").toBe(false)
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  await expect(caption, "Present opens the deck at the slide it left").toHaveText(DECK_CAPTIONS[2])
  expect(errors).toEqual([])
})

const INTRO_NOTES = "Say hello.[step]Point at the box."
/** The text of the stepped deck whose Intro holds `notes`. */
function talkDeck(notes: string): string {
  return drawingFile(STEPPED_DECK.map((element) => (element === INTRO ? { ...INTRO, customData: { slide: { notes } } } : element)))
}
const TALK_DECK = talkDeck(INTRO_NOTES)
const NEW_NOTES = "Thank the hosts."
const THEIR_NOTES = "Open with the demo."
const OTHER_NOTES = "Skip the demo."
const PRESENTER_PICTURE = '[data-testid="presenter"] [data-testid="slide-picture"]'
const KEYS_SKIPPED = "the keys need a keyboard"

/** The notes of Intro in the drawing file at `path`. */
async function introNotes(path: string): Promise<string | undefined> {
  const { elements } = JSON.parse(await readFile(path, "utf8")) as { elements: { id: string; customData?: { slide?: { notes?: string } } }[] }
  return elements.find(({ id }) => id === INTRO.id)?.customData?.slide?.notes
}

/** Opens the deck at `path` in a Files tab, presents it, and turns the page into the presenter's
 * view, which opens the audience's window. */
async function presentTalk(page: Page, context: BrowserContext, path: string) {
  const viewer = await openInFiles(page, path)
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  const present = page.getByTestId("drawing-present")
  const opened = context.waitForEvent("page")
  await present.getByRole("button", { name: PRESENTER, exact: true }).click()
  const audience = await opened
  const watched = audience.getByTestId("drawing-present")
  await expect(present).toHaveAttribute("data-role", "presenter")
  await expect(watched).toHaveAttribute("data-role", "audience")
  return { present, audience, watched }
}

test("Presenter opens a window for the audience that shows the slide alone and follows the presenter's keys, marks the notes for the step shown, saves notes edited in place to the file with the slide shown throughout, and closes the audience's window when the presenter leaves", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", KEYS_SKIPPED)
  const { root, errors } = await drawFlow(page, context, info, "drawing-presenter")
  const path = join(root, DECK_FILE)
  await writeFile(path, TALK_DECK)
  const { present, audience, watched } = await presentTalk(page, context, DECK_FILE)
  await expect.poll(() => new URL(page.url()).searchParams.get("role")).toBe("presenter")
  await expect.poll(() => new URL(audience.url()).searchParams.get("role")).toBe("audience")
  await expect(watched.getByTestId("slide-caption")).toHaveText(DECK_CAPTIONS[0])
  await expectDrawn(watched.getByTestId("slide-picture"))
  for (const control of [LEAVE_PRESENTING, DRAW, ADD_SLIDE]) await expect(watched.getByRole("button", { name: control, exact: true }), "the audience's window shows no toolbar").toHaveCount(0)
  await expect(watched.getByTestId("ink-bar")).toHaveCount(0)

  const segments = present.getByTestId("notes-segment")
  await expect(segments).toHaveCount(2)
  await expect(segments.nth(0)).toHaveAttribute("data-state", "current")
  await page.keyboard.press("ArrowRight")
  await expect(segments.nth(0), "the notes before the step pass").toHaveAttribute("data-state", "past")
  await expect(segments.nth(1)).toHaveAttribute("data-state", "current")
  await page.keyboard.press("ArrowRight")
  await expect(watched.getByTestId("slide-caption"), "the audience follows the presenter").toHaveText(DECK_CAPTIONS[1])
  await audience.keyboard.press("ArrowLeft")
  await expect(present.getByTestId("talk-position"), "a key in the audience's window moves the talk").toHaveText(slidePosition(0, DECK_CAPTIONS.length))
  await expect(watched.getByTestId("slide-caption")).toHaveText(DECK_CAPTIONS[0])

  await present.getByRole("button", { name: EDIT_NOTES, exact: true }).click()
  await present.getByRole("textbox", { name: NOTES }).fill(NEW_NOTES)
  await expectDrawn(page.locator(PRESENTER_PICTURE))
  const blankFrames = await countBlankFrames(page)
  await present.getByRole("button", { name: SAVE_NOTES, exact: true }).click()
  await expect(present.getByRole("textbox", { name: NOTES })).toHaveCount(0)
  await expect.poll(() => introNotes(path)).toBe(NEW_NOTES)
  await expect(present.getByTestId("slide-notes")).toContainText(NEW_NOTES)
  await expectDrawn(page.locator(PRESENTER_PICTURE))
  expect(await blankFrames(), "the slide stays in view while the file changes under it").toBe(0)

  const closed = audience.waitForEvent("close")
  await present.getByRole("button", { name: LEAVE_PRESENTING, exact: true }).click()
  await expect(present).toHaveCount(0)
  await closed
  expect(errors).toEqual([])
})

/** Counts, from now on, the frames in which `page` shows no picture of the slide in the presenter's
 * view, and answers how to read the count. */
async function countBlankFrames(page: Page): Promise<() => Promise<number>> {
  await page.evaluate((selector) => {
    const counted = window as Window & { blankFrames?: number }
    counted.blankFrames = 0
    const look = () => {
      if (document.querySelector(selector) === null) counted.blankFrames! += 1
      requestAnimationFrame(look)
    }
    requestAnimationFrame(look)
  }, PRESENTER_PICTURE)
  return () => page.evaluate(() => (window as Window & { blankFrames?: number }).blankFrames!)
}

test("Presenter, pressed again, brings the audience's window forward rather than opening another, Page Down moves the talk from the step slider and the minutes field, and Escape in the audience's window only leaves full screen", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", KEYS_SKIPPED)
  const { root, errors } = await drawFlow(page, context, info, "drawing-presenter-keys")
  await writeFile(join(root, DECK_FILE), TALK_DECK)
  const viewer = await openInFiles(page, DECK_FILE)
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  const present = page.getByTestId("drawing-present")
  await expectDrawn(present.getByTestId("slide-picture"))
  const windows: Page[] = []
  context.on("page", (opened) => windows.push(opened))
  await page.keyboard.press("p")
  await expect.poll(() => windows.length).toBe(1)
  const audience = windows[0]!
  const watched = audience.getByTestId("drawing-present")
  await expect(watched).toHaveAttribute("data-role", "audience")
  await expect(present).toHaveAttribute("data-role", "presenter")
  await page.keyboard.press("p")

  const scrubber = present.getByRole("slider", { name: STEP_SCRUBBER, exact: true })
  await expect(scrubber).toHaveValue("0")
  await scrubber.focus()
  await page.keyboard.press("PageDown")
  await expect(scrubber, "a clicker's Page Down moves the talk while the step slider has focus").toHaveValue("1")
  await present.getByRole("spinbutton", { name: COUNTDOWN_MINUTES, exact: true }).focus()
  await page.keyboard.press("PageDown")
  await expect(present.getByTestId("talk-position"), "and while the minutes field has focus").toHaveText(slidePosition(1, DECK_CAPTIONS.length))
  await expect(watched.getByTestId("slide-caption")).toHaveText(DECK_CAPTIONS[1])

  const filling = () => audience.evaluate(() => document.fullscreenElement !== null)
  await audience.keyboard.press("f")
  await expect.poll(filling).toBe(true)
  await audience.keyboard.press("Escape")
  await expect.poll(filling).toBe(false)
  await expect(watched, "Escape in the audience's window leaves the talk on").toHaveAttribute("data-role", "audience")
  await expect(watched.getByTestId("slide-caption")).toHaveText(DECK_CAPTIONS[1])
  await expect(present).toHaveAttribute("data-role", "presenter")
  expect(windows, "Presenter brought the open audience's window forward").toHaveLength(1)
  expect(errors).toEqual([])
})

test("a second presenter's window of a talk warns that another presents it, and the audience goes on following the first", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", KEYS_SKIPPED)
  const { root, errors } = await drawFlow(page, context, info, "drawing-rival")
  await writeFile(join(root, DECK_FILE), TALK_DECK)
  const { present, watched } = await presentTalk(page, context, DECK_FILE)
  await expect.poll(() => new URL(page.url()).searchParams.get("talk")).not.toBeNull()
  const second = await context.newPage()
  await second.goto(page.url())
  const rival = second.getByTestId("drawing-present")
  await expect(rival).toHaveAttribute("data-role", "presenter")
  await expect(present.getByTestId("rival-presenter"), "the first presenter hears the second").toHaveText(RIVAL_PRESENTER)

  await second.keyboard.press("End")
  await expect(rival.getByTestId("talk-position")).toHaveText(slidePosition(2, DECK_CAPTIONS.length))
  await expect.poll(() => new URL(second.url()).searchParams.get("slide"), "the second presenter told the talk where it went").toBe(String(DECK_CAPTIONS.length))
  await page.keyboard.press("b")
  await expect(watched.getByTestId("present-blank"), "the audience follows the first presenter").toHaveAttribute("data-blank", "black")
  await expect(watched.getByTestId("slide-caption"), "and never the second").toHaveText(DECK_CAPTIONS[0])
  await expect(rival.getByTestId("rival-presenter"), "the second presenter hears the first").toHaveText(RIVAL_PRESENTER)
  expect(errors).toEqual([])
})

test("notes that change in the file while the presenter edits them wait for Use theirs, which shows them, or Save mine, which saves over them", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", KEYS_SKIPPED)
  const { root, errors } = await drawFlow(page, context, info, "drawing-notes-moved")
  const path = join(root, DECK_FILE)
  await writeFile(path, TALK_DECK)
  const { present } = await presentTalk(page, context, DECK_FILE)
  const notes = present.getByTestId("slide-notes")
  const moved = present.getByTestId("notes-moved")

  await present.getByRole("button", { name: EDIT_NOTES, exact: true }).click()
  await present.getByRole("textbox", { name: NOTES }).fill(NEW_NOTES)
  await writeFile(path, talkDeck(THEIR_NOTES))
  await present.getByRole("button", { name: SAVE_NOTES, exact: true }).click()
  await expect(moved).toBeVisible()
  expect(await introNotes(path), "the presenter's notes wait").toBe(THEIR_NOTES)
  await moved.getByRole("button", { name: USE_THEIR_NOTES, exact: true }).click()
  await expect(moved).toHaveCount(0)
  await expect(present.getByRole("textbox", { name: NOTES })).toHaveCount(0)
  await expect(notes).toContainText(THEIR_NOTES)
  expect(await introNotes(path)).toBe(THEIR_NOTES)

  await present.getByRole("button", { name: EDIT_NOTES, exact: true }).click()
  await present.getByRole("textbox", { name: NOTES }).fill(NEW_NOTES)
  await writeFile(path, talkDeck(OTHER_NOTES))
  await present.getByRole("button", { name: SAVE_NOTES, exact: true }).click()
  await expect(moved).toBeVisible()
  await moved.getByRole("button", { name: SAVE_MY_NOTES, exact: true }).click()
  await expect.poll(() => introNotes(path)).toBe(NEW_NOTES)
  await expect(moved).toHaveCount(0)
  await expect(present.getByRole("textbox", { name: NOTES })).toHaveCount(0)
  await expect(notes).toContainText(NEW_NOTES)
  expect(errors).toEqual([])
})

/** Drags the mouse across `picture` from and to the shares of its size given. */
async function strokeOver(page: Page, picture: Locator, from: [number, number], to: [number, number]) {
  const { x, y, width, height } = (await picture.boundingBox())!
  await page.mouse.move(x + width * from[0], y + height * from[1])
  await page.mouse.down()
  await page.mouse.move(x + width * to[0], y + height * to[1], { steps: 8 })
  await page.mouse.up()
}

test("Draw inks over the slide without changing the file, the audience's window shows the ink, and Keep on slide saves it into the slide's frame", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "the drag draws with a mouse")
  const { root, errors } = await drawFlow(page, context, info, "drawing-ink")
  const path = join(root, DECK_FILE)
  const text = TALK_DECK
  await writeFile(path, text)
  const viewer = await openInFiles(page, DECK_FILE)
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  const present = page.getByTestId("drawing-present")
  await expectDrawn(present.getByTestId("slide-picture"))
  await present.getByRole("button", { name: DRAW, exact: true }).click()
  await expect(present.getByTestId("ink-layer")).toHaveAttribute("data-drawing", "pen")
  await strokeOver(page, present.getByTestId("slide-picture"), [0.2, 0.2], [0.7, 0.6])
  await expect(present.getByTestId("ink-stroke")).toHaveCount(1)
  await expect(present.getByTestId("slide-caption"), "a drag in ink mode moves no slide").toHaveText(DECK_CAPTIONS[0])
  expect(await readFile(path, "utf8"), "ink stays off the file until it is kept").toBe(text)

  const opened = context.waitForEvent("page")
  await present.getByRole("button", { name: PRESENTER, exact: true }).click()
  const audience = await opened
  const watched = audience.getByTestId("drawing-present")
  await expect(watched).toHaveAttribute("data-role", "audience")
  await expectDrawn(present.getByTestId("slide-picture"))
  await expect(present.getByTestId("ink-stroke"), "the ink stays with the slide in the presenter's view").toHaveCount(1)
  await expect(watched.getByTestId("ink-stroke"), "the audience sees the presenter's ink").toHaveCount(1)
  await strokeOver(page, present.getByTestId("slide-picture"), [0.3, 0.8], [0.8, 0.8])
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(2)
  await expect(watched.getByTestId("ink-live"), "the audience ends the stroke once the presenter's ends").toHaveCount(0)
  await present.getByRole("button", { name: UNDO_INK, exact: true }).click()
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(1)
  await expect(watched.getByTestId("ink-live"), "undo takes the stroke off the audience's window too").toHaveCount(0)
  await present.getByRole("button", { name: REDO_INK, exact: true }).click()
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(2)

  await present.getByRole("button", { name: KEEP_INK, exact: true }).click()
  await expect
    .poll(async () => (JSON.parse(await readFile(path, "utf8")) as { elements: { type: string; frameId?: string }[] }).elements.filter(({ type }) => type === "freedraw").map(({ frameId }) => frameId), "the kept strokes join the slide's frame")
    .toEqual([INTRO.id, INTRO.id])
  await expect(present.getByTestId("ink-stroke"), "the slide's picture shows the kept ink in place of the layer").toHaveCount(0)
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(0)

  const scrubber = present.getByRole("slider", { name: STEP_SCRUBBER, exact: true })
  await page.keyboard.press("ArrowRight")
  await expect(scrubber).toHaveValue("1")
  await strokeOver(page, present.getByTestId("slide-picture"), [0.2, 0.5], [0.6, 0.5])
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(1)
  await page.keyboard.press("ArrowLeft")
  await expect(scrubber).toHaveValue("0")
  await expect(present.getByTestId("ink-stroke"), "ink drawn at a step hides when the talk steps back before it").toHaveCount(0)
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(0)
  await page.keyboard.press("ArrowRight")
  await expect(present.getByTestId("ink-stroke"), "and shows again at its step").toHaveCount(1)
  await expect(watched.getByTestId("ink-stroke")).toHaveCount(1)
  expect(errors).toEqual([])
})

test("Present follows the address back and forward through the page's history, closes once the address stops presenting, and a link that presents a file whose tab is open brings that tab forward", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "a phone shows one tab at a time")
  const { root, errors } = await drawFlow(page, context, info, "drawing-present-address", { files: { [OTHER_FILE]: OTHER_TEXT } })
  await writeFile(join(root, DECK_FILE), drawingFile(DECK))
  const viewer = await openInFiles(page, DECK_FILE)
  const present = page.getByTestId("drawing-present")
  const caption = present.getByTestId("slide-caption")
  const push = (search: Record<string, string>) => page.evaluate((query) => history.pushState(null, "", `${location.pathname}?${new URLSearchParams(query)}`), search)
  const addressed = () => Object.fromEntries(new URL(page.url()).searchParams)
  /** Waits until Present shows the slide at `index` and has settled there, so no write of the place
   * it left is still due when the page's history moves. */
  const shown = async (index: number, message?: string) => {
    await expect(caption, message).toHaveText(DECK_CAPTIONS[index]!)
    await expect.poll(() => page.evaluate((key) => (JSON.parse(localStorage.getItem(key) ?? "[]") as { slide: number }[])[0]?.slide, PLACES_KEY)).toBe(index)
  }
  await push(addressed())
  await viewer.getByRole("button", { name: PRESENT, exact: true }).click()
  await shown(0)
  await expect.poll(addressed).toMatchObject({ file: DECK_FILE, present: "1", slide: "1" })

  await push({ ...addressed(), slide: "2" })
  await shown(1, "Present follows the place the address moves to")
  await push({ ...addressed(), slide: "3" })
  await shown(2)
  await page.goBack()
  await shown(1, "Back moves Present to the slide the entry names")
  await page.goBack()
  await shown(0)
  await page.goForward()
  await shown(1, "and Forward")
  await page.goBack()
  await shown(0)
  await page.goBack()
  await expect(present, "an entry that presents nothing closes Present").toHaveCount(0)

  const tabs = page.getByTestId("file-tab")
  const deckTab = tabs.and(page.locator(`[data-path="${DECK_FILE}"]`))
  await deckTab.dblclick()
  await expect(deckTab, "the deck's tab stays when another file opens").not.toHaveAttribute("data-preview")
  await push({ file: OTHER_FILE })
  await expect(tabs.and(page.locator(`[data-path="${OTHER_FILE}"]`))).toHaveAttribute("aria-selected", "true")
  await expect(tabs).toHaveCount(2)
  await push({ file: DECK_FILE, present: "1" })
  await expect(caption).toHaveText(DECK_CAPTIONS[0])
  await expect(deckTab, "a link that presents an open file brings its tab forward").toHaveAttribute("aria-selected", "true")
  await expect(tabs, "rather than opening another").toHaveCount(2)
  expect(errors).toEqual([])
})

/** A PDF page of a slide, in points: CSS pixels at 72 points to 96 pixels. */
const SLIDE_POINTS = (SLIDE_SIDE * 72) / 96
const PDF_PAGE = /\/Type\s*\/Page(?!s)/g
const PDF_MEDIA_BOX = /\/MediaBox\s*\[\s*0\s+0\s+([\d.]+)\s+([\d.]+)\s*\]/g
const PDF_PAGE_OBJECT = /(\d+) 0 obj\s*<<\/Type \/Page(?!s)/g
const PDF_OUTLINE_ENTRY = /\/Title \(([^)]*)\)\s*\/Dest \[(\d+) 0 R/g
const PDF_EXCALIFONT = /\/BaseFont\s*\/(?:[A-Z]{6}\+)?Excalifont/
/** How many points a handout's notes run to: far more than fit below a slide. */
const LONG_NOTES_POINTS = 400
/** How much taller than its slide a handout page is, as `drawing-print.ts` makes it. */
const HANDOUT_HEIGHT = 1.5
const EXPORT_ROUTE = "**/drawing/export*"
const PRINT_FRAME = 'iframe[title="deck"]'
const NO_BROWSER = "No browser to print in"
/** The reason a server with no browser gives, as `EXPORT_UNAVAILABLE` in `drawing-export-menu.tsx`. */
const EXPORT_UNAVAILABLE = "export_unavailable"
/** What the page's policy refuses the package while it draws slides as SVGs in the page itself: the
 * `eval` of its font subsetter, after which it embeds the whole font, and the style attribute
 * `white-space: pre;` (this hash) of each text, which stays in the markup the slide's image reads. */
const IN_PAGE_SVG_REFUSALS = [/^Skipped glyph subsetting EvalError/, /^CSP violation script-src eval/, /^Applying inline style violates.*'sha256-z8KTzswc4v8taSUJ\/JTguDMagJvum9ej3m3yXld36bE='/, /^CSP violation style-src-attr inline/]

test("Export saves a deck as a PDF the server prints, a page of its frame's size per slide, with an outline", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "the toolbar's menu is the same on a phone")
  const { root, errors } = await drawFlow(page, context, info, "drawing-export")
  await writeFile(join(root, DECK_FILE), drawingFile(DECK))
  const viewer = await openInFiles(page, DECK_FILE)

  await viewer.getByTestId("drawing-export").click()
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("menuitem", { name: EXPORT_PDF, exact: true }).click()])

  expect(download.suggestedFilename()).toBe("deck.pdf")
  const saved = info.outputPath(download.suggestedFilename())
  await download.saveAs(saved)
  const pdf = (await readFile(saved)).toString("latin1")
  expect(pdf.startsWith("%PDF-")).toBe(true)
  expect(pdf.match(PDF_PAGE), "a page per slide").toHaveLength(DECK_CAPTIONS.length)
  const sizes = [...pdf.matchAll(PDF_MEDIA_BOX)].map(([, width, height]) => [Math.round(Number(width)), Math.round(Number(height))])
  expect(sizes, "each page is its frame's size").toEqual(DECK_CAPTIONS.map(() => [SLIDE_POINTS, SLIDE_POINTS]))
  const pages = [...pdf.matchAll(PDF_PAGE_OBJECT)].map(([, id]) => id)
  const outline = [...pdf.matchAll(PDF_OUTLINE_ENTRY)].map(([, title, page]) => [title, pages.indexOf(page)])
  expect(outline, "the outline names each slide and leads to its page").toEqual([INTRO, GOALS, APPENDIX].map(({ name }, index) => [name, index]))
  expect(pdf, "the PDF embeds the hand-drawn font Appendix's text is in").toMatch(PDF_EXCALIFONT)
  expect(errors).toEqual([])
})

test("Export saves a handout as a page per slide, each its slide with the notes below, cut where they would run past the page", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "the toolbar's menu is the same on a phone")
  const { root, errors } = await drawFlow(page, context, info, "drawing-handout")
  const notes = Array.from({ length: LONG_NOTES_POINTS }, (_, index) => `Point ${index + 1}.`).join("\n")
  await writeFile(join(root, DECK_FILE), drawingFile(DECK.map((element) => (element === INTRO ? { ...INTRO, customData: { slide: { notes } } } : element))))
  const viewer = await openInFiles(page, DECK_FILE)

  await viewer.getByTestId("drawing-export").click()
  const [download] = await Promise.all([page.waitForEvent("download"), page.getByRole("menuitem", { name: EXPORT_HANDOUT, exact: true }).click()])

  const saved = info.outputPath(download.suggestedFilename())
  await download.saveAs(saved)
  const pdf = (await readFile(saved)).toString("latin1")
  const sizes = [...pdf.matchAll(PDF_MEDIA_BOX)].map(([, width, height]) => [Math.round(Number(width)), Math.round(Number(height))])
  expect(sizes, "a page per slide, however long its notes, half again as tall as the slide").toEqual(DECK_CAPTIONS.map(() => [SLIDE_POINTS, SLIDE_POINTS * HANDOUT_HEIGHT]))
  expect(errors).toEqual([])
})

test("Export prints a PDF from the page when the server has no browser, in a frame named after the file that goes once printing ends", async ({ page, context }, info) => {
  test.skip(info.project.name !== "desktop", "the toolbar's menu is the same on a phone")
  await page.addInitScript(recordPrints)
  await page.route(EXPORT_ROUTE, (route) => route.fulfill({ status: 503, contentType: "application/json", body: JSON.stringify({ error: NO_BROWSER, reason: EXPORT_UNAVAILABLE }) }))
  const { root, errors } = await drawFlow(page, context, info, "drawing-print")
  await writeFile(join(root, DECK_FILE), drawingFile(DECK))
  const viewer = await openInFiles(page, DECK_FILE)

  await viewer.getByTestId("drawing-export").click()
  await page.getByRole("menuitem", { name: EXPORT_PDF, exact: true }).click()

  await expect.poll(() => page.evaluate(() => (window as unknown as PrintRecorder).printed)).toEqual(["deck"])
  const printed = await page.evaluate(async (selector) => {
    const doc = document.querySelector<HTMLIFrameElement>(selector)!.contentDocument!
    const images = [...doc.querySelectorAll("img")]
    const loads = (src: string) =>
      new Promise<boolean>((resolve) => {
        const probe = new Image()
        probe.onload = () => resolve(true)
        probe.onerror = () => resolve(false)
        probe.src = src
      })
    return { title: doc.title, sections: doc.querySelectorAll("section").length, drawn: images.map((image) => image.complete && image.naturalWidth > 0), released: await Promise.all(images.map(async ({ src }) => !(await loads(src)))) }
  }, PRINT_FRAME)
  expect(printed).toEqual({ title: "deck", sections: DECK_CAPTIONS.length, drawn: DECK_CAPTIONS.map(() => true), released: DECK_CAPTIONS.map(() => true) })
  await page.evaluate((selector) => document.querySelector<HTMLIFrameElement>(selector)!.contentWindow!.dispatchEvent(new Event("afterprint")), PRINT_FRAME)
  await expect(page.locator(PRINT_FRAME)).toHaveCount(0)
  expect(errors.filter((error) => !IN_PAGE_SVG_REFUSALS.some((refusal) => refusal.test(error)))).toEqual([])
})

type PrintRecorder = Window & { printed: string[] }

/** Records the title of each frame the page prints from instead of opening the print dialog. */
function recordPrints() {
  const recorder = window as unknown as PrintRecorder
  recorder.printed = []
  const { get } = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, "contentWindow")!
  Object.defineProperty(HTMLIFrameElement.prototype, "contentWindow", {
    get(this: HTMLIFrameElement) {
      const view = get!.call(this) as Window | null
      if (view) view.print = () => void recorder.printed.push(this.title)
      return view
    },
  })
}
