import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { SAVE_BUTTON, grabFixture, openBrowserMenu, openBrowserTab, shot } from "./grab-page"
import { UNSCRIPTED_REPLY } from "./model"

const exec = promisify(execFile)
/** Half the size of the box drawn around the Save button, in page CSS pixels. */
const AROUND_SAVE = { x: 135, y: 28 }
const MARKS = "Marks the user drew on image"
const RED = [239, 68, 68]
const CHANNEL_TOLERANCE = 40
const sessionOf = (url: string) => decodeURIComponent(new URL(url).pathname.split("/")[2] ?? "")

type Point = { x: number; y: number }
type Block = { type: string; text?: string; data?: string; mimeType?: string; resource?: { uri: string; text?: string } }

async function startSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const project = join(runtime.project, name)
  await mkdir(project, { recursive: true })
  await exec("git", ["init", "-b", name], { cwd: project, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

function recordPrompts(page: Page) {
  const prompts: Block[][] = []
  page.on("websocket", (socket) => socket.on("framesent", ({ payload }) => {
    if (typeof payload !== "string" || !payload.includes("session/prompt")) return
    const frame = JSON.parse(payload)
    if (frame.method === "session/prompt") prompts.push(frame.params.prompt)
  }))
  return prompts
}

async function send(page: Page, prompts: Block[][], text: string) {
  const input = page.getByTestId("prompt")
  await input.fill(text)
  await input.press("Enter")
  await expect(page.getByTestId("agent-message").filter({ hasText: UNSCRIPTED_REPLY })).toBeVisible()
  await expect.poll(() => prompts.find((prompt) => prompt.some((block) => block.text === text))).toBeTruthy()
  return prompts.find((prompt) => prompt.some((block) => block.text === text))!
}

/** Drags across the editor's image between two points in its pixels. */
async function drawOnImage(page: Page, from: Point, to: Point) {
  const canvas = page.getByTestId("annotate-canvas")
  await expect(canvas).toHaveAttribute("width", /\d+/)
  const box = (await canvas.boundingBox())!
  const shown = box.width / Number(await canvas.getAttribute("width"))
  const client = (point: Point) => ({ x: box.x + point.x * shown, y: box.y + point.y * shown })
  await page.mouse.move(client(from).x, client(from).y)
  await page.mouse.down()
  await page.mouse.move(client(to).x, client(to).y, { steps: 4 })
  await page.mouse.up()
}

async function pixel(page: Page, image: Block, at: Point) {
  return page.evaluate(async ({ data, mimeType, at }) => {
    const bytes = Uint8Array.from(atob(data!), (char) => char.charCodeAt(0))
    const bitmap = await createImageBitmap(new Blob([bytes], { type: mimeType }))
    const context = new OffscreenCanvas(bitmap.width, bitmap.height).getContext("2d")!
    context.drawImage(bitmap, 0, 0)
    return Array.from(context.getImageData(Math.round(at.x), Math.round(at.y), 1, 1).data.slice(0, 3))
  }, { data: image.data, mimeType: image.mimeType, at })
}

const isRed = (rgb: number[]) => rgb.every((channel, index) => Math.abs(channel - RED[index]) <= CHANNEL_TOLERANCE)

test("a screenshot opens in the editor, and its marks reach the model on the image and as text", async ({ page }, info) => {
  test.setTimeout(120_000)
  const app = await grabFixture()
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  const scales: number[] = []
  page.on("websocket", (socket) => socket.on("framereceived", ({ payload }) => {
    if (typeof payload === "string" && payload.startsWith('{"type":"screenshot"')) scales.push(JSON.parse(payload).shot.scale)
  }))
  try {
    await startSession(page, `annotate-${info.project.name}`)
    const session = sessionOf(page.url())
    await openBrowserTab(page, app.url)
    await expect(page.frameLocator('iframe[title="DOM browser page"]').locator("#save")).toBeVisible()
    await (await openBrowserMenu(page)).getByRole("menuitem", { name: /^Send to / }).click()
    await page.locator(`[role="menuitemradio"][data-session-id="${session}"]`).click()

    await page.getByRole("button", { name: "Screenshot", exact: true }).click()
    await page.getByRole("menuitem", { name: "Visible page" }).click()
    const editor = page.getByRole("dialog")
    await expect(editor).toBeVisible()
    await editor.getByRole("button", { name: "Cancel", exact: true }).click()
    await expect(editor).toHaveCount(0)
    await expect(page.locator("[data-sonner-toast]").filter({ hasText: "visible page" })).toHaveCount(0)

    await page.getByRole("button", { name: "Screenshot", exact: true }).click()
    await page.getByRole("menuitem", { name: "Visible page" }).click()
    await expect.poll(() => scales.length).toBe(2)
    const scale = scales[1]
    await editor.getByRole("button", { name: "Rectangle", exact: true }).click()
    await drawOnImage(
      page,
      { x: (SAVE_BUTTON.x - AROUND_SAVE.x) * scale, y: (SAVE_BUTTON.y - AROUND_SAVE.y) * scale },
      { x: (SAVE_BUTTON.x + AROUND_SAVE.x) * scale, y: (SAVE_BUTTON.y + AROUND_SAVE.y) * scale }
    )
    await shot(page, `${info.project.name}-annotate-screenshot`)
    await editor.getByRole("button", { name: "Add", exact: true }).click()
    const added = page.locator("[data-sonner-toast]").filter({ hasText: "visible page with its elements" })
    await expect(added).toBeVisible()
    await added.getByRole("button", { name: "Open chat" }).click()
    await expect.poll(() => sessionOf(page.url())).toBe(session)
    await expect(page.getByTestId("attachment-chip").filter({ hasText: "with marks" })).toHaveCount(1)

    const prompt = await send(page, prompts, "Look at the box I drew.")
    const image = prompt.find((block) => block.type === "image")!
    const marks = prompt.find((block) => block.resource?.text?.startsWith(MARKS))!.resource!.text!
    expect(prompt.indexOf(image) + 1).toBe(prompt.findIndex((block) => block.resource?.text?.startsWith(MARKS)))
    expect(marks).toMatch(/- red rectangle \d+×\d+ at \(\d+, \d+\), around <button> \S*save/)
    const [, width, , x, y] = marks.match(/rectangle (\d+)×(\d+) at \((\d+), (\d+)\)/)!.map(Number)
    expect(isRed(await pixel(page, image, { x: x + width / 2, y }))).toBe(true)
    expect(isRed(await pixel(page, image, { x: SAVE_BUTTON.x * scale, y: SAVE_BUTTON.y * scale }))).toBe(false)
    expect(errors).toEqual([])
  } finally {
    await app.close()
  }
})

/** Pastes a 200 by 100 green PNG into the composer and returns its base64. */
function pasteImage(page: Page) {
  return page.getByTestId("prompt").evaluate((element) => {
    const canvas = document.createElement("canvas")
    canvas.width = 200
    canvas.height = 100
    const context = canvas.getContext("2d")!
    context.fillStyle = "#308050"
    context.fillRect(0, 0, 200, 100)
    const png = canvas.toDataURL("image/png").split(",")[1]
    const data = new DataTransfer()
    data.items.add(new File([Uint8Array.from(atob(png), (char) => char.charCodeAt(0))], "clipboard.png", { type: "image/png" }))
    element.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }))
    return png
  })
}

test("an image in the composer takes marks, and deleting them all restores it", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  await startSession(page, `annotate-composer-${info.project.name}`)
  const original = await pasteImage(page)
  const chip = page.getByTestId("attachment-chip").filter({ hasText: "clipboard.png" })
  const annotate = page.getByRole("button", { name: "Annotate clipboard.png", exact: true })
  const editor = page.getByRole("dialog")

  await annotate.click()
  await editor.getByRole("button", { name: "Size: Medium", exact: true }).click()
  await page.getByRole("menuitemradio", { name: "Extra large", exact: true }).click()
  await expect(editor.getByRole("button", { name: "Size: Extra large", exact: true })).toBeVisible()
  await drawOnImage(page, { x: 20, y: 20 }, { x: 150, y: 70 })
  await shot(page, `${info.project.name}-annotate-composer`)
  await editor.getByRole("button", { name: "Save", exact: true }).click()
  await expect(editor).toHaveCount(0)
  await expect(chip).toContainText("with marks")

  await annotate.click()
  await expect(page.getByTestId("annotate-canvas")).toHaveAttribute("width", "200")
  await editor.getByRole("button", { name: "Select", exact: true }).click()
  await drawOnImage(page, { x: 85, y: 45 }, { x: 85, y: 45 })
  await shot(page, `${info.project.name}-annotate-select`)
  await editor.getByRole("button", { name: "Delete mark", exact: true }).click()
  await editor.getByRole("button", { name: "Save", exact: true }).click()
  await expect(editor).toHaveCount(0)
  await expect(chip).not.toContainText("with marks")

  const prompt = await send(page, prompts, "Describe the plain image.")
  expect(prompt.filter((block) => block.type === "image").map((block) => block.data)).toEqual([original])
  expect(prompt.some((block) => block.resource?.text?.startsWith(MARKS))).toBe(false)
  expect(errors).toEqual([])
})

test("Excalidraw's keys pick the tool and style, zoom, duplicate, and list themselves", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  await startSession(page, `annotate-keys-${info.project.name}`)
  await pasteImage(page)
  const editor = page.getByRole("dialog").filter({ has: page.getByTestId("annotate-canvas") })
  await page.getByRole("button", { name: "Annotate clipboard.png", exact: true }).click()
  await expect(page.getByTestId("annotate-canvas")).toHaveAttribute("width", "200")
  await expect(editor.getByRole("button", { name: "Zoom to fit (now 100%)", exact: true })).toBeVisible()

  for (const key of ["r", "g", "s", "e", "ControlOrMeta+Equal"]) await page.keyboard.press(key)
  await expect(editor.getByRole("button", { name: "Rectangle", exact: true })).toHaveAttribute("aria-pressed", "true")
  await expect(editor.getByRole("button", { name: "Green", exact: true })).toHaveAttribute("aria-pressed", "true")
  await expect(editor.getByRole("button", { name: "Highlight fill", exact: true })).toHaveAttribute("aria-pressed", "true")
  await expect(editor.getByRole("button", { name: "Zoom to fit (now 125%)", exact: true })).toBeVisible()
  await page.keyboard.down("Shift")
  await drawOnImage(page, { x: 20, y: 20 }, { x: 60, y: 30 })
  await page.keyboard.up("Shift")
  for (const key of ["v", "ControlOrMeta+a", "ControlOrMeta+d"]) await page.keyboard.press(key)
  await shot(page, `${info.project.name}-annotate-keys`)

  await page.keyboard.press("?")
  const help = page.getByRole("dialog", { name: "Image editor shortcuts" })
  await expect(help).toContainText("Zoom to selection")
  await shot(page, `${info.project.name}-annotate-help`)
  await page.keyboard.press("Escape")
  await expect(help).toHaveCount(0)
  await editor.getByRole("button", { name: "Save", exact: true }).click()
  await expect(editor).toHaveCount(0)

  const prompt = await send(page, prompts, "Look at the two squares.")
  const marks = prompt.find((block) => block.resource?.text?.startsWith(MARKS))!.resource!.text!
  expect(marks).toContain("- green highlighted rectangle 40×40 at (20, 20)")
  expect(marks).toContain("- green highlighted rectangle 40×40 at (28, 28)")
  expect(errors).toEqual([])
})
