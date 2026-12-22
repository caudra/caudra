import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile } from "node:fs/promises"
import { promisify } from "node:util"

import { CHILD_A_LABEL, CHILD_A_WAIT, CHILDREN_PROMPT, HOLD_PROMPT, HOLD_STATUS, PREFILL_PROMPT, SMOKE_PROMPT, SMOKE_REPLY } from "./model"
import { closeConversation, delegationCard, expectPrefill, jumpToLatest, openConversation, shoot } from "./timeline"
import { MS_PER_SECOND, percentOf, rateLabel } from "../client/src/chat/prefill"
import { PREFILL_FACTS, PROCESSING_PROMPT, prefillText } from "../client/src/status/prefill-words"
import { startSession } from "./actions"
import { chatAction } from "./menus"

const SHOTS = "prefill"
const TOTAL = 48_000
const CACHED = 8_000
const READ = 20_000
/** Between the two frames, long enough for the second to count as a sample. */
const SAMPLE_MS = 500
const REPLY = "Reading done."
const CHILD_REPLY = "Reading done in the child."
const USAGE = { input_tokens: 1_200, output_tokens: 40, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }
/** A request end that adds nothing a child's head counts, so the head keeps its height. */
const NO_TOKENS = { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }
/** Wide enough that a child's conversation shows beside its parent's. */
const SPLIT_VIEWPORT = { width: 1600, height: 900 }
/** Too narrow for that, so it shows over its parent. */
const IN_PLACE_VIEWPORT = { width: 1_000, height: 900 }
/** The narrowest phone the strip must fit. */
const NARROW_PHONE_WIDTH = 320
const SUBPIXEL = 0.5
/** The list rounds the fractional heights of its rows as it scrolls to its end. */
const END_ROUNDING_PX = 1
const REM_PX = 16
/** The bar's width wherever the strip has room for it. */
const BAR_PX = 4 * REM_PX
/** The least it shrinks to where the strip is short of room, as on a phone. */
const MIN_BAR_PX = 2 * REM_PX
/** A turn twelve minutes in, whose clock is as wide as a turn's gets. */
const LONG_TURN_MS = (12 * 60 + 5) * 1_000
const LONG_CLOCK = /^12m/
const REPLY_WAIT_MS = 15_000
const CHILD_START_WAIT_MS = 30_000
const CHILD_TEST_MS = 180_000
/** Enough child replies that its conversation scrolls in every place it shows. */
const LONG_CONVERSATION = 40
const LONG_LINE = "The child read another part of the fixture and noted what it found there. ".repeat(3)
const CHILD_ASK = 3_000
const CHILD_ASK_TITLE = "Run the child's check"

interface PrefillWindow extends Window {
  prefillSocket: WebSocket
  /** The run the server's latest frame named, as `connection.ts` reads it. */
  prefillRun?: number
}

/** Remembers the page's socket and the run its frames name. */
async function watchSocket(page: Page) {
  await page.addInitScript(() => {
    const NativeSocket = WebSocket
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (!String(url).includes("/api/acp?")) return
        const shown = window as unknown as PrefillWindow
        shown.prefillSocket = this
        this.addEventListener("message", (event) => {
          const params = typeof event.data === "string" ? JSON.parse(event.data).params : undefined
          const runId = params?.runId ?? params?._meta?.caudra?.runId
          if (typeof runId === "number") shown.prefillRun = runId
        })
      }
    }
  })
}

async function openSession(page: Page, prompt: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
  return runtime
}

const sessionOf = (page: Page) => decodeURIComponent(new URL(page.url()).pathname.split("/").at(-1)!)
const runOf = (page: Page) => page.evaluate(() => (window as unknown as PrefillWindow).prefillRun ?? null)
let events = 0

/** A `_caudra/event` frame as `structured.rs` `notices` sends it: the session's own events name
 * the run they belong to, a child's name none, and every one has its own event id. */
async function told(page: Page, sessionId: string, runId: number | null, event: Record<string, unknown>) {
  const frame = { jsonrpc: "2.0", method: "_caudra/event", params: { sessionId, runId, eventId: `prefill-e2e-${++events}`, event } }
  await page.evaluate((data) => (window as unknown as PrefillWindow).prefillSocket.dispatchEvent(new MessageEvent("message", { data })), JSON.stringify(frame))
}

/** Frames of one conversation: progress, the request end that lets the next request report, and
 * the reply's first text, carrying the run as `session/update` does. */
function conversation(page: Page, sessionId: string, runId: number | null, usage = USAGE) {
  return {
    progress: (processed: number) => told(page, sessionId, runId, { type: "prompt_progress", processed, total: TOTAL, cache: CACHED }),
    nextRequest: () => told(page, sessionId, runId, { type: "turnUsage", usage, costUsd: null, model: "scripted", provider: "scripted" }),
    replies: async (text: string) => {
      const update = { sessionUpdate: "agent_message_chunk", messageId: `prefill-reply-${++events}`, content: { type: "text", text } }
      const frame = { jsonrpc: "2.0", method: "session/update", params: { sessionId, update, ...(runId === null ? {} : { _meta: { caudra: { runId } } }) } }
      await page.evaluate((data) => (window as unknown as PrefillWindow).prefillSocket.dispatchEvent(new MessageEvent("message", { data })), JSON.stringify(frame))
    },
  }
}

/** An approval the child asks for, as the server relays it on its parent's session. Returns
 * what settles it. */
async function childAsks(page: Page, parent: string, subagentId: string) {
  const toolCall = { toolCallId: "prefill-child-ask", title: CHILD_ASK_TITLE, kind: "other", _meta: { caudra: { stage: "awaitingApproval", subagentId } } }
  const ask = { jsonrpc: "2.0", id: CHILD_ASK, method: "session/request_permission", params: { sessionId: parent, toolCall, options: [{ optionId: "allow_once", name: "Allow once", kind: "allow_once" }] } }
  const resolved = { jsonrpc: "2.0", method: "_caudra/request/resolved", params: { requestId: CHILD_ASK } }
  const send = (frame: unknown) => page.evaluate((data) => (window as unknown as PrefillWindow).prefillSocket.dispatchEvent(new MessageEvent("message", { data })), JSON.stringify(frame))
  await send(ask)
  return () => send(resolved)
}

/** Asserts `target` takes a click at its middle and along its foot, so nothing lies over it. */
async function unobscured(target: Locator) {
  const hit = await target.evaluate((node) => {
    const { left, width, top, bottom } = node.getBoundingClientRect()
    return [top + (bottom - top) / 2, bottom - 1].every((y) => node.contains(document.elementFromPoint(left + width / 2, y)))
  })
  expect(hit).toBe(true)
}

/** Asserts the list, following its end, shows its last row whole. */
async function lastRowShown(list: Locator) {
  const overhang = () =>
    list.evaluate((scroller) => {
      const rows = [...scroller.querySelectorAll<HTMLElement>("[data-row-index]")]
      const last = rows.reduce((held, row) => (Number(row.dataset.rowIndex) > Number(held.dataset.rowIndex) ? row : held))
      return last.getBoundingClientRect().bottom - scroller.getBoundingClientRect().bottom
    })
  await expect.poll(overhang).toBeLessThanOrEqual(END_ROUNDING_PX)
}

async function box(locator: Locator) {
  return (await locator.boundingBox())!
}

/** Where the clock stands: its end and its line. Its own text grows as time passes. */
async function anchor(clock: Locator) {
  const bounds = await clock.boundingBox()
  if (!bounds) return null
  const { x, y, width } = bounds
  return { end: x + width, y }
}

/** Asserts nothing the meter shows runs into the clock. */
async function clearOfClock(meter: Locator, clock: Locator) {
  const [edge, at] = await Promise.all([meter.evaluate(node => node.parentElement!.getBoundingClientRect().right), clock.boundingBox()])
  const track = await box(meter.getByRole("progressbar"))
  const bounds = await box(meter)
  expect(track.x + track.width).toBeLessThanOrEqual(bounds.x + bounds.width + SUBPIXEL)
  expect(bounds.x + bounds.width).toBeLessThanOrEqual((at?.x ?? edge) + SUBPIXEL)
}

test("a request's prefill shows in the strip with its cached share, its rate after a second sample, and is gone at the reply's first text and at Stop", async ({ page }, info) => {
  await watchSocket(page)
  await openSession(page, HOLD_PROMPT)
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible({ timeout: REPLY_WAIT_MS })
  await expect.poll(() => runOf(page)).not.toBeNull()
  const main = conversation(page, sessionOf(page), await runOf(page))
  const strip = page.getByTestId("status-strip")
  const meter = strip.getByTestId("prefill")
  const bar = meter.getByRole("progressbar", { name: PROCESSING_PROMPT })
  const rate = meter.getByTestId("prefill-rate")
  const clock = strip.locator(".status-clock")
  await expect(clock).toBeVisible()
  const startedAt = await page.evaluate(() => Date.now())

  await page.clock.setFixedTime(startedAt)
  await main.nextRequest()
  await expect(strip.locator(".status-usage")).toBeVisible()
  const compact = info.project.use.isMobile === true
  await expect(clock).toBeVisible()
  const resting = { strip: await box(strip), clock: await anchor(clock) }
  await main.progress(CACHED)
  await expect(bar).toHaveAttribute("aria-valuenow", String(percentOf(CACHED, TOTAL)))
  await expect(bar).toHaveAttribute("aria-valuetext", prefillText({ processed: CACHED, total: TOTAL, cache: CACHED }))
  const caption = meter.getByText(PROCESSING_PROMPT, { exact: true })
  await (compact ? expect(caption).toBeHidden() : expect(caption).toBeVisible())
  expect((await box(meter.getByTestId("prefill-cached"))).width).toBeGreaterThan(0)
  await expect(rate).toHaveCount(0)
  expect(await box(strip)).toEqual(resting.strip)
  expect(await anchor(clock)).toEqual(resting.clock)
  await shoot(page, info, SHOTS, "01-first-frame", strip)

  await page.clock.setFixedTime(startedAt + SAMPLE_MS)
  await main.progress(READ)
  await expect(bar).toHaveAttribute("aria-valuenow", String(percentOf(READ, TOTAL)))
  const label = rateLabel(((READ - CACHED) * MS_PER_SECOND) / SAMPLE_MS)
  await expect(rate).toHaveText(label)
  const counts = meter.getByTestId("prefill-counts")
  await expect(counts).toBeVisible()
  expect((await box(meter.getByTestId("prefill-read"))).width).toBeGreaterThan(0)
  await clearOfClock(meter, clock)
  expect(await box(strip)).toEqual(resting.strip)
  expect(await anchor(clock)).toEqual(resting.clock)
  const barWidth = (await box(bar)).width
  if (info.project.use.isMobile === true) expect(barWidth).toBeGreaterThan(MIN_BAR_PX)
  else expect(barWidth).toBe(BAR_PX)
  await shoot(page, info, SHOTS, "02-rate", strip)

  await page.clock.setFixedTime(startedAt + LONG_TURN_MS)
  await expect(clock).toHaveText(LONG_CLOCK)
  await clearOfClock(meter, clock)
  if (info.project.use.isMobile === true) {
    const viewport = page.viewportSize()!
    await page.setViewportSize({ ...viewport, width: NARROW_PHONE_WIDTH })
    await expect(bar).toBeVisible()
    await clearOfClock(meter, clock)
    await shoot(page, info, SHOTS, "07-long-clock-320", strip)
    await page.setViewportSize(viewport)
  }
  await shoot(page, info, SHOTS, "07-long-clock", strip)

  const prompt = page.getByTestId("prompt")
  await bar.focus()
  const details = page.getByTestId("prefill-details")
  await expect(details).toContainText(PREFILL_FACTS.cached)
  await expect(details).toContainText(CACHED.toLocaleString())
  await expect(details).toContainText(READ.toLocaleString())
  await expect(details).toContainText(TOTAL.toLocaleString())
  await expect(details).toContainText(label)
  const [above, field, viewport] = [await box(details), await box(prompt), page.viewportSize()!]
  expect(above.y + above.height).toBeLessThanOrEqual((await box(bar)).y + SUBPIXEL)
  expect(above.y + above.height).toBeLessThanOrEqual(field.y)
  expect(above.x).toBeGreaterThanOrEqual(0)
  expect(above.x + above.width).toBeLessThanOrEqual(viewport.width)
  await shoot(page, info, SHOTS, "03-details")

  await main.replies(REPLY)
  await expect(meter).toHaveCount(0)
  await (info.project.use.hasTouch ? expect(prompt).not : expect(prompt)).toBeFocused()
  await main.progress(READ + 1)
  await expect(page.getByText(REPLY, { exact: true })).toBeVisible()
  await expect(meter).toHaveCount(0)
  expect(await anchor(clock)).toEqual(resting.clock)
  await shoot(page, info, SHOTS, "08-running", strip)

  await main.nextRequest()
  await main.progress(READ)
  await expect(bar).toBeVisible()
  await shoot(page, info, SHOTS, "04-before-stop")
  await page.getByTestId("stop").click()
  await expect(meter).toHaveCount(0)
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await expect(meter).toHaveCount(0)
  expect((await box(strip)).height).toBe(resting.strip.height)
})

test("a side question shows how fast each request's prompt is read until its response starts", async ({ page }, info) => {
  await openSession(page, SMOKE_PROMPT)
  await expect(page.getByText(SMOKE_REPLY, { exact: true })).toBeVisible({ timeout: REPLY_WAIT_MS })
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  await chatAction(page, "open-btw", info.project.use.isMobile === true)
  const panel = page.getByTestId("btw-panel")
  const side = panel.getByTestId("btw-input")
  await side.fill(PREFILL_PROMPT)
  await expectPrefill(panel, () => side.press("Enter"), () => shoot(page, info, SHOTS, "10-side-question"))
})

test("a child's prefill takes a row of its own over its composer, so it moves, covers and blocks nothing, and is gone at its first text", async ({ page, request }, info) => {
  test.setTimeout(CHILD_TEST_MS)
  const phone = info.project.use.isMobile === true
  if (!phone) await page.setViewportSize(SPLIT_VIEWPORT)
  await watchSocket(page)
  const runtime = await openSession(page, CHILDREN_PROMPT)
  try {
    const card = delegationCard(page, { label: CHILD_A_LABEL })
    await expect(card).toHaveAttribute("data-state", "working", { timeout: CHILD_START_WAIT_MS })
    await shoot(page, info, SHOTS, "09-delegating", page.getByTestId("status-strip"))
    const parent = sessionOf(page)
    const subagentId = (await card.getAttribute("data-child"))!
    const child = conversation(page, `${parent}/${subagentId}`, null, NO_TOKENS)
    const view = await openConversation(card)
    await expect(view).toContainText(CHILD_A_WAIT)
    for (let reply = 1; reply <= LONG_CONVERSATION; reply++) await child.replies(`Reply ${reply}: ${LONG_LINE}`)
    let last = view.getByText(`Reply ${LONG_CONVERSATION}:`)
    await expect(last).toBeVisible()
    const settles = await childAsks(page, parent, subagentId)
    const seat = page.getByTestId("attention-seat")
    await expect(seat).toContainText(CHILD_ASK_TITLE)

    const places: [string, { width: number; height: number } | null][] = phone ? [["sheet", null]] : [["split", SPLIT_VIEWPORT], ["inplace", IN_PLACE_VIEWPORT]]
    for (const [mode, viewport] of places) {
      if (viewport !== null) await page.setViewportSize(viewport)
      await expect(view).toHaveAttribute("data-mode", mode)
      const composer = view.getByTestId("child-composer")
      const list = view.getByTestId("message-list")
      const row = view.getByTestId("child-prefill")
      const bar = row.getByRole("progressbar", { name: PROCESSING_PROMPT })
      await view.evaluate((node) => Promise.all(node.getAnimations({ subtree: true }).filter((animation) => animation.effect?.getTiming().iterations !== Infinity).map((animation) => animation.finished)))
      await expect(last).toBeVisible()
      const resting = { composer: await box(composer), list: await box(list), row: await box(row) }

      await child.nextRequest()
      await child.progress(CACHED)
      await child.progress(READ)
      await expect(bar).toHaveAttribute("aria-valuenow", String(percentOf(READ, TOTAL)))
      expect(await box(composer)).toEqual(resting.composer)
      expect(await box(list)).toEqual(resting.list)
      expect(await box(row)).toEqual(resting.row)
      expect(resting.list.y + resting.list.height).toBeLessThanOrEqual(resting.row.y + SUBPIXEL)
      expect((await box(bar)).width).toBe(BAR_PX)
      await lastRowShown(list)
      for (const button of await seat.getByRole("button").filter({ visible: true }).all()) await unobscured(button)
      await shoot(page, info, SHOTS, `05-child-${mode}`)

      await list.dispatchEvent("wheel", { deltaY: -1 })
      await list.evaluate((scroller) => scroller.scrollBy(0, -scroller.clientHeight))
      const jump = view.getByRole("button", { name: jumpToLatest })
      await expect(jump).toBeVisible()
      await unobscured(jump)
      await shoot(page, info, SHOTS, `06-child-${mode}-released`)
      await jump.click()
      await expect(jump).toHaveCount(0)

      const reply = `${CHILD_REPLY} (${mode})`
      await child.replies(reply)
      last = view.getByText(reply, { exact: true })
      await expect(last).toBeVisible()
      await expect(bar).toHaveCount(0)
      expect(await box(row)).toEqual(resting.row)
      expect(await box(composer)).toEqual(resting.composer)
    }
    await settles()
    await expect(seat).toHaveCount(0)
    await closeConversation(view)
    await page.getByTestId("stop").click()
    await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false")
  } finally {
    await request.post(`${runtime.modelOrigin}/release`)
  }
})
