import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { randomBytes } from "node:crypto"
import { mkdtemp, readFile, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { promisify } from "node:util"
import { deflateSync } from "node:zlib"

const RED = [255, 0, 0]
const BLUE = [0, 0, 255]
/** How far a drawn channel may stray from the picture's. */
const CHANNEL_SLACK = 24
/** The red PNG's size in pixels, and the cells it is stretched over. */
const PNG_SIDE = 16
const IIP_COLUMNS = 8
const IIP_ROWS = 4
/** Fewer pixels than the 8×4 cells hold at any font size the page uses. */
const IIP_MIN_PIXELS = 1500
/** A blue sixel 40 pixels wide and two bands of six high. */
const SIXEL = "\x1bPq#0;2;0;0;100#0!40~-#0!40~\x1b\\"
const SIXEL_MIN_PIXELS = 300
const MODE_KEY = "caudra-terminal-mode"
/** `UNMASKED_RENDERER_WEBGL`, which the page reads to skip GPUs emulated on
 * the CPU, as the browser here is. */
const UNMASKED_RENDERER = 0x9246
const GPU_NAME = "e2e gpu"
const LOSE_CONTEXT = "WEBGL_lose_context"
/** The canvases xterm's WebGL renderer draws on, beside the image layer. */
const GPU_CANVAS = ".xterm-screen canvas:not(.xterm-image-layer)"
const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
const RGB_COLOUR_TYPE = 2
const BIT_DEPTH = 8
const RGB_CHANNELS = 3
/** A noise picture this wide and high is 3.2 MB of base64, more than the
 * 2 MiB of output a terminal keeps for pages that reconnect. */
const NOISE_SIDE = 900
/** A run of base64 this long on screen is a picture printed as text. */
const BASE64_RUN = /[A-Za-z0-9+/]{200}/
const NOISE_TIMEOUT_MS = 60_000
const MOUSE_ON = "\\033[?1000h"
const MOUSE_CLASS = /enable-mouse-events/

type Renderer = "webgl" | "dom"
type ProbeWindow = Window & { violations: string[]; contexts: WebGL2RenderingContext[] }

function crc32(bytes: Uint8Array): number {
  let crc = ~0
  for (const byte of bytes) {
    crc ^= byte
    for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1))
  }
  return ~crc >>> 0
}

function chunk(type: string, data: Uint8Array): Buffer {
  const body = Buffer.concat([Buffer.from(type, "latin1"), data])
  const length = Buffer.alloc(4)
  length.writeUInt32BE(data.length)
  const crc = Buffer.alloc(4)
  crc.writeUInt32BE(crc32(body))
  return Buffer.concat([length, body, crc])
}

/** A square PNG of one colour. */
function png(side: number, colour: number[]): Buffer {
  const header = Buffer.alloc(13)
  header.writeUInt32BE(side, 0)
  header.writeUInt32BE(side, 4)
  header.set([BIT_DEPTH, RGB_COLOUR_TYPE], 8)
  const row = [0, ...Array.from({ length: side }, () => colour).flat()]
  const pixels = Buffer.from(Array.from({ length: side }, () => row).flat())
  return Buffer.concat([
    Buffer.from(PNG_SIGNATURE),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(pixels)),
    chunk("IEND", new Uint8Array()),
  ])
}

/** An iTerm2 inline image of `picture` over `columns`×`rows` cells. */
function inlineImage(picture: Buffer, columns: number, rows: number): string {
  const options = `inline=1;size=${picture.length};width=${columns};height=${rows};preserveAspectRatio=0`
  return `\x1b]1337;File=${options}:${picture.toString("base64")}\x07`
}

/** A PNG of noise, which deflate cannot shrink. */
function noisePng(side: number): Buffer {
  const header = Buffer.alloc(13)
  header.writeUInt32BE(side, 0)
  header.writeUInt32BE(side, 4)
  header.set([BIT_DEPTH, RGB_COLOUR_TYPE], 8)
  const rows = Array.from({ length: side }, () => Buffer.concat([Buffer.of(0), randomBytes(side * RGB_CHANNELS)]))
  return Buffer.concat([
    Buffer.from(PNG_SIGNATURE),
    chunk("IHDR", header),
    chunk("IDAT", deflateSync(Buffer.concat(rows))),
    chunk("IEND", new Uint8Array()),
  ])
}

/** Files that print a red inline image and a blue sixel when `cat` reads them. */
async function pictureFiles() {
  const dir = await mkdtemp(join(tmpdir(), "e2e-images-"))
  const files = { iip: join(dir, "red.iip"), sixel: join(dir, "blue.six") }
  await writeFile(files.iip, inlineImage(png(PNG_SIDE, RED), IIP_COLUMNS, IIP_ROWS))
  await writeFile(files.sixel, SIXEL)
  return files
}

async function signIn(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
}

/** Opens a page whose terminals draw with `renderer` in `mode`, and records
 * any policy violation. */
async function openPage(page: Page, renderer: Renderer, mode: string) {
  await page.addInitScript(({ renderer, mode, modeKey, unmasked, gpu }) => {
    localStorage.setItem(modeKey, mode)
    const violations: string[] = []
    ;(window as unknown as { violations: string[] }).violations = violations
    document.addEventListener("securitypolicyviolation", (event) => violations.push(event.violatedDirective))
    if (renderer === "dom") {
      const getContext = HTMLCanvasElement.prototype.getContext
      HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, ...rest: unknown[]) {
        return kind === "webgl2" ? null : getContext.call(this, kind, ...rest)
      } as typeof getContext
      return
    }
    const contexts: WebGL2RenderingContext[] = []
    ;(window as unknown as { contexts: WebGL2RenderingContext[] }).contexts = contexts
    const getContext = HTMLCanvasElement.prototype.getContext
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, ...rest: unknown[]) {
      const context = getContext.call(this, kind, ...rest)
      if (context instanceof WebGL2RenderingContext) contexts.push(context)
      return context
    } as typeof getContext
    const getParameter = WebGL2RenderingContext.prototype.getParameter
    WebGL2RenderingContext.prototype.getParameter = function (this: WebGL2RenderingContext, name: number) {
      return name === unmasked ? gpu : getParameter.call(this, name)
    }
  }, { renderer, mode, modeKey: MODE_KEY, unmasked: UNMASKED_RENDERER, gpu: GPU_NAME })
  await signIn(page)
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  const drawn = page.locator(GPU_CANVAS)
  if (renderer === "webgl") await expect(drawn.first()).toBeAttached()
  else await expect(drawn).toHaveCount(0)
}

async function run(page: Page, command: string) {
  await page.keyboard.type(command)
  await page.keyboard.press("Enter")
}

/** The pixels of the terminal's screen within reach of `colour`. */
async function pixelsOf(page: Page, colour: number[]): Promise<number> {
  const shot = await page.locator(".xterm-screen").screenshot()
  return page.evaluate(async ({ bytes, colour, slack }) => {
    const bitmap = await createImageBitmap(new Blob([new Uint8Array(bytes)]))
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height)
    const context = canvas.getContext("2d")!
    context.drawImage(bitmap, 0, 0)
    const { data } = context.getImageData(0, 0, bitmap.width, bitmap.height)
    let count = 0
    for (let pixel = 0; pixel < data.length; pixel += 4) {
      if (colour.every((channel, index) => Math.abs(data[pixel + index] - channel) <= slack)) count++
    }
    return count
  }, { bytes: [...shot], colour, slack: CHANNEL_SLACK })
}

/** Prints both pictures and waits for the screen to show them. */
async function drawsBoth(page: Page) {
  const files = await pictureFiles()
  await run(page, `clear; cat ${files.iip}; printf '\\n\\n\\n\\n'; cat ${files.sixel}; echo`)
  await expect.poll(() => pixelsOf(page, RED)).toBeGreaterThan(IIP_MIN_PIXELS)
  await expect.poll(() => pixelsOf(page, BLUE)).toBeGreaterThan(SIXEL_MIN_PIXELS)
}

async function closeTerminal(page: Page) {
  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)
  expect(await page.evaluate(() => (window as unknown as ProbeWindow).violations)).toEqual([])
}

for (const renderer of ["webgl", "dom"] as const) {
  for (const mode of ["raw", "sync"]) {
    test(`a terminal drawn with ${renderer} in ${mode} mode shows inline images and sixels`, async ({ page }, info) => {
      test.skip(info.project.name !== "desktop", "one viewport covers images")
      const errors: string[] = []
      page.on("pageerror", (error) => errors.push(error.message))
      await openPage(page, renderer, mode)

      await drawsBoth(page)

      await closeTerminal(page)
      expect(errors).toEqual([])
    })
  }
}

for (const mode of ["raw", "sync"]) {
  test(`a page that reloads after a picture larger than the kept output shows no base64 in ${mode} mode, and keeps the modes`, async ({ page }, info) => {
    test.skip(info.project.name !== "desktop", "one viewport covers images")
    const errors: string[] = []
    page.on("pageerror", (error) => errors.push(error.message))
    await openPage(page, "dom", mode)
    const noise = join(await mkdtemp(join(tmpdir(), "e2e-images-")), "noise.iip")
    await writeFile(noise, inlineImage(noisePng(NOISE_SIDE), IIP_COLUMNS, IIP_ROWS))
    const rows = page.locator(".xterm-rows")

    await run(page, `clear; printf '${MOUSE_ON}'; cat ${noise}; echo drawn-$((6*7))`)
    await expect(rows).toContainText("drawn-42", { timeout: NOISE_TIMEOUT_MS })
    await page.reload()
    await expect(rows).toContainText("drawn-42")

    expect(await rows.textContent()).not.toMatch(BASE64_RUN)
    await expect(page.locator(".xterm")).toHaveClass(MOUSE_CLASS)
    await page.locator(".xterm-helper-textarea").focus()
    await run(page, "echo answer-$((6*7))")
    await expect(rows).toContainText("answer-42")
    await closeTerminal(page)
    expect(errors).toEqual([])
  })
}

for (const mode of ["raw", "sync"]) {
  test(`a picture past the bottom row scrolls the screen and leaves the cursor on its last row in ${mode} mode`, async ({ page }, info) => {
    test.skip(info.project.name !== "desktop", "one viewport covers images")
    await openPage(page, "dom", mode)
    const files = await pictureFiles()
    const rows = page.locator(".xterm-rows > div")

    await run(page, `clear; printf '\\033[%d;1H' $(( $(stty size | cut -d' ' -f1) - 1 )); cat ${files.iip}; echo after-$((6*7))`)

    const count = await rows.count()
    await expect.poll(async () => (await rows.allTextContents()).findIndex((row) => row.includes("after-42"))).toBe(count - 2)
    await expect.poll(() => pixelsOf(page, RED)).toBeGreaterThan(IIP_MIN_PIXELS)
    await closeTerminal(page)
  })
}

test("pictures stay on screen after WebGL loses its context", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "one viewport covers images")
  await openPage(page, "webgl", "raw")
  await drawsBoth(page)

  await page.evaluate((extension) => {
    for (const context of (window as unknown as ProbeWindow).contexts) {
      if (!context.isContextLost()) context.getExtension(extension)!.loseContext()
    }
  }, LOSE_CONTEXT)
  await expect(page.locator(GPU_CANVAS)).toHaveCount(0)
  await run(page, "echo after the loss")

  await expect.poll(() => pixelsOf(page, RED)).toBeGreaterThan(IIP_MIN_PIXELS)
  expect(await pixelsOf(page, BLUE)).toBeGreaterThan(SIXEL_MIN_PIXELS)
  await closeTerminal(page)
})
