import { expect, test, type Locator, type Page, type Route } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { CHANGED_ON_DISK } from "../client/src/workbench/model"
import { startSession } from "./actions"
import { previewWav } from "./model"

const exec = promisify(execFile)
const MIB = 1024 * 1024
/** Past the 8 MiB a read holds. */
const LARGE_BYTES = 9 * MIB
const REWRITTEN_BYTES = 10 * MIB
const PDF = "large-report.pdf"
const WAV = "large-take.wav"
const PAGES = ["First streamed page", "Second streamed page", "Third streamed page"]
const REWRITTEN_PAGE = "Rewritten first page"
const WAV_HEADER_BYTES = 44
/** What `previewWav` plays in a second: 8 kHz of 8-bit mono. */
const WAV_BYTES_PER_SECOND = 8000
/** How near a time may lie to what a player buffered and still count as outside it. */
const BUFFER_MARGIN_SECONDS = 5
/** A few of the viewer's 256 KiB ranges, far below the file. */
const MOVED_LIMIT = 2 * MIB
const PREVIEW = /\/worktrees\/[^/]+\/preview\?/
const PLAY = /\/worktrees\/[^/]+\/play\?/
const VERSIONED_PLAY = /\/play\?.*v=[0-9a-f]{32}&ticket=/
/** pdf.js's worker cancels every range reader of a document it closes and drops the promise, which
 * rejects again for a range the server refused. */
const PDF_WORKER_REFUSAL = "ResponseException"

type Range = { url: string; start: number; bytes: number }

/** A PDF of `pages` past `bytes`. An unreferenced stream follows each page's contents, so the
 * pages after the first, and the cross-reference table, lie a share of `bytes` apart, and a viewer
 * reads each in a range of its own. */
function largePdf(pages: string[], bytes: number): Buffer {
  const font = 3 + pages.length * 2
  const filler = " ".repeat(Math.ceil(bytes / pages.length))
  const offsets: number[] = []
  let pdf = "%PDF-1.4\n"
  const add = (id: number, body: string) => {
    offsets[id] = pdf.length
    pdf += `${id} 0 obj\n${body}\nendobj\n`
  }
  const stream = (data: string) => `<< /Length ${data.length} >>\nstream\n${data}\nendstream`
  add(1, "<< /Type /Catalog /Pages 2 0 R >>")
  add(2, `<< /Type /Pages /Kids [${pages.map((_, index) => `${3 + index * 2} 0 R`).join(" ")}] /Count ${pages.length} >>`)
  add(font, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
  for (const index of pages.keys())
    add(3 + index * 2, `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 ${font} 0 R >> >> /Contents ${4 + index * 2} 0 R >>`)
  for (const [index, title] of pages.entries()) {
    add(4 + index * 2, stream(`BT /F1 26 Tf 50 720 Td (${title}) Tj ET`))
    add(font + 1 + index, stream(filler))
  }
  const xref = pdf.length
  pdf += `xref\n0 ${offsets.length}\n0000000000 65535 f \n${offsets
    .slice(1)
    .map((offset) => `${String(offset).padStart(10, "0")} 00000 n \n`)
    .join("")}trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`
  return Buffer.from(pdf)
}

/** A take in `previewWav`'s format, `bytes` long. */
function largeWav(bytes: number): Buffer {
  const wav = Buffer.alloc(bytes, 64)
  previewWav().copy(wav, 0, 0, WAV_HEADER_BYTES)
  wav.writeUInt32LE(bytes - 8, 4)
  wav.writeUInt32LE(bytes - WAV_HEADER_BYTES, 40)
  return wav
}

function seconds(bytes: number) {
  return (bytes - WAV_HEADER_BYTES) / WAV_BYTES_PER_SECOND
}

/** Holds every probe of a preview until the caller lets it go, so the tab keeps the version it
 * shows while the file changes under it. */
async function holdProbes(page: Page): Promise<Route[]> {
  const held: Route[] = []
  await page.route(PREVIEW, (route) => (route.request().method() === "HEAD" ? void held.push(route) : route.fallback()))
  return held
}

async function playedVersion(audio: Locator) {
  return new URL((await audio.getAttribute("src"))!, "http://localhost").searchParams.get("v")
}

/** The earliest twentieth of `audio` that nothing it buffered reaches. */
async function unbuffered(audio: Locator): Promise<number> {
  return audio.evaluate((element: HTMLAudioElement, margin) => {
    const { buffered, duration } = element
    const reached = (time: number) =>
      Array.from({ length: buffered.length }, (_, index) => index).some(
        (index) => buffered.start(index) - margin <= time && time <= buffered.end(index) + margin
      )
    return Array.from({ length: 19 }, (_, index) => ((index + 1) * duration) / 20).find((time) => !reached(time)) ?? Number.NaN
  }, BUFFER_MARGIN_SECONDS)
}

test("Files streams PDFs and audio past what a read holds, in ranges of the version it shows", async ({ page }, info) => {
  test.setTimeout(180_000)
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, `media-stream-${info.project.name}`)
  await mkdir(root)
  await exec("git", ["init", "-b", "stream-fixtures"], { cwd: root, env: runtime.env })
  await writeFile(join(root, PDF), largePdf(PAGES, LARGE_BYTES))
  await writeFile(join(root, WAV), largeWav(LARGE_BYTES))
  const errors: string[] = []
  const ranges: Range[] = []
  const whole: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  page.on("response", (response) => {
    const range = /^bytes (\d+)-(\d+)\//.exec(response.headers()["content-range"] ?? "")
    if (response.status() === 206 && range && (PREVIEW.test(response.url()) || PLAY.test(response.url())))
      ranges.push({ url: response.url(), start: Number(range[1]), bytes: Number(range[2]) - Number(range[1]) + 1 })
  })
  page.on("requestfinished", async (request) => {
    if (request.method() === "GET" && PREVIEW.test(request.url()) && (await request.response())?.status() === 200)
      whole.push(request.url())
  })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  const panel = page.getByTestId("center-pane")
  const changed = page.getByRole("status").filter({ hasText: CHANGED_ON_DISK })

  await page.goto(`${session}?file=${PDF}`)
  const text = panel.getByTestId("pdf-page").locator(".textLayer")
  const next = panel.getByRole("button", { name: "Next page", exact: true })
  await expect(text).toContainText(PAGES[0])
  await next.click()
  await expect(text).toContainText(PAGES[1])
  const pdfRanges = ranges.filter((range) => PREVIEW.test(range.url))
  await expect.poll(() => pdfRanges.some((range) => range.start > MIB && range.start < LARGE_BYTES - MIB), "the second page streams from the middle of the file").toBe(true)
  expect(pdfRanges.reduce((sum, range) => sum + range.bytes, 0), "the viewer reads a few ranges, never the file").toBeLessThan(MOVED_LIMIT)

  const heldPdf = await holdProbes(page)
  await writeFile(join(root, PDF), largePdf([REWRITTEN_PAGE, ...PAGES.slice(1)], LARGE_BYTES))
  await next.click()
  await expect(changed).toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-stream-changed.png`), animations: "disabled" })
  await page.unroute(PREVIEW)
  for (const route of heldPdf) await route.continue()
  await expect(text).toContainText(REWRITTEN_PAGE)
  await expect(changed).toHaveCount(0)

  await page.goto(`${session}?file=${WAV}`)
  const audio = panel.locator("audio")
  await expect(audio).toHaveAttribute("src", VERSIONED_PLAY)
  const first = await playedVersion(audio)
  await audio.evaluate((element: HTMLAudioElement) => element.play())
  await expect.poll(() => audio.evaluate((element: HTMLAudioElement) => element.currentTime)).toBeGreaterThan(0)
  await audio.evaluate((element: HTMLAudioElement) => element.pause())
  expect(await audio.evaluate((element: HTMLAudioElement) => element.duration)).toBeCloseTo(seconds(LARGE_BYTES), 0)
  const far = await unbuffered(audio)
  await audio.evaluate((element: HTMLAudioElement, time) => new Promise((seeked) => {
    element.addEventListener("seeked", seeked, { once: true })
    element.currentTime = time
  }), far)
  await expect.poll(() => ranges.some((range) => PLAY.test(range.url) && Math.abs(range.start - far * WAV_BYTES_PER_SECOND) < MIB), "the seek streams from where it lands").toBe(true)

  const heldWav = await holdProbes(page)
  await writeFile(join(root, WAV), largeWav(REWRITTEN_BYTES))
  const later = await unbuffered(audio)
  await audio.evaluate((element: HTMLAudioElement, time) => { element.currentTime = time }, later)
  await expect(changed).toBeVisible()
  await page.unroute(PREVIEW)
  await changed.getByRole("button", { name: "Reload", exact: true }).click()
  await expect(changed).toHaveCount(0)
  await expect(audio).toHaveAttribute("src", VERSIONED_PLAY)
  expect(await playedVersion(audio)).not.toBe(first)
  await audio.evaluate((element: HTMLAudioElement) => element.play())
  await expect.poll(() => audio.evaluate((element: HTMLAudioElement) => element.duration)).toBeCloseTo(seconds(REWRITTEN_BYTES), 0)
  await audio.evaluate((element: HTMLAudioElement) => element.pause())
  for (const route of heldWav) await route.continue()

  await writeFile(
    join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-stream-results.json`),
    JSON.stringify({ errors, ranges, whole })
  )
  expect(whole, "a full request stops once its headers show that ranges work").toEqual([])
  expect(errors.filter((error) => error !== PDF_WORKER_REFUSAL)).toEqual([])
})
