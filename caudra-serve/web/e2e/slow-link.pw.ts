import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { once } from "node:events"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { constants, createDeflateRaw } from "node:zlib"

import { TERMINAL_METRICS_GLOBAL, type MetricsSnapshot, type TerminalMetricsView } from "../src/terminal/metrics"
import { LINK_VARIABLE } from "./slow-link"

const KEYS = "abcdefghij"
const FLOOD_LINES = 30_000
const FLOOD = `seq 1 ${FLOOD_LINES}; echo flood-$((40+2))`
const FLOOD_END = "flood-42"
/** Every byte of the flood over 256 kbit/s, with room to spare. */
const FLOOD_TIMEOUT_MS = 60_000
const TEST_TIMEOUT_MS = 180_000
/** The wire's tags: output, a frame's last part, a frame's part that more
 * follow, and the bytes of a frame's header. */
const TAGS = { output: 1, frame: 2, framePart: 3, frameHeader: 13 }
/** Each mode, and the "Screen updates" choice that sets it, if the default
 * does not. */
const MODES = [
  { mode: "raw", choice: null },
  { mode: "sync", choice: "Latest screen" },
] as const
const RESULTS_FILE = "slow-link.json"
const MS_PER_SECOND = 1000
const PERCENTILES = [50, 90] as const

/** What the page heard on its terminal sockets since the spec last took it:
 * the text of output and frames, and every message, in base64. */
interface Capture {
  text: string
  messages: string[]
}

type CaptureWindow = Window & { capture: Capture }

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

const metrics = (page: Page) =>
  page.evaluate((global) => (window as unknown as Record<string, TerminalMetricsView>)[global].snapshot(), TERMINAL_METRICS_GLOBAL)

const captured = (page: Page) => page.evaluate(() => (window as unknown as CaptureWindow).capture.text)

function taken(page: Page): Promise<Capture> {
  return page.evaluate(() => {
    const host = window as unknown as CaptureWindow
    const capture = host.capture
    host.capture = { text: "", messages: [] }
    return capture
  })
}

/** The bytes of `messages`, and what one raw-deflate stream with a sync flush
 * after each makes of them, as compression on the wire would. */
async function deflated(messages: string[]): Promise<{ bytes: number; deflated: number }> {
  const deflate = createDeflateRaw()
  let out = 0
  deflate.on("data", (chunk: Buffer) => (out += chunk.length))
  let bytes = 0
  for (const message of messages) {
    const body = Buffer.from(message, "base64")
    bytes += body.length
    deflate.write(body)
    await new Promise<void>((resolve) => deflate.flush(constants.Z_SYNC_FLUSH, () => resolve()))
  }
  deflate.end()
  await once(deflate, "end")
  return { bytes, deflated: out }
}

function percentile(samples: number[], at: number): number {
  const sorted = [...samples].sort((a, b) => a - b)
  return sorted[Math.min(sorted.length - 1, Math.floor((sorted.length * at) / 100))]
}

const screenBytes = (snapshot: MetricsSnapshot) => snapshot.bytes.output + snapshot.bytes.frames

/** Opens a terminal in `mode`, types into it, floods it, and closes it. */
async function measure(page: Page, { mode, choice }: (typeof MODES)[number]) {
  const before = Object.keys(await metrics(page))
  await page.getByRole("button", { name: "New tab", exact: true }).click()
  await page.getByTestId("new-terminal").click()
  await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  if (choice !== null) {
    await page.getByTestId("terminal-tab").click({ button: "right" })
    await page.getByRole("menuitem", { name: "Screen updates", exact: true }).click()
    await page.getByRole("menuitemradio", { name: choice, exact: true }).click()
    await expect(page.getByRole("menu")).toHaveCount(0)
    await expect(page.getByTestId("terminal-sync")).toBeVisible()
    await page.getByTestId("terminal-screen").click()
    await expect(page.locator(".xterm-helper-textarea")).toBeFocused()
  }
  await expect.poll(async () => Object.keys(await metrics(page)).filter((key) => !before.includes(key))).toHaveLength(1)
  const key = Object.keys(await metrics(page)).find((known) => !before.includes(known))!
  const terminal = async () => (await metrics(page))[key]

  await taken(page)
  for (const char of KEYS) {
    const timed = (await terminal()).keystrokeToPaintMs.length
    await page.keyboard.type(char)
    await expect.poll(async () => (await terminal()).keystrokeToPaintMs.length).toBeGreaterThan(timed)
  }
  const samples = (await terminal()).keystrokeToPaintMs
  await page.keyboard.press("Control+u")
  const typing = await taken(page)
  const start = await terminal()
  const startedAt = Date.now()
  await page.keyboard.type(FLOOD)
  await page.keyboard.press("Enter")
  await expect.poll(() => captured(page), { timeout: FLOOD_TIMEOUT_MS }).toContain(FLOOD_END)
  const floodSeconds = (Date.now() - startedAt) / MS_PER_SECOND
  const end = await terminal()
  const flood = await taken(page)
  await page.getByTestId("close-terminal").click()
  await expect(page.getByTestId("terminal-tab")).toHaveCount(0)

  const floodBytes = screenBytes(end) - screenBytes(start)
  return {
    mode,
    keystrokeToPaintMs: Object.fromEntries(PERCENTILES.map((at) => [`p${at}`, percentile(samples, at)])),
    keystrokes: samples.length,
    floodSeconds,
    floodScreenBytes: floodBytes,
    floodScreenBytesPerSecond: Math.round(floodBytes / floodSeconds),
    typingDeflate: await deflated(typing.messages),
    floodDeflate: await deflated(flood.messages),
  }
}

test("a terminal over the slow link answers keys and floods in each mode", async ({ page }, info) => {
  test.skip(process.env[LINK_VARIABLE] === undefined, `measures only behind ${LINK_VARIABLE}`)
  test.skip(info.project.name !== "desktop", "one viewport measures the link")
  test.setTimeout(TEST_TIMEOUT_MS)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await page.addInitScript((tags) => {
    const host = window as unknown as CaptureWindow
    host.capture = { text: "", messages: [] }
    const decoder = new TextDecoder()
    const base64 = (bytes: Uint8Array) => {
      let text = ""
      for (const byte of bytes) text += String.fromCharCode(byte)
      return btoa(text)
    }
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (!String(url).includes("/terminals/")) return
        super.addEventListener("message", (event: MessageEvent) => {
          const frame = new Uint8Array(event.data as ArrayBuffer)
          const capture = host.capture
          capture.messages.push(base64(frame))
          if (frame[0] === tags.output) capture.text += decoder.decode(frame.subarray(1))
          else if (frame[0] === tags.frame || frame[0] === tags.framePart) capture.text += decoder.decode(frame.subarray(tags.frameHeader))
        })
      }
    }
  }, TAGS)
  await signIn(page)

  const results = []
  for (const mode of MODES) results.push(await measure(page, mode))
  const report = { link: process.env[LINK_VARIABLE], floodLines: FLOOD_LINES, results }
  await writeFile(join(process.env.E2E_ARTIFACTS!, RESULTS_FILE), JSON.stringify(report, null, 2))
  console.log(JSON.stringify(report, null, 2))

  const [raw, sync] = results
  expect(sync.floodScreenBytes).toBeLessThan(raw.floodScreenBytes)
  expect(errors).toEqual([])
})
