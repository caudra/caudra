import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PAGE_EDGE, PDF_CHANGED, pageName } from "../client/src/annotate/pdf"
import { WITH_MARKS } from "../client/src/composer/draft"
import { startSession } from "./actions"
import { drawOnImage, recordPrompts, send, type Point } from "./annotate"
import { shot } from "./grab-page"
import { pdfFile, type PdfPage } from "./pdf"

const exec = promisify(execFile)
const PDF = "report.pdf"
const LARGE_PDF = "large-report.pdf"
const PDF_TYPE = "application/pdf"
const PNG_TYPE = "image/png"
const FIRST_HEADING = "Plain first page"
const TURNED_HEADING = "Turned page"
const STREAMED_HEADING = "Streamed page"
const REWRITTEN_HEADING = "Rewritten page"
/** The second page's crop box, 320 units wide and 400 tall, as [left, bottom, right, top]. */
const CROP_BOX = [30, 380, 350, 780] as const
const CROP_HEIGHT = CROP_BOX[3] - CROP_BOX[1]
const PAGES: PdfPage[] = [
  { lines: [FIRST_HEADING, "Its notes are on the next page."] },
  { lines: [TURNED_HEADING, "Cropped, and turned a quarter."], rotate: 90, cropBox: CROP_BOX }
]
/** Past the 8 MiB a read holds, so the tab streams it. */
const LARGE_BYTES = 9 * 1024 * 1024
/** A quarter turn shows the crop box's height across, so the editor draws 4 pixels to a unit. */
const EDITOR_SCALE = PAGE_EDGE / CROP_HEIGHT
const EDITOR_HEIGHT = (CROP_BOX[2] - CROP_BOX[0]) * EDITOR_SCALE
/** A box around the turned page's heading, which sits 20 units from the crop box's left and 60
 * below its top, in the page's own units: from the top left of its crop box, with the turn undone. */
const NOTE_BOX = { x: 10, y: 30, width: 170, height: 40 }
/** `NOTE_BOX` as the editor draws it, corner to corner. */
const DRAWN = { from: turned({ x: NOTE_BOX.x, y: NOTE_BOX.y + NOTE_BOX.height }), to: turned({ x: NOTE_BOX.x + NOTE_BOX.width, y: NOTE_BOX.y }) }
/** `DRAWN` as shares of the turned page's width and height. */
const DRAWN_SHARE: Box = {
  left: DRAWN.from.x / PAGE_EDGE,
  top: DRAWN.from.y / EDITOR_HEIGHT,
  right: DRAWN.to.x / PAGE_EDGE,
  bottom: DRAWN.to.y / EDITOR_HEIGHT
}
/** A box on the streamed page, in the editor's pixels. */
const STREAMED_DRAWN = { from: { x: 100, y: 100 }, to: { x: 600, y: 300 } }
const WHOLE: Box = { left: 0, top: 0, right: 1, bottom: 1 }
const UNIT_TOLERANCE = 2
const SHARE_TOLERANCE = 0.02
const NOTE_TEXT = "The heading reads sideways"
const PROMPT = "Check the notes on the report."
const RED = [239, 68, 68]
const INK = [0, 0, 0]
const CHANNEL_TOLERANCE = 40
/** How far past a mark's sides to look for the text it marks. */
const AROUND_SHARE = 0.05
const PDF_ROW = /^report\.pdf( |$)/
const NOTES_ROW = /\.caudra\.json/
/** pdf.js's worker cancels every range reader of a document it closes and drops the promise, which
 * rejects again for a range the server refused. */
const PDF_WORKER_REFUSAL = "ResponseException"

type Box = { left: number; top: number; right: number; bottom: number }

/** Where a point `x` units from the crop box's left and `y` below its top shows once the page is
 * turned a quarter clockwise, in the editor's pixels. */
function turned({ x, y }: Point): Point {
  return { x: (CROP_HEIGHT - y) * EDITOR_SCALE, y: x * EDITOR_SCALE }
}

function sha256(bytes: Buffer) {
  return createHash("sha256").update(bytes).digest("hex")
}

async function savedNotes(root: string, file: string) {
  return JSON.parse(await readFile(join(root, `${file}.caudra.json`), "utf8").catch(() => "null"))
}

/** Where the picture at `url` shows `color` within `area`, as shares of its width and height. */
function colorBox(page: Page, url: string, color: number[], area: Box = WHOLE): Promise<Box | null> {
  return page.evaluate(async ({ url, color, area, tolerance }) => {
    const image = new Image()
    image.src = url
    await image.decode()
    const canvas = document.createElement("canvas")
    canvas.width = image.naturalWidth
    canvas.height = image.naturalHeight
    const context = canvas.getContext("2d")!
    context.drawImage(image, 0, 0)
    const { data } = context.getImageData(0, 0, canvas.width, canvas.height)
    let box: { left: number; top: number; right: number; bottom: number } | null = null
    for (let index = 0; index < data.length; index += 4) {
      const x = (index / 4) % canvas.width
      const y = Math.floor(index / 4 / canvas.width)
      const inside = x >= area.left * canvas.width && x < area.right * canvas.width && y >= area.top * canvas.height && y < area.bottom * canvas.height
      if (!inside || !color.every((channel, offset) => Math.abs(data[index + offset] - channel) <= tolerance)) continue
      box = box
        ? { left: Math.min(box.left, x), top: Math.min(box.top, y), right: Math.max(box.right, x + 1), bottom: Math.max(box.bottom, y + 1) }
        : { left: x, top: y, right: x + 1, bottom: y + 1 }
    }
    return box && { left: box.left / canvas.width, top: box.top / canvas.height, right: box.right / canvas.width, bottom: box.bottom / canvas.height }
  }, { url, color, area, tolerance: CHANNEL_TOLERANCE })
}

function dataUrl(canvas: Locator): Promise<string> {
  return canvas.evaluate((element: HTMLCanvasElement) => element.toDataURL())
}

/** `box`, once it is checked to lie within `SHARE_TOLERANCE` of `expected` on every side. */
function expectNear(box: Box | null, expected: Box): Box {
  expect(box).not.toBeNull()
  for (const side of ["left", "top", "right", "bottom"] as const) expect(Math.abs(box![side] - expected[side]), side).toBeLessThanOrEqual(SHARE_TOLERANCE)
  return box!
}

/** Marks `from` to `to` on the page shown with a rectangle, in the editor's pixels, and saves it. */
async function annotate(page: Page, from: Point, to: Point) {
  await page.getByRole("button", { name: "Annotate", exact: true }).click()
  const editor = page.getByRole("dialog").filter({ has: page.getByTestId("annotate-canvas") })
  await expect(page.getByTestId("annotate-canvas")).toHaveAttribute("data-placed", "")
  await editor.getByRole("button", { name: "Rectangle", exact: true }).click()
  await drawOnImage(page, from, to)
  await editor.getByRole("button", { name: "Save notes", exact: true }).click()
  await expect(editor).toHaveCount(0)
}

async function serve(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  return { root, git }
}

test("a PDF's notes keep their place on a turned, cropped page, show from the list, and reach the chat", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  const phone = info.project.name === "phone"
  const { root, git } = await serve(page, `pdf-notes-${info.project.name}`)
  const pdf = pdfFile(PAGES, { binary: true })
  await writeFile(join(root, PDF), pdf)
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "PDF notes test")
  await git("config", "user.email", "pdf-notes@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: PDF notes fixture")
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const pdfRow = tree.getByRole("treeitem", { name: PDF_ROW })
  const viewer = page.getByTestId("pdf-viewer").filter({ visible: true })
  const pageNumber = viewer.getByRole("spinbutton", { name: "Page number" })
  const shown = viewer.locator('[data-testid="pdf-page"][data-current]')
  const marks = shown.getByTestId("pdf-marks")
  const note = page.getByRole("textbox", { name: "Note 1", exact: true })
  const stale = page.getByRole("status").filter({ hasText: PDF_CHANGED })

  await page.goto(`${session}?panel=files`)
  await pdfRow.click()
  await expect(shown.locator(".textLayer")).toContainText(FIRST_HEADING)
  await viewer.getByRole("button", { name: "Next page", exact: true }).click()
  await expect(shown.locator(".textLayer")).toContainText(TURNED_HEADING)
  await annotate(page, DRAWN.from, DRAWN.to)
  await expect(note).toHaveAccessibleDescription(/^page 2, \d+×\d+ at \(\d+, \d+\)$/)
  await note.fill(NOTE_TEXT)
  await note.press("Tab")
  await expect.poll(async () => (await savedNotes(root, PDF))?.notes[0]?.text).toBe(NOTE_TEXT)
  const { source, notes } = await savedNotes(root, PDF)
  expect(source).toMatchObject({ name: PDF, media: "pdf", pages: PAGES.length, sha256: sha256(pdf) })
  expect(notes).toHaveLength(1)
  expect(notes[0].target).toMatchObject({ type: "pdf", page: 2 })
  for (const key of ["x", "y", "width", "height"] as const)
    expect(Math.abs(notes[0].target.box[key] - NOTE_BOX[key]), key).toBeLessThanOrEqual(UNIT_TOLERANCE)
  await shot(page, `${info.project.name}-pdf-notes`)

  await page.reload()
  if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click()
  await expect(pdfRow.getByRole("img", { name: "Has notes", exact: true })).toBeVisible()
  await expect(tree.getByRole("treeitem", { name: NOTES_ROW })).toHaveCount(0)
  await pdfRow.click()
  await expect(note).toHaveValue(NOTE_TEXT)
  await expect(shown.locator(".textLayer")).toContainText(FIRST_HEADING)
  await expect(marks).toHaveCount(0)
  await expect(viewer.locator('[data-page="2"]').getByTestId("pdf-marks"), "a note's marks show on its page while another is current").toHaveCount(1)
  const show = page.getByRole("button", { name: "Show note 1", exact: true })
  await show.hover()
  await show.focus()
  await expect(pageNumber).toHaveValue("1")
  await show.press("Enter")
  await expect(pageNumber).toHaveValue("2")
  await expect(shown.locator(".textLayer")).toContainText(TURNED_HEADING)
  const marked = async () => colorBox(page, await dataUrl(marks), RED)
  await expect.poll(marked).not.toBeNull()
  const overlay = expectNear(await marked(), DRAWN_SHARE)
  const around = { ...WHOLE, left: overlay.left - AROUND_SHARE, right: overlay.right + AROUND_SHARE }
  const heading = await colorBox(page, await dataUrl(shown.getByLabel("Page 2", { exact: true })), INK, around)
  expect(heading, "the heading's ink lies inside the mark").not.toBeNull()
  expect(heading!.left).toBeGreaterThan(overlay.left)
  expect(heading!.right).toBeLessThan(overlay.right)
  expect(heading!.top).toBeGreaterThan(overlay.top)
  expect(heading!.bottom).toBeLessThan(overlay.bottom)
  await shot(page, `${info.project.name}-pdf-notes-shown`)

  await viewer.getByRole("button", { name: "Attach to chat", exact: true }).click()
  const added = page.locator("[data-sonner-toast]").filter({ hasText: "Added 3 files to the chat" })
  await added.getByRole("button", { name: "Open chat", exact: true }).click()
  const chips = page.getByTestId("attachment-chip").filter({ visible: true })
  await expect(chips).toHaveCount(3)
  await expect(chips.filter({ hasText: `${pageName(PDF, 2)}${WITH_MARKS}` })).toHaveCount(1)
  await expect(chips.filter({ hasText: `Notes on ${PDF}` })).toHaveCount(1)

  const prompt = await send(page, prompts, PROMPT)
  expect(prompt.find((block) => block.resource?.mimeType === PDF_TYPE)?.resource?.blob).toBe(pdf.toString("base64"))
  const images = prompt.filter((block) => block.type === "image")
  expect(images).toHaveLength(1)
  expect(images[0].mimeType).toBe(PNG_TYPE)
  const picture = Buffer.from(images[0].data!, "base64")
  expect({ width: picture.readUInt32BE(16), height: picture.readUInt32BE(20) }).toEqual({ width: PAGE_EDGE, height: EDITOR_HEIGHT })
  expectNear(await colorBox(page, `data:${PNG_TYPE};base64,${images[0].data}`, RED), DRAWN_SHARE)
  const words = prompt.map((block) => block.resource?.text ?? "").find((text) => text.startsWith(`Notes on PDF ${JSON.stringify(PDF)}`))
  expect(words).toContain(`- Note 1 on page 2, `)
  expect(words).toContain(`: ${JSON.stringify(NOTE_TEXT)}`)

  await page.goto(`${session}?file=${PDF}`)
  await expect(shown.locator(".textLayer")).toContainText(FIRST_HEADING)
  await expect(note).toHaveValue(NOTE_TEXT)
  await expect(stale).toHaveCount(0)
  // An ASCII PDF opens as text in Files, and keeps its notes all the same.
  await writeFile(join(root, PDF), pdfFile([{ lines: [REWRITTEN_HEADING] }, PAGES[1]]))
  await expect(stale).toBeVisible()
  await expect(shown.locator(".textLayer")).toContainText(REWRITTEN_HEADING)
  expect(errors).toEqual([])
})

test("notes on a PDF too large to read whole keep the hash of the version the tab streams", async ({ page }, info) => {
  test.setTimeout(180_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const { root, git } = await serve(page, `pdf-notes-stream-${info.project.name}`)
  await git("init", "-q", "-b", "main")
  const large = pdfFile([{ lines: [STREAMED_HEADING] }], { bytes: LARGE_BYTES })
  await writeFile(join(root, LARGE_PDF), large)
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  const shown = page.getByTestId("pdf-page").filter({ visible: true })
  const stale = page.getByRole("status").filter({ hasText: PDF_CHANGED })

  await page.goto(`${session}?file=${LARGE_PDF}`)
  await expect(shown.locator(".textLayer")).toContainText(STREAMED_HEADING)
  await annotate(page, STREAMED_DRAWN.from, STREAMED_DRAWN.to)
  await expect.poll(async () => (await savedNotes(root, LARGE_PDF))?.notes.length).toBe(1)
  expect((await savedNotes(root, LARGE_PDF)).source).toMatchObject({ name: LARGE_PDF, media: "pdf", pages: 1, sha256: sha256(large) })
  await expect(page.getByTestId("pdf-marks")).toHaveCount(1)
  await expect(stale).toHaveCount(0)

  await writeFile(join(root, LARGE_PDF), pdfFile([{ lines: [REWRITTEN_HEADING] }], { bytes: LARGE_BYTES }))
  await expect(shown.locator(".textLayer")).toContainText(REWRITTEN_HEADING)
  await expect(stale).toBeVisible()
  expect(errors.filter((error) => error !== PDF_WORKER_REFUSAL)).toEqual([])
})
