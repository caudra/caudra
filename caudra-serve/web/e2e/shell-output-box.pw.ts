import { expect, test, type Locator, type Page, type TestInfo } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFileSync } from "node:fs"
import { mkdir, readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { startSession } from "./actions"
import {
  BOX_BACKGROUND_PROMPT,
  BOX_BACKGROUND_REPLY,
  BOX_CHILD_LABEL,
  BOX_CHILD_PROMPT,
  BOX_CHILD_REPLY,
  BOX_DONE,
  BOX_LINE,
  BOX_PRINTED,
  BOX_PROMPT,
  BOX_RELEASE,
  BOX_REPLY,
  HOLD_PROMPT,
  HOLD_STATUS,
} from "./model"
import { delegationCard, openConversation } from "./timeline"
import { BOX_LINES, COARSE_BOX_LINES, NESTED_BOX_LINES, RAW_OUTPUT, readerText, WINDOWED_FROM_LINES } from "../client/src/chat/output-box"

const FIXTURES = new URL("../src/chat/fixtures/structured/", import.meta.url)
const SHOTS = "output-box"
const SHELL_ID = "output-box-shell"
const BATCH_ID = "output-box-batch"
const NESTED_ID = `${BATCH_ID}:0`
const ABOVE = "output-box-above"
const BELOW = "output-box-below"
/** Messages farther above, more than the timeline keeps drawn, so it lets go of the call's row while the reader reads its start. */
const FARTHER = "output-box-farther"
const FARTHER_MESSAGES = 60
const BELOW_ROW = `[data-row-key="agent:${BELOW}"]`
/** Paragraphs above and below the call, so the timeline has somewhere to scroll. */
const FILLER_PARAGRAPHS = 30
const FIRST_LINE = "test case 0 ... ok"
/** A line wider than any box, which a long result ends with. */
const WIDE_WORDS = 60
const WIDE_LINE = `${"wide ".repeat(WIDE_WORDS)}end`
const FILTERED_LAST_LINE = "error: test failed, to rerun pass `--lib`"
const LAST_PRINTED = `${BOX_LINE}${BOX_PRINTED}`
const BOX = '[data-testid="output-box"]'
const ABOVE_LABEL = ".output-box-above"
const SHELL_CARD = '[data-testid="tool-card"][data-tool="shell"]'
const SHELL_ROW = `[data-row-key*="tool:${SHELL_ID}"]`
/** How many updates the page hears before the command ends. */
const FRAMES = 40
/** Every so often a frame prints fewer lines than the last, as a redraw that clears does. */
const SHORTER_EVERY = 7
const SHORTER_LINES = 2
/** A command that ends before its box reaches its cap, and the longer result it ends with. */
const SHORT_LINES = 2
const TALL_RESULT_LINES = 30
/** A result this many times as long as the box starts drawing only part of. */
const LONG_RESULT_FACTOR = 3
/** Part of a line past a whole one, which a box scrolled there snaps off. */
const PART_LINE = 0.4
/** How far two measures may differ and still be the same place. */
const SLOP_PX = 1
/** How close a count of lines must come to a whole number to be one. */
const WHOLE_LINE = 0.01
/** Frames the sampler goes on watching once what it waits for happened, for a late move to show. */
const FRAMES_AFTER = 10
const WHEEL_PX = 120
/** How far past the box's edge the reader below it reads, so the box is wholly out of view rather than touching it. */
const PAST_BOX_PX = 24
/** How far the reader scrolls the timeline each frame on the way back to a row it drew again. */
const RETURN_STEP_PX = 160
/** How far the reader scrolls a paused box, a line and a half so that only snapping lands it on a whole line. */
const PAUSE_SCROLL_LINES = 3.5
const TAG = "data-e2e-box"
const HOLD_SHOWS_MS = 15_000
/** How long after the page's session/load answer the tail may take to show: replay, not reconnecting. */
const TAIL_REPLAY_MS = 1_000
const PAUSED = "Paused"
const COARSE_POINTER = "(pointer: coarse)"
const SECOND_ID = "output-box-second"
const SECOND_ROW = `[data-row-key*="tool:${SECOND_ID}"]`
const BETWEEN = "output-box-between"
const BETWEEN_ROW = `[data-row-key="agent:${BETWEEN}"]`
/** Messages that arrive below the boxes while they grow, which change the timeline's rows as well as their sizes. */
const LATER = "output-box-later"
const LATER_TEXT = "Later message."
const RESIZE_LOOP = "ResizeObserver loop"
const PROBE_ID = "e2e-paint-probe"

interface BoxWindow extends Window {
  boxSocket: WebSocket
  boxFrames: Frame[]
  boxStacks: Stack[]
  boxPainted: Set<() => boolean>
  boxLoaded: boolean
}

/** Where some rows stood on one frame, how far the timeline was from its end,
 * how many times the timeline placed its rows since the frame before, and
 * whether the browser gave up on a loop of resizes. */
interface Stack {
  rects: ({ top: number; bottom: number } | null)[]
  fromEnd: number
  placed: number
  looped: boolean
}

/** Where a box and the row below it stood on one frame. */
interface Frame {
  top: number | null
  height: number | null
  lines: number | null
  below: number | null
  tagged: boolean
}

const fixture = (family: string) => JSON.parse(readFileSync(new URL(`body-${family}.json`, FIXTURES), "utf8"))
const lines = (count: number) => Array.from({ length: count }, (_, index) => `test case ${index} ... ok`).join("\n") + "\n"
const linesAt = (frame: number) => (frame % SHORTER_EVERY === SHORTER_EVERY - 1 ? SHORTER_LINES : frame + 1)
const filler = (where: string) => Array.from({ length: FILLER_PARAGRAPHS }, (_, index) => `${where} paragraph ${index}.`).join("\n\n")
const shellCall = (card: unknown, toolCallId = SHELL_ID) => ({ sessionUpdate: "tool_call", toolCallId, title: "cargo test", status: "in_progress", rawInput: { command: "cargo test" }, _meta: { caudra: { toolName: "shell", card } } })
const settled = (output: unknown) => ({ sessionUpdate: "tool_call_update", toolCallId: SHELL_ID, status: "completed", _meta: { caudra: { output } } })

async function signIn(page: Page, capture = false): Promise<{ project: string; modelOrigin: string }> {
  if (capture) {
    await page.addInitScript(() => {
      const NativeSocket = WebSocket
      const loads = new Set<unknown>()
      window.WebSocket = class extends NativeSocket {
        constructor(url: string | URL, protocols?: string | string[]) {
          super(url, protocols)
          if (!String(url).includes("/api/acp?")) return
          const box = window as unknown as BoxWindow
          box.boxSocket = this
          this.addEventListener("message", (message) => {
            if (typeof message.data === "string" && loads.has(JSON.parse(message.data).id)) box.boxLoaded = true
          })
        }
        send(data: Parameters<WebSocket["send"]>[0]) {
          if (typeof data === "string" && data.includes('"session/load"')) loads.add(JSON.parse(data).id)
          super.send(data)
        }
      }
    })
  }
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, runtime.project)
  return runtime
}

async function send(page: Page, prompt: string) {
  await page.getByTestId("prompt").fill(prompt)
  await page.getByTestId("send").click()
}

/** Hands the page a notification as if the server had sent it. */
async function heard(page: Page, method: string, params: Record<string, unknown>) {
  await page.evaluate(({ method, params }) => {
    const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
    ;(window as unknown as BoxWindow).boxSocket.dispatchEvent(new MessageEvent("message", { data: JSON.stringify({ jsonrpc: "2.0", method, params: { sessionId, ...params } }) }))
  }, { method, params })
}

const update = (page: Page, update: Record<string, unknown>) => heard(page, "session/update", { update })
const event = (page: Page, event: Record<string, unknown>) => heard(page, "_caudra/event", { runId: null, event })
const printed = (page: Page, toolCallId: string, tail: string) => event(page, { type: "shellOutput", toolCallId, tail, bytes: tail.length })
/** The whole output so far, as today's server sends it beside the tail. */
const carried = (page: Page, toolCallId: string, text: string) => update(page, { sessionUpdate: "tool_call_update", toolCallId, content: [{ type: "content", content: { type: "text", text } }] })

async function paint(page: Page) {
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
}

/** Waits `count` frames, for what the sampler sees after an event to include any late move. */
async function frames(page: Page, count = FRAMES_AFTER) {
  await page.evaluate((count) => new Promise<void>((resolve) => {
    let left = count
    const step = () => (--left <= 0 ? resolve() : requestAnimationFrame(step))
    requestAnimationFrame(step)
  }), count)
}

/** Opens a session whose turn holds, so what the page hears next lands in a running turn. */
async function holding(page: Page) {
  await signIn(page, true)
  await send(page, HOLD_PROMPT)
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible({ timeout: HOLD_SHOWS_MS })
}

/** Hands the page `call` with paragraphs above and below it. */
async function between(page: Page, call: Record<string, unknown>) {
  await update(page, { sessionUpdate: "agent_message_chunk", messageId: ABOVE, content: { type: "text", text: filler("Above") } })
  await update(page, call)
  await update(page, { sessionUpdate: "agent_message_chunk", messageId: BELOW, content: { type: "text", text: filler("Below") } })
}

/** Checks `scope` draws `text` in one place only. */
async function drawnOnce(scope: Locator, text: string) {
  await expect(scope.locator("pre", { hasText: text })).toHaveCount(1)
}

/** The text `box` shows, a line to each of its lines. */
function shownText(box: Locator): Promise<string> {
  return box.locator(".output-box-scroll").evaluate((node) => (node as HTMLElement).innerText.replace(/\n$/, ""))
}

/** Lets go of the timeline's end, as a reader scrolling back would, and puts `row` where `place` says. */
async function readAt(page: Page, row: Locator, place: ScrollLogicalPosition = "center") {
  await page.getByTestId("message-list").dispatchEvent("wheel", { deltaY: -1 })
  await expect(page.getByTestId("timeline")).toHaveAttribute("data-follow", "released")
  await row.evaluate((element, place) => element.scrollIntoView({ block: place }), place)
  await paint(page)
}

/** The first line a box's scroller shows any of. */
/** Scrolls `scroller` to `line`, or back by `back` lines, as the reader does: with the input a box takes as
 * theirs before the scroll it makes, as a finger or the wheel gives it, so the box pauses as it would. */
function readerScroll(scroller: Locator, to: { line: number } | { back: number }): Promise<void> {
  return scroller.evaluate((node, to) => {
    node.dispatchEvent(new WheelEvent("wheel", { bubbles: true }))
    const line = parseFloat(getComputedStyle(node).lineHeight)
    node.scrollTop = "line" in to ? to.line * line : node.scrollTop - to.back * line
  }, to)
}

function firstInView(scroller: Locator): Promise<string | null> {
  return scroller.evaluate((node) => {
    const top = node.getBoundingClientRect().top
    return [...node.querySelectorAll(".output-box-line")].find((line) => line.getBoundingClientRect().bottom > top + 1)?.textContent ?? null
  })
}

/** How many lines tall the part of `box` that shows output is. */
function linesShown(box: Locator): Promise<number> {
  return box.evaluate((node) => node.querySelector(".output-box-scroll")!.clientHeight / parseFloat(getComputedStyle(node).lineHeight))
}

/** The lines a box on this page grows to. */
async function capOf(page: Page, nested: boolean): Promise<number> {
  if (nested) return NESTED_BOX_LINES
  return (await page.evaluate((query) => matchMedia(query).matches, COARSE_POINTER)) ? COARSE_BOX_LINES : BOX_LINES
}

/** Has `sample` called on every frame from now until it returns false, as the
 * frame is painted: after the timeline placed its rows for that frame, which
 * it does when the browser reports what resized, so a frame sampled earlier
 * could show a row that grew before the rows below it moved. A probe that
 * resizes every frame, watched by an observer made after the timeline's,
 * is told of last. */
async function onPaintedFrames(page: Page) {
  await page.evaluate((probeId) => {
    const painted = window as unknown as BoxWindow
    if (painted.boxPainted !== undefined) return
    painted.boxPainted = new Set()
    const probe = document.createElement("div")
    probe.id = probeId
    probe.style.cssText = "position: fixed; left: -10px; top: 0; height: 1px; width: 1px; pointer-events: none"
    document.body.append(probe)
    new ResizeObserver(() => {
      for (const sample of painted.boxPainted) if (!sample()) painted.boxPainted.delete(sample)
    }).observe(probe)
    const resize = () => {
      probe.style.width = probe.style.width === "1px" ? "2px" : "1px"
      requestAnimationFrame(resize)
    }
    requestAnimationFrame(resize)
  }, PROBE_ID)
}

/** Records, on every painted frame from now until the stop it returns, where
 * the first box `box` finds and the row `below` stand. */
async function sampling(page: Page, box: string, below: string): Promise<() => Promise<Frame[]>> {
  await onPaintedFrames(page)
  await page.evaluate(([box, below, tag]) => {
    const sampled = window as unknown as BoxWindow
    const frames: Frame[] = []
    sampled.boxFrames = frames
    sampled.boxPainted.add(() => {
      if (sampled.boxFrames !== frames) return false
      const node = document.querySelector(box)
      const scroller = node?.querySelector(".output-box-scroll")
      const rect = node?.getBoundingClientRect()
      frames.push({
        top: rect?.top ?? null,
        height: rect?.height ?? null,
        lines: node && scroller ? scroller.clientHeight / parseFloat(getComputedStyle(node).lineHeight) : null,
        below: document.querySelector(below)?.getBoundingClientRect().top ?? null,
        tagged: node?.hasAttribute(tag) ?? false,
      })
      return true
    })
  }, [box, below, TAG] as const)
  return () => page.evaluate(() => {
    const sampled = window as unknown as BoxWindow
    const frames = sampled.boxFrames
    sampled.boxFrames = []
    return frames
  })
}

/** Records, on every painted frame from now until the stop it returns, where
 * the first node each of `selectors` finds stands, how far the timeline is
 * from its end, how often it placed its rows, and any loop of resizes. */
async function stacking(page: Page, selectors: string[]): Promise<() => Promise<Stack[]>> {
  await onPaintedFrames(page)
  await page.evaluate(([selectors, loop]) => {
    const sampled = window as unknown as BoxWindow
    const stacks: Stack[] = []
    sampled.boxStacks = stacks
    const list = document.querySelector<HTMLElement>('[data-testid="message-list"]')!
    let placed = 0
    let looped = false
    const placing = new MutationObserver((records) => void (placed += records.length))
    placing.observe(list, { subtree: true, attributes: true, attributeFilter: ["style"] })
    const loops = (event: ErrorEvent) => void (looped ||= event.message.includes(loop))
    window.addEventListener("error", loops)
    sampled.boxPainted.add(() => {
      if (sampled.boxStacks !== stacks) {
        placing.disconnect()
        window.removeEventListener("error", loops)
        return false
      }
      placed += placing.takeRecords().length
      stacks.push({
        rects: selectors.map((selector) => {
          const rect = document.querySelector(selector)?.getBoundingClientRect()
          return rect === undefined ? null : { top: rect.top, bottom: rect.bottom }
        }),
        fromEnd: list.scrollHeight - list.scrollTop - list.clientHeight,
        placed,
        looped,
      })
      placed = 0
      return true
    })
  }, [selectors, RESIZE_LOOP] as const)
  return () => page.evaluate(() => {
    const sampled = window as unknown as BoxWindow
    const stacks = sampled.boxStacks
    sampled.boxStacks = []
    return stacks
  })
}

/** Checks every frame keeps the first row's top and the gaps between the
 * rows, with no loop of resizes, and that the timeline placed its rows only
 * on frames a row's height or the timeline's length changed on. */
function expectStacked(seen: Stack[]) {
  expect(seen.length).toBeGreaterThan(0)
  const rows = seen.map(({ rects }, at) => {
    expect(rects, `frame ${at} measures every row`).not.toContain(null)
    return rects.map((rect) => rect!)
  })
  const gaps = (rects: { top: number; bottom: number }[]) => rects.slice(1).map((rect, index) => rect.top - rects[index].bottom)
  const heights = (rects: { top: number; bottom: number }[]) => rects.map((rect) => rect.bottom - rect.top)
  const [first] = rows
  for (const [at, rects] of rows.entries()) {
    const around = JSON.stringify(seen.slice(Math.max(0, at - 2), at + 2))
    expect(seen[at].looped, `frame ${at} had no loop of resizes`).toBe(false)
    expect(Math.abs(rects[0].top - first[0].top), `frame ${at} keeps the reader's row: ${around}`).toBeLessThanOrEqual(SLOP_PX)
    for (const [index, gap] of gaps(rects).entries()) expect(Math.abs(gap - gaps(first)[index]), `frame ${at} keeps row ${index + 1} under row ${index}: ${around}`).toBeLessThanOrEqual(SLOP_PX)
    const changed = at > 0 && (seen[at].fromEnd !== seen[at - 1].fromEnd || heights(rects).some((height, index) => Math.abs(height - heights(rows[at - 1])[index]) > SLOP_PX))
    if (at > 0 && !changed) expect(seen[at].placed, `frame ${at} placed no rows, as none changed: ${around}`).toBe(0)
  }
}

/** A frame on which every measure was taken. */
type Measured = { [Key in keyof Frame]: NonNullable<Frame[Key]> }

/** `frame`, which fails where it missed the box or the row below it. */
function measured(frame: Frame, at: number): Measured {
  const { top, height, lines, below } = frame
  expect([top, height, lines, below], `frame ${at} measures the box and the row below it`).not.toContain(null)
  return { ...frame, top: top!, height: height!, lines: lines!, below: below! }
}

/** Checks every frame of one box that stays in view: the same node, whole
 * lines only, never fewer, up to `cap`, from the same top, with the row below
 * it the same distance under it on every frame, the one it grows on too. */
function expectSteady(seen: Frame[], cap: number) {
  expect(seen.length).toBeGreaterThan(0)
  const frames = seen.map(measured)
  const [first] = frames
  const gap = first.below - (first.top + first.height)
  for (const [at, now] of frames.entries()) {
    const before = frames[at - 1]
    const around = () => JSON.stringify(seen.slice(Math.max(0, at - 2), at + 2))
    expect(now.tagged, `frame ${at} draws the same box`).toBe(true)
    expect(Math.abs(now.lines - Math.round(now.lines)), `frame ${at} shows whole lines`).toBeLessThan(WHOLE_LINE)
    expect(Math.round(now.lines), `frame ${at} stays within the cap`).toBeLessThanOrEqual(cap)
    expect(Math.abs(now.top - first.top), `frame ${at} keeps the box's top`).toBeLessThanOrEqual(SLOP_PX)
    expect(Math.abs(now.below - (now.top + now.height) - gap), `frame ${at} keeps the next row under the box: ${around()}`).toBeLessThanOrEqual(SLOP_PX)
    if (before !== undefined) expect(now.lines, `frame ${at} never shows fewer lines`).toBeGreaterThanOrEqual(before.lines - WHOLE_LINE)
  }
}

/** Checks the row below never moved on any frame. */
function expectStill(seen: Frame[]) {
  expect(seen.length).toBeGreaterThan(0)
  const rows = seen.map((frame, at) => {
    expect(frame.below, `frame ${at} measures the reader's row`).not.toBeNull()
    return frame.below!
  })
  for (const [at, below] of rows.entries()) expect(Math.abs(below - rows[0]), `frame ${at} keeps the reader's row in place`).toBeLessThanOrEqual(SLOP_PX)
}

/** Whether the box's text ends on a whole line above its status line. */
async function expectWholeLines(box: Locator) {
  await expect.poll(() => box.evaluate((node) => {
    const scroller = node.querySelector(".output-box-scroll") as HTMLElement
    const line = parseFloat(getComputedStyle(node).lineHeight)
    const offset = scroller.scrollTop % line
    return Math.min(offset, line - offset)
  })).toBeLessThanOrEqual(SLOP_PX)
  const [textBottom, statusTop] = await box.evaluate((node) => [node.querySelector(".output-box-scroll")!.getBoundingClientRect().bottom, node.querySelector('[data-testid="output-box-status"]')!.getBoundingClientRect().top])
  expect(textBottom).toBeLessThanOrEqual(statusTop + SLOP_PX)
}

function shotPath(info: TestInfo, name: string) {
  return join(process.env.E2E_ARTIFACTS!, SHOTS, `${info.project.name}-${name}.png`)
}

async function shoot(row: Locator, info: TestInfo, name: string) {
  await mkdir(join(process.env.E2E_ARTIFACTS!, SHOTS), { recursive: true })
  await row.screenshot({ path: shotPath(info, name), animations: "disabled" })
}

/** Prints `count` frames into the shell's box, as a command whose output grows and now and then redraws shorter. */
async function stream(page: Page, count: number) {
  for (let frame = 0; frame < count; frame++) {
    await carried(page, SHELL_ID, lines(frame + 1))
    await printed(page, SHELL_ID, lines(linesAt(frame)))
    await paint(page)
  }
}

test("a running shell grows its one box by whole lines to its cap, never back, and ends in the same box without moving a pixel", async ({ page }, info) => {
  await holding(page)
  const shell = fixture("shell")
  await between(page, shellCall(shell.card))
  const row = page.locator(SHELL_ROW)
  const box = row.locator(BOX)
  await expect(box).toContainText("No output yet.")
  await readAt(page, row)
  await box.evaluate((node, tag) => node.setAttribute(tag, ""), TAG)
  const cap = await capOf(page, false)
  const sampled = await sampling(page, `${SHELL_ROW} ${BOX}`, BELOW_ROW)

  for (let frame = 0; frame < FRAMES; frame++) {
    await carried(page, SHELL_ID, lines(frame + 1))
    await printed(page, SHELL_ID, lines(linesAt(frame)))
    await paint(page)
    if (frame === 2) await shoot(row, info, "01-running")
  }
  await frames(page)
  const streamed = await sampled()
  expectSteady(streamed, cap)
  expect(Math.round(streamed.at(-1)!.lines!)).toBe(cap)
  await expect(row.locator(BOX)).toHaveCount(1)
  await drawnOnce(row, FIRST_LINE)
  await expect(row.getByTestId("output-box-status")).toContainText(/Running/)
  await expect(row.locator(".tool-clock")).toHaveText("")
  await shoot(row, info, "02-at-cap")

  const scroller = box.getByRole("group", { name: "Live output", exact: true })
  if (info.project.use.isMobile === true) {
    await scroller.tap()
    await readerScroll(scroller, { back: PAUSE_SCROLL_LINES })
  } else {
    const area = (await scroller.boundingBox())!
    await page.mouse.click(area.x + area.width / 2, area.y + area.height / 2)
    await page.mouse.wheel(0, -WHEEL_PX)
  }
  await expect(box.getByTestId("output-box-pill")).toContainText(PAUSED)
  await expect(box.locator(ABOVE_LABEL)).toHaveCount(0)
  await expectWholeLines(box)
  await shoot(row, info, "03-paused")
  expect(await linesShown(box)).toBeCloseTo(cap)
  await box.getByRole("button", { name: "Resume", exact: true }).click()
  await expect(box.getByTestId("output-box-pill")).toHaveCount(0)
  await expect(box.locator(ABOVE_LABEL)).toHaveCount(1)

  const settling = await sampling(page, `${SHELL_ROW} ${BOX}`, BELOW_ROW)
  await frames(page)
  await update(page, settled(shell.output))
  await expect(box).toHaveAttribute("data-running", "false")
  await frames(page)
  const ended = await settling()
  expectSteady(ended, cap)
  expect(Math.abs(ended.at(-1)!.height! - streamed.at(-1)!.height!)).toBeLessThanOrEqual(SLOP_PX)
  expect(await shownText(box)).toBe(readerText(shell.output.Shell.model_text))
  await expect(row.getByTestId("output-box-status")).toContainText("Exit 101")
  await expect(row.locator(".tool-qualifier")).toHaveCount(0)
  await drawnOnce(row, FILTERED_LAST_LINE)
  await expectWholeLines(box)
  await shoot(row, info, "04-finished")
  await page.getByTestId("stop").click()
})

test("a reader just below a running box never sees their place move, as it grows, ends, and gives way out of view", async ({ page }) => {
  await holding(page)
  const shell = fixture("shell")
  await between(page, shellCall(shell.card))
  const row = page.locator(SHELL_ROW)
  await expect(row.locator(BOX)).toBeVisible()
  await readAt(page, page.locator(BELOW_ROW), "start")
  await page.getByTestId("message-list").evaluate((node, past) => { node.scrollTop += past }, PAST_BOX_PX)
  await paint(page)
  const sampled = await sampling(page, `${SHELL_ROW} ${BOX}`, BELOW_ROW)
  // A message that lands just before the box grows: the timeline keeps the row
  // it held when its rows last changed, which must be the reader's, not the one
  // they scrolled away from.
  await update(page, { sessionUpdate: "agent_message_chunk", messageId: LATER, content: { type: "text", text: LATER_TEXT } })

  await stream(page, FRAMES)
  await frames(page)
  await update(page, settled(shell.output))
  await expect(row.locator(BOX)).toHaveCount(0)
  await frames(page)

  expectStill(await sampled())
  await page.getByTestId("stop").click()
})

test("a command that ends before its box reaches its cap keeps the box's height, shows its longer result from the end, and switches to all it printed", async ({ page }, info) => {
  await holding(page)
  const shell = fixture("shell")
  const tall = lines(TALL_RESULT_LINES)
  const output = { Shell: { ...shell.output.Shell, exit_code: 0, stdout: tall, stderr: "", model_text: `stdout tail:\n${tall}\nstderr tail:\n\n\n[shell status: exit code 0]`, filter: null } }
  await between(page, shellCall(shell.card))
  const row = page.locator(SHELL_ROW)
  const box = row.locator(BOX)
  await readAt(page, row)
  await box.evaluate((node, tag) => node.setAttribute(tag, ""), TAG)
  const sampled = await sampling(page, `${SHELL_ROW} ${BOX}`, BELOW_ROW)

  await stream(page, SHORT_LINES)
  await frames(page)
  await update(page, settled(output))
  await expect(box).toHaveAttribute("data-running", "false")
  await frames(page)

  const seen = await sampled()
  expectSteady(seen, SHORT_LINES)
  expect(Math.round(seen.at(-1)!.lines!)).toBe(SHORT_LINES)
  expect(await box.locator(".output-box-scroll").evaluate((node) => node.scrollHeight - node.scrollTop - node.clientHeight)).toBeLessThanOrEqual(SLOP_PX)
  await expect(box.locator(".output-box-line").last()).toHaveText(`test case ${TALL_RESULT_LINES - 1} ... ok`)
  await shoot(row, info, "05-finished-short")

  const filtered = { Shell: { ...shell.output.Shell, exit_code: 0 } }
  await update(page, settled(filtered))
  const toggle = box.getByTestId("output-box-raw")
  await expect(toggle).toHaveText(RAW_OUTPUT)
  await expect(toggle).toHaveAttribute("aria-pressed", "false")
  const before = await linesShown(box)
  await toggle.focus()
  await page.keyboard.press("Enter")
  await expect(toggle).toHaveText(RAW_OUTPUT)
  await expect(toggle).toHaveAttribute("aria-pressed", "true")
  expect(await shownText(box)).toBe(`${filtered.Shell.stdout}${filtered.Shell.stderr}`.replace(/\n$/, ""))
  expect(await linesShown(box)).toBeCloseTo(before)
  await shoot(row, info, "06-show-raw")
  await page.getByTestId("stop").click()
})

test("a long result draws only the lines around those in view, and scrolls through all of them a whole line at a time", async ({ page }, info) => {
  await holding(page)
  const shell = fixture("shell")
  const total = WINDOWED_FROM_LINES * LONG_RESULT_FACTOR
  const long = `${lines(total)}${WIDE_LINE}\n`
  const output = { Shell: { ...shell.output.Shell, exit_code: 0, stdout: long, stderr: "", model_text: `stdout tail:\n${long}\nstderr tail:\n\n\n[shell status: exit code 0]`, filter: null } }
  await between(page, shellCall(shell.card))
  const row = page.locator(SHELL_ROW)
  const box = row.locator(BOX)
  await readAt(page, row)
  await stream(page, SHORT_LINES)
  await update(page, settled(output))
  await expect(box).toHaveAttribute("data-running", "false")
  await expect(box.locator(".output-box-line").last()).toHaveText(WIDE_LINE)
  expect(await box.locator(".output-box-line").count()).toBeLessThan(WINDOWED_FROM_LINES)

  const scroller = box.locator(".output-box-scroll")
  if (info.project.use.isMobile === true) await scroller.tap()
  else await scroller.click()
  const across = await scroller.evaluate((node) => {
    node.scrollLeft = node.scrollWidth
    return node.scrollLeft
  })
  expect(across).toBeGreaterThan(0)
  const middle = Math.floor(total / 2)
  await readerScroll(scroller, { line: middle + PART_LINE })
  await frames(page)
  await expect(box.getByTestId("output-box-pill")).toContainText(PAUSED)
  await expectWholeLines(box)
  expect(await firstInView(scroller)).toMatch(new RegExp(`^test case (${middle}|${middle + 1}) \\.\\.\\. ok$`))
  await expect(box.locator(".output-box-line", { hasText: WIDE_LINE })).toHaveCount(0)
  expect(await scroller.evaluate((node) => node.scrollLeft)).toBe(across)
  expect(await box.locator(".output-box-line").count()).toBeLessThan(WINDOWED_FROM_LINES)

  await scroller.focus()
  await page.keyboard.press("Home")
  await expect.poll(() => firstInView(scroller)).toBe(FIRST_LINE)
  await expectWholeLines(box)
  expect(await scroller.evaluate((node) => node.scrollLeft)).toBe(across)
  await page.keyboard.press("End")
  await expect.poll(() => scroller.evaluate((node) => node.scrollTop + node.clientHeight >= node.scrollHeight - 1)).toBe(true)
  await expectWholeLines(box)
  await expect(box.locator(".output-box-line").last()).toHaveText(WIDE_LINE)
  await page.getByTestId("stop").click()
})

test("a running box the timeline drew again on scrolling back shows its cap from its first frame", async ({ page }) => {
  await holding(page)
  const shell = fixture("shell")
  for (let message = 0; message < FARTHER_MESSAGES; message++) await update(page, { sessionUpdate: "agent_message_chunk", messageId: `${FARTHER}-${message}`, content: { type: "text", text: `Farther message ${message}.` } })
  await between(page, shellCall(shell.card))
  const row = page.locator(SHELL_ROW)
  await readAt(page, row)
  await stream(page, FRAMES)
  const cap = await capOf(page, false)
  await expect.poll(() => linesShown(row.locator(BOX))).toBeCloseTo(cap)

  const list = page.getByTestId("message-list")
  const reading = await list.evaluate((node) => node.scrollTop)
  await list.evaluate((node) => { node.scrollTop = 0 })
  await paint(page)
  await expect(row).toHaveCount(0)
  const sampled = await sampling(page, `${SHELL_ROW} ${BOX}`, BELOW_ROW)
  await list.evaluate((node, [reading, step]) => new Promise<void>((resolve) => {
    const scroll = () => {
      node.scrollTop = Math.min(reading, node.scrollTop + step)
      if (node.scrollTop >= reading - 1) resolve()
      else requestAnimationFrame(scroll)
    }
    requestAnimationFrame(scroll)
  }), [reading, RETURN_STEP_PX] as const)
  await frames(page)
  await expect(row.locator(BOX)).toBeInViewport()

  const drawn = (await sampled()).filter((frame) => frame.lines !== null)
  expect(drawn.length).toBeGreaterThan(0)
  for (const frame of drawn) expect(Math.round(frame.lines!)).toBe(cap)
  await page.getByTestId("stop").click()
})

for (const arriving of [false, true]) {
  test(`two boxes that grow on the same frame move every row below them on that frame, once, while the reader's place stays${arriving ? ", as rows arrive below them" : ""}`, async ({ page }) => {
    await holding(page)
    const shell = fixture("shell")
    await update(page, { sessionUpdate: "agent_message_chunk", messageId: ABOVE, content: { type: "text", text: filler("Above") } })
    await update(page, shellCall(shell.card))
    await update(page, { sessionUpdate: "agent_message_chunk", messageId: BETWEEN, content: { type: "text", text: "Between the two commands." } })
    await update(page, shellCall(shell.card, SECOND_ID))
    await update(page, { sessionUpdate: "agent_message_chunk", messageId: BELOW, content: { type: "text", text: filler("Below") } })
    const first = page.locator(SHELL_ROW)
    await expect(page.locator(`${SECOND_ROW} ${BOX}`)).toHaveCount(1)
    await readAt(page, first, "start")
    const sampled = await stacking(page, [`${SHELL_ROW} ${BOX}`, BETWEEN_ROW, `${SECOND_ROW} ${BOX}`, BELOW_ROW])

    for (let frame = 0; frame < FRAMES; frame++) {
      if (arriving) await update(page, { sessionUpdate: "agent_message_chunk", messageId: `${LATER}-${frame}`, content: { type: "text", text: `Later message ${frame}.` } })
      await printed(page, SHELL_ID, lines(linesAt(frame)))
      await printed(page, SECOND_ID, lines(linesAt(frame)))
      await paint(page)
    }
    await frames(page)

    expectStacked(await sampled())
    await page.getByTestId("stop").click()
  })
}

test("a box growing at the end of a timeline that follows it keeps the timeline at its end on every frame", async ({ page }) => {
  await holding(page)
  const shell = fixture("shell")
  await update(page, { sessionUpdate: "agent_message_chunk", messageId: ABOVE, content: { type: "text", text: filler("Above") } })
  await update(page, shellCall(shell.card))
  const box = page.locator(`${SHELL_ROW} ${BOX}`)
  await expect(box).toBeInViewport()
  await expect(page.getByTestId("timeline")).not.toHaveAttribute("data-follow", "released")
  await frames(page)
  const sampled = await stacking(page, [`${SHELL_ROW} ${BOX}`])

  await stream(page, FRAMES)
  await frames(page)

  const seen = await sampled()
  expect(seen.length).toBeGreaterThan(0)
  for (const [at, stack] of seen.entries()) {
    expect(stack.looped, `frame ${at} had no loop of resizes`).toBe(false)
    expect(stack.fromEnd, `frame ${at} keeps the timeline at its end`).toBeLessThanOrEqual(SLOP_PX)
  }
  await page.getByTestId("stop").click()
})

test("a shell a batch ran grows its box to the nested cap and ends in the same box", async ({ page }) => {
  await holding(page)
  const shell = fixture("shell")
  await between(page, { sessionUpdate: "tool_call", toolCallId: BATCH_ID, title: "Batching 1 tool", status: "in_progress", _meta: { caudra: { toolName: "batch" } } })
  const entry = { tool: "shell", effect: "mutating", summary: "cargo test", status: "Running" }
  await event(page, { type: "batch_progress", id: BATCH_ID, index: 0, entry })
  const row = page.locator(`[data-row-key*="tool:${BATCH_ID}"]`)
  const box = row.getByTestId("nested-call").locator(BOX)
  await expect(box).toBeVisible()
  await readAt(page, row)
  await box.evaluate((node, tag) => node.setAttribute(tag, ""), TAG)
  const cap = await capOf(page, true)
  const sampled = await sampling(page, `[data-row-key*="tool:${BATCH_ID}"] ${BOX}`, BELOW_ROW)

  for (let frame = 0; frame < FRAMES; frame++) {
    await printed(page, NESTED_ID, lines(linesAt(frame)))
    await paint(page)
  }
  await frames(page)
  await expect(row.locator(BOX)).toHaveCount(1)
  await event(page, { type: "batch_progress", id: BATCH_ID, index: 0, entry: { ...entry, status: "Success", output: shell.output } })
  await expect(box).toHaveAttribute("data-running", "false")
  await frames(page)

  const seen = await sampled()
  expectSteady(seen, cap)
  expect(Math.round(seen.at(-1)!.lines!)).toBe(cap)
  await page.getByTestId("stop").click()
})

/** Records the height of the first box `selector` finds at every frame, until `stop`. */
async function recordHeights(page: Page, selector: string) {
  const sampled = await sampling(page, selector, BELOW_ROW)
  return async () => {
    const heights = (await sampled()).flatMap((frame) => (frame.height === null ? [] : [frame.height]))
    expect(heights.length).toBeGreaterThan(0)
    for (const [at, height] of heights.entries()) if (at > 0) expect(height).toBeGreaterThanOrEqual(heights[at - 1] - SLOP_PX)
  }
}

async function released(project: string) {
  await writeFile(join(project, BOX_RELEASE), "")
}

test("a command's box shows what it printed as soon as the reloaded page loads its session, then its result", async ({ page }) => {
  const runtime = await signIn(page, true)
  try {
    await send(page, BOX_PROMPT)
    const card = page.locator(SHELL_CARD)
    await expect(card.locator(BOX)).toContainText(LAST_PRINTED)

    await page.reload()
    await page.waitForFunction(() => (window as unknown as BoxWindow).boxLoaded === true)
    await expect(card.locator(BOX)).toContainText(LAST_PRINTED, { timeout: TAIL_REPLAY_MS })
    await drawnOnce(card, LAST_PRINTED)

    await released(runtime.project)
    await expect(page.getByText(BOX_REPLY, { exact: true })).toBeVisible()
    await expect(card.locator(BOX)).toHaveAttribute("data-running", "false")
    await expect(card.getByTestId("output-box-status")).toContainText("Exit 0")
  } finally {
    await rm(join(runtime.project, BOX_RELEASE), { force: true })
  }
})

test("a command a child runs prints into the same box in the child's conversation", async ({ page }) => {
  const runtime = await signIn(page)
  try {
    await send(page, BOX_CHILD_PROMPT)
    const view = await openConversation(delegationCard(page, { label: BOX_CHILD_LABEL }))
    const box = view.locator(`${SHELL_CARD} ${BOX}`)
    await expect(box).toBeVisible()
    const heightsGrew = await recordHeights(page, `[data-testid="child-view"] ${SHELL_CARD} ${BOX}`)
    await expect(box).toContainText(LAST_PRINTED)
    await heightsGrew()
    await drawnOnce(view.locator(SHELL_CARD), LAST_PRINTED)
    expect(Math.round(await linesShown(box))).toBe(await capOf(page, false))

    await released(runtime.project)
    await expect(page.getByText(BOX_CHILD_REPLY, { exact: true })).toBeVisible()
  } finally {
    await rm(join(runtime.project, BOX_RELEASE), { force: true })
  }
})

test("a command started in the background streams its task's lines into its box, then its report", async ({ page }) => {
  const runtime = await signIn(page)
  try {
    await send(page, BOX_BACKGROUND_PROMPT)
    await expect(page.getByText(BOX_BACKGROUND_REPLY, { exact: true })).toBeVisible()
    const box = page.locator(`${SHELL_CARD} ${BOX}`)
    await expect(box).toContainText(LAST_PRINTED)
    await expect(box).toHaveAttribute("data-running", "true")

    await released(runtime.project)
    await expect(box).toContainText(BOX_DONE)
    await expect(box).toHaveAttribute("data-running", "false")
    await expect(box.getByTestId("output-box-status")).toContainText("Exit 0")
  } finally {
    await rm(join(runtime.project, BOX_RELEASE), { force: true })
  }
})
