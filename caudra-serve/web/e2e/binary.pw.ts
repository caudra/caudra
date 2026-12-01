import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"

const IMAGE = "picture.png"
const DATA = "data.bin"
const LATIN = "latin.txt"
const LATIN_TEXT = "café crème\n"
const IMAGE_SIZE = 8
const DATA_BYTES = 1024
const OFFSET = 0x100
const SOUND = "sound.wav"
const SAMPLE_RATE = 8000
const SAMPLES = 800
const AMPLITUDE = 8000
const WAV_HEADER_BYTES = 44
const HAVE_METADATA = 1
const exec = promisify(execFile)

/** A square PNG of one colour, drawn by the page's canvas. */
async function png(page: Page, color: string): Promise<Buffer> {
  const url = await page.evaluate(({ color, size }) => {
    const canvas = document.createElement("canvas")
    canvas.width = canvas.height = size
    const context = canvas.getContext("2d")!
    context.fillStyle = color
    context.fillRect(0, 0, size, size)
    return canvas.toDataURL("image/png")
  }, { color, size: IMAGE_SIZE })
  return Buffer.from(url.slice(url.indexOf(",") + 1), "base64")
}

/** A mono 16-bit PCM WAV of a sine at `frequency`. */
function wav(frequency: number): Buffer {
  const data = Buffer.alloc(SAMPLES * 2)
  for (let index = 0; index < SAMPLES; index++) data.writeInt16LE(Math.round(Math.sin(2 * Math.PI * frequency * index / SAMPLE_RATE) * AMPLITUDE), index * 2)
  const header = Buffer.alloc(WAV_HEADER_BYTES)
  header.write("RIFF", 0)
  header.writeUInt32LE(WAV_HEADER_BYTES - 8 + data.length, 4)
  header.write("WAVEfmt ", 8)
  header.writeUInt32LE(16, 16)
  header.writeUInt16LE(1, 20)
  header.writeUInt16LE(1, 22)
  header.writeUInt32LE(SAMPLE_RATE, 24)
  header.writeUInt32LE(SAMPLE_RATE * 2, 28)
  header.writeUInt16LE(2, 32)
  header.writeUInt16LE(16, 34)
  header.write("data", 36)
  header.writeUInt32LE(data.length, 40)
  return Buffer.concat([header, data])
}

function firstDifference(old: Buffer, next: Buffer): number {
  const index = old.findIndex((byte, offset) => byte !== next[offset])
  return index === -1 ? Math.min(old.length, next.length) : index
}

test("binary diffs compare images and bytes, and binary files open in hex or as text", async ({ page }, info) => {
  test.setTimeout(120_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `binary-${info.project.name}`)
  const git = async (...args: string[]) => (await exec("git", args, { cwd: root, env: runtime.env })).stdout.trim()
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  const phone = info.project.name === "phone"
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()

  const before = await png(page, "#d03030")
  const after = await png(page, "#3050d0")
  await mkdir(root, { recursive: true })
  await writeFile(join(root, IMAGE), before)
  await writeFile(join(root, DATA), Uint8Array.from({ length: DATA_BYTES }, (_, index) => index % 256))
  await writeFile(join(root, LATIN), Buffer.from(LATIN_TEXT, "latin1"))
  await writeFile(join(root, SOUND), wav(440))
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Binary test")
  await git("config", "user.email", "binary@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", ".")
  await git("commit", "-q", "-m", "test: binary fixture")
  await writeFile(join(root, IMAGE), after)
  await writeFile(join(root, SOUND), wav(880))

  await startSession(page, root)
  const session = new URL(page.url()).pathname

  await page.goto(`${session}?panel=changes`)
  await page.getByRole("region", { name: "Changes", exact: true }).getByRole("button", { name: `Git status M ${IMAGE}`, exact: true }).click()
  await expect(page.getByTestId("diff-tab").filter({ hasText: IMAGE })).toHaveAttribute("aria-selected", "true")
  const modes = page.getByRole("radiogroup", { name: "Diff view", exact: true }).filter({ visible: true })
  const views = page.getByRole("radiogroup", { name: "Image view", exact: true }).filter({ visible: true })
  await expect(modes.getByRole("radio", { name: "Visual", exact: true })).toHaveAttribute("aria-checked", "true")
  await expect(views.getByRole("radio", { name: "Highlight", exact: true })).toHaveAttribute("aria-checked", "true")
  await expect(page.getByRole("figure", { name: "Highlight", exact: true })).toContainText("1 region, 100% of pixels changed")
  await views.getByRole("radio", { name: "2-up", exact: true }).click()
  for (const side of ["Before", "After"]) {
    const image = page.getByRole("figure", { name: side, exact: true }).getByRole("img")
    await expect.poll(() => image.evaluate((element: HTMLImageElement) => element.naturalWidth)).toBe(IMAGE_SIZE)
  }

  await views.getByRole("radio", { name: "Swipe", exact: true }).click()
  await expect(page.getByRole("slider", { name: "How much of the new side shows", exact: true })).toBeVisible()
  await expect(page.getByRole("img", { name: "After", exact: true })).toBeVisible()

  await modes.getByRole("radio", { name: "Hex", exact: true }).click()
  const diffHex = page.getByRole("grid", { name: `After: ${IMAGE}`, exact: true })
  await expect(diffHex).toBeVisible()
  await page.getByRole("button", { name: "Jump to first difference", exact: true }).click()
  await expect(page.getByRole("status").filter({ hasText: `(${firstDifference(before, after)})` })).toBeVisible()
  await page.getByRole("radio", { name: "Before", exact: true }).click()
  await expect(page.getByRole("grid", { name: `Before: ${IMAGE}`, exact: true })).toBeVisible()

  await page.goto(`${session}?panel=changes`)
  await page.getByRole("region", { name: "Changes", exact: true }).getByRole("button", { name: `Git status M ${SOUND}`, exact: true }).click()
  for (const side of ["Before", "After"]) {
    const audio = page.locator(`audio[aria-label="${side}: ${SOUND}"]`)
    await expect.poll(() => audio.evaluate((element: HTMLAudioElement) => element.readyState)).toBeGreaterThanOrEqual(HAVE_METADATA)
  }

  await page.goto(`${session}?panel=files`)
  const tree = page.getByRole("tree", { name: "Worktree files" })
  await tree.getByRole("treeitem", { name: DATA, exact: true }).click()
  const fileHex = page.getByRole("grid", { name: DATA, exact: true })
  await expect(fileHex).toBeVisible()
  await expect(page.getByText(`${DATA_BYTES.toLocaleString("en-US")} bytes`)).toBeVisible()
  await page.getByLabel("Go to offset", { exact: true }).filter({ visible: true }).fill(`0x${OFFSET.toString(16)}`)
  await page.getByLabel("Go to offset", { exact: true }).filter({ visible: true }).press("Enter")
  await expect(page.getByRole("status").filter({ hasText: `(${OFFSET})` })).toBeVisible()
  await expect(fileHex.locator(`[data-offset="${OFFSET}"][data-column="hex"]`)).toHaveText("00")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-binary-hex.png`), animations: "disabled" })

  if (phone) await page.getByRole("navigation", { name: "Workspace", exact: true }).getByRole("button", { name: "Files", exact: true }).click()
  await tree.getByRole("treeitem", { name: LATIN, exact: true }).click()
  await page.getByRole("button", { name: "View as text", exact: true }).click()
  await expect(page.getByLabel("Encoding", { exact: true })).toHaveValue("windows-1252")
  await expect(page.getByRole("textbox", { name: `Editor for ${LATIN}`, exact: true })).toContainText(LATIN_TEXT.trim())
  await page.getByLabel("Encoding", { exact: true }).selectOption("utf-8")
  await expect(page.getByRole("textbox", { name: `Editor for ${LATIN}`, exact: true })).toContainText("caf\uFFFD")
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-binary-text.png`), animations: "disabled" })

  expect(errors).toEqual([])
})
