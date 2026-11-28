import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import { drawOnImage, recordPrompts, send } from "./annotate"
import { shot } from "./grab-page"

const exec = promisify(execFile)
const IMAGE = "shot.png"
const NOTES_FILE = `${IMAGE}.caudra.json`
const IMAGE_SIZE = { width: 200, height: 100 }
const BACKGROUND = "#3050d0"
const BOX = { from: { x: 40, y: 30 }, to: { x: 160, y: 70 } }
const NOTE_TEXT = "The button sits 4 px too low"
const PROMPT = "Check the notes on the screenshot."
const RED = [239, 68, 68]
const CHANNEL_TOLERANCE = 40
/** The image's row in Files, with whatever badges follow its name. */
const IMAGE_ROW = /^shot\.png( |$)/
const NOTES_ROW = /\.caudra\.json/

/** A PNG of one colour, drawn by the page's canvas. */
async function png(page: Page): Promise<Buffer> {
  const url = await page.evaluate(({ color, width, height }) => {
    const canvas = document.createElement("canvas")
    canvas.width = width
    canvas.height = height
    const context = canvas.getContext("2d")!
    context.fillStyle = color
    context.fillRect(0, 0, width, height)
    return canvas.toDataURL("image/png")
  }, { color: BACKGROUND, ...IMAGE_SIZE })
  return Buffer.from(url.slice(url.indexOf(",") + 1), "base64")
}

/** How many pixels of the image tab show the red of a mark. */
function redPixels(page: Page) {
  return page.getByTestId("image-stage").filter({ visible: true }).locator("canvas").evaluate((canvas: HTMLCanvasElement, { red, tolerance }) => {
    if (!canvas.width) return 0
    const { data } = canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height)
    let count = 0
    for (let index = 0; index < data.length; index += 4)
      if (red.every((channel, offset) => Math.abs(data[index + offset] - channel) <= tolerance)) count++
    return count
  }, { red: RED, tolerance: CHANNEL_TOLERANCE })
}

async function savedNotes(root: string) {
  return JSON.parse(await readFile(join(root, NOTES_FILE), "utf8").catch(() => "null"))
}

test("an image's notes keep their marks and text across a reload, hide their file, and reach the chat", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  const phone = info.project.name === "phone"
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `image-notes-${info.project.name}`)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()

  const original = await png(page)
  await mkdir(root, { recursive: true })
  await writeFile(join(root, IMAGE), original)
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Image notes test")
  await git("config", "user.email", "image-notes@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: image notes fixture")
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const imageRow = tree.getByRole("treeitem", { name: IMAGE_ROW })
  const note = page.getByRole("textbox", { name: "Note 1", exact: true })

  await page.goto(`${session}?panel=files`)
  await imageRow.click()
  await page.getByRole("button", { name: "Annotate", exact: true }).click()
  const editor = page.getByRole("dialog").filter({ has: page.getByTestId("annotate-canvas") })
  await editor.getByRole("button", { name: "Rectangle", exact: true }).click()
  await drawOnImage(page, BOX.from, BOX.to)
  await editor.getByRole("button", { name: "Save notes", exact: true }).click()
  await expect(editor).toHaveCount(0)
  await expect(note).toHaveAccessibleDescription(/^\d+×\d+ at \(\d+, \d+\)$/)
  await note.fill(NOTE_TEXT)
  await note.press("Tab")
  await expect.poll(async () => (await savedNotes(root))?.notes[0]?.text).toBe(NOTE_TEXT)
  const { notes } = await savedNotes(root)
  expect(notes).toHaveLength(1)
  expect(notes[0].marks).toMatchObject([{ kind: "rect", color: "red" }])
  await shot(page, `${info.project.name}-image-notes`)

  await page.reload()
  if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click()
  await expect(imageRow.getByRole("img", { name: "Has notes", exact: true })).toBeVisible()
  await expect(tree.getByRole("treeitem", { name: NOTES_ROW })).toHaveCount(0)
  await imageRow.click()
  await expect(note).toHaveValue(NOTE_TEXT)
  await expect.poll(() => redPixels(page)).toBeGreaterThan(0)

  await page.getByRole("button", { name: "Attach to chat", exact: true }).click()
  const added = page.locator("[data-sonner-toast]").filter({ hasText: "Added 3 files to the chat" })
  await added.getByRole("button", { name: "Open chat", exact: true }).click()
  const chips = page.getByTestId("attachment-chip").filter({ visible: true })
  await expect(chips).toHaveCount(3)
  await expect(chips.filter({ hasText: "with marks" })).toHaveCount(1)
  await expect(chips.filter({ hasText: `Notes on ${IMAGE}` })).toHaveCount(1)

  const prompt = await send(page, prompts, PROMPT)
  const images = prompt.filter((block) => block.type === "image").map((block) => block.data)
  expect(images).toHaveLength(2)
  expect(images[0]).toBe(original.toString("base64"))
  const words = prompt.map((block) => block.resource?.text ?? "").find((text) => text.startsWith(`Notes on image ${JSON.stringify(IMAGE)}`))
  expect(words).toContain(`: ${JSON.stringify(NOTE_TEXT)}`)
  expect(errors).toEqual([])
})
