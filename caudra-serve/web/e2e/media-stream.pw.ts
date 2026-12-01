import { expect, test, type Locator, type Page, type Route } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { CHANGED_ON_DISK } from "../client/src/workbench/model"
import { startSession } from "./actions"
import { previewWav } from "./model"
import { pdfFile } from "./pdf"

const exec = promisify(execFile)
const MIB = 1024 * 1024
/** Past the 8 MiB a read holds. */
const LARGE_BYTES = 9 * MIB
const REWRITTEN_BYTES = 10 * MIB
const PDF = "large-report.pdf"
const WAV = "large-take.wav"
/** Enough pages that the last lies far below the first, out of the reach of the pages drawn near
 * the view. */
const PAGES = Array.from({ length: 6 }, (_, index) => `Streamed page ${index + 1}.`)
const REWRITTEN_PAGE = "Rewritten first page"
const THUMBNAILS_KEY = "caudra-pdf-thumbnails"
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

/** A PDF past `bytes` whose pages hold `headings`, each page read in a range of its own. */
function largePdf(headings: string[], bytes: number): Buffer {
  return pdfFile(headings.map((heading) => ({ lines: [heading] })), { bytes })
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

/** The latest twentieth of `audio` that nothing it buffered reaches. The player reads ahead on the
 * request it has open, so a seek just past what it buffered waits for that read instead of asking
 * for a range of its own. */
async function unbuffered(audio: Locator): Promise<number> {
  return audio.evaluate((element: HTMLAudioElement, margin) => {
    const { buffered, duration } = element
    const reached = (time: number) =>
      Array.from({ length: buffered.length }, (_, index) => index).some(
        (index) => buffered.start(index) - margin <= time && time <= buffered.end(index) + margin
      )
    return Array.from({ length: 19 }, (_, index) => ((index + 1) * duration) / 20).findLast((time) => !reached(time)) ?? Number.NaN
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

  // The thumbnail strip would draw every page of this PDF, and read each page's range.
  await page.evaluate((key) => localStorage.setItem(key, "closed"), THUMBNAILS_KEY)
  await page.goto(`${session}?file=${PDF}`)
  const text = panel.locator('[data-testid="pdf-page"][data-current] .textLayer')
  const next = panel.getByRole("button", { name: "Next page", exact: true })
  const pageNumber = panel.getByRole("spinbutton", { name: "Page number" })
  await expect(text).toContainText(PAGES[0])
  await next.click()
  await expect(text).toContainText(PAGES[1])
  const pdfRanges = ranges.filter((range) => PREVIEW.test(range.url))
  await expect.poll(() => pdfRanges.some((range) => range.start > MIB && range.start < LARGE_BYTES - MIB), "the second page streams from the middle of the file").toBe(true)
  expect(pdfRanges.reduce((sum, range) => sum + range.bytes, 0), "the viewer reads a few ranges, never the file").toBeLessThan(MOVED_LIMIT)

  // The last page's range leaves before the file changes and reaches the server after, so the
  // server refuses it before the tab hears of the change.
  const heldRanges: Route[] = []
  const holdRanges = (route: Route) => (route.request().method() === "GET" ? void heldRanges.push(route) : route.fallback())
  await page.route(PREVIEW, holdRanges)
  await pageNumber.fill(String(PAGES.length))
  await expect.poll(() => heldRanges.length, "the last page asks for its range").toBeGreaterThan(0)
  const heldPdf = await holdProbes(page)
  await writeFile(join(root, PDF), largePdf([REWRITTEN_PAGE, ...PAGES.slice(1)], LARGE_BYTES))
  await page.unroute(PREVIEW, holdRanges)
  for (const route of heldRanges) await route.continue()
  await expect(changed).toBeVisible()
  await page.screenshot({ path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-stream-changed.png`), animations: "disabled" })
  for (const route of heldPdf) await route.continue()
  await page.unroute(PREVIEW)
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
  await expect.poll(() => heldWav.length, "the watch reads the changed file again").toBeGreaterThan(0)
  const watched = heldWav.length
  const later = await unbuffered(audio)
  await audio.evaluate((element: HTMLAudioElement, time) => { element.currentTime = time }, later)
  await expect(changed).toBeVisible()
  // The watch's probe stays held until Reload's read supersedes it, or the tab would take the new
  // version on its own and the Reload button with it.
  await changed.getByRole("button", { name: "Reload", exact: true }).click()
  await expect.poll(() => heldWav.length, "Reload reads the file again").toBeGreaterThan(watched)
  for (const route of heldWav) await route.continue()
  await page.unroute(PREVIEW)
  await expect(changed).toHaveCount(0)
  await expect(audio).toHaveAttribute("src", VERSIONED_PLAY)
  expect(await playedVersion(audio)).not.toBe(first)
  await audio.evaluate((element: HTMLAudioElement) => element.play())
  await expect.poll(() => audio.evaluate((element: HTMLAudioElement) => element.duration)).toBeCloseTo(seconds(REWRITTEN_BYTES), 0)
  await audio.evaluate((element: HTMLAudioElement) => element.pause())

  await writeFile(
    join(process.env.E2E_ARTIFACTS!, `${info.project.name}-media-stream-results.json`),
    JSON.stringify({ errors, ranges, whole })
  )
  expect(whole, "a full request stops once its headers show that ranges work").toEqual([])
  expect(errors.filter((error) => error !== PDF_WORKER_REFUSAL)).toEqual([])
})
