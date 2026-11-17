import { test, expect, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { HOLD_PROMPT, HOLD_STATUS } from "./model"
import { jumpToLatest } from "./timeline"
import { JUMP_TO_LATEST } from "../src/chat/follow"

const CALLS = 5000
const TEXT_BYTES = 2 * 1024 * 1024
const STREAM_FRAMES = 90
const RUNS = 5
/** The list's top padding, a new turn's gap above its prompt, and the prompt's own padding, with room to spare. */
const HELD_PROMPT_TOP_PX = 64
const MARKER = "Long timeline replay is visible."
const CHUNK = "Streaming the next line of the long conversation.\n"
const PARAGRAPHS = 4000
/** One page of a long reply: `SHOWN_LINES` in `src/chat/budget.ts`. */
const PAGE_LINES = 500
/** Every element the list may hold for one page of paragraphs and what frames them. */
const PAGE_NODES = 2 * PAGE_LINES
const LONG_REPLY_CHUNKS = 30

interface FixtureWindow extends Window {
  fixtureSocket: WebSocket
  fixtureLoaded: boolean
}

/** Keeps the page's chat socket where a test can speak on it as the server would. */
async function tapSocket(page: Page) {
  await page.addInitScript(() => {
    const state = window as unknown as FixtureWindow
    const NativeSocket = WebSocket
    const loads = new Set<number | string>()
    window.WebSocket = class extends NativeSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        super(url, protocols)
        if (String(url).endsWith("/api/acp?node=self")) state.fixtureSocket = this
        this.addEventListener("message", (event) => {
          if (typeof event.data !== "string") return
          const frame = JSON.parse(event.data)
          if (frame.result && loads.delete(frame.id)) state.fixtureLoaded = true
        })
      }
      override send(data: Parameters<WebSocket["send"]>[0]) {
        if (typeof data === "string") {
          const frame = JSON.parse(data)
          if (frame.method === "session/new" || frame.method === "session/load") loads.add(frame.id)
        }
        super.send(data)
      }
    }
  })
}

async function newSession(page: Page) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const { stdout } = await promisify(execFile)(runtime.binary, ["serve"], {
    env: runtime.env,
    cwd: runtime.project
  })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  if (!await page.getByTestId("cwd").isVisible()) await page.getByText("Advanced directory", { exact: true }).click()
  await page.getByTestId("cwd").fill(runtime.project)
  await page.getByTestId("new-session").click()
  await expect(page.getByTestId("prompt")).toBeVisible()
  await expect.poll(() => page.evaluate(() => (window as unknown as FixtureWindow).fixtureLoaded)).toBe(true)
}

test("5000-call replay bounds the DOM and measures streaming frames", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await tapSocket(page)
  await newSession(page)
  const results: unknown[] = []
  for (let run = 0; run < RUNS; run++) {
    if (run > 0) await page.reload()
    await expect
      .poll(() => page.evaluate(() => (window as unknown as FixtureWindow).fixtureLoaded))
      .toBe(true)
    const sample = await page.evaluate(
      async ({ calls, bytes, marker, chunk, streamFrames }) => {
        const { fixtureSocket: socket } = window as unknown as FixtureWindow
        const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
        const update = (value: unknown) =>
          JSON.stringify({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId, update: value }
          })
        const dispatch = (frame: string) =>
          socket.dispatchEvent(new MessageEvent("message", { data: frame }))
        const paint = () => new Promise<number>((resolve) => requestAnimationFrame(resolve))
        const payload = "x".repeat(Math.ceil(bytes / calls))
        const frames: string[] = []
        for (let index = 0; index < calls; index++) {
          if (index % 50 === 0)
            frames.push(
              update({
                sessionUpdate: "user_message_chunk",
                messageId: `user-${index}`,
                content: { type: "text", text: `Inspect turn ${index / 50 + 1}.` }
              })
            )
          frames.push(
            update({
              sessionUpdate: "tool_call",
              toolCallId: `perf-${index}`,
              title: `Read fixture ${index}`,
              status: "completed",
              _meta: {
                caudra: {
                  toolName: "file_read",
                  card: {
                    collapsed: true,
                    compact: false,
                    write: false,
                    row: true,
                    live: null,
                    label: ""
                  },
                  output: { Plain: { text: payload } }
                }
              }
            })
          )
        }
        frames.push(
          update({
            sessionUpdate: "agent_message_chunk",
            messageId: "perf-answer",
            content: { type: "text", text: marker }
          })
        )
        const started = performance.now()
        for (const frame of frames) dispatch(frame)
        while (
          !document.querySelector('[data-testid="agent-message"]')?.textContent?.includes(marker)
        ) {
          if (performance.now() - started > 10000)
            throw new Error("Replay did not render its final message")
          await paint()
        }
        await paint()
        const initialMs = performance.now() - started
        const renderedRows = document.querySelectorAll(".timeline-row").length
        const longTasks: number[] = []
        const observer = new PerformanceObserver((list) =>
          longTasks.push(...list.getEntries().map((entry) => entry.duration))
        )
        observer.observe({ type: "longtask", buffered: false })
        const rows = [...document.querySelectorAll(".timeline-row")]
        const streamed = rows.find((row) => row.textContent?.includes(marker))
        let redrawnSiblings = 0
        const redraws = new MutationObserver((records) => {
          for (const { target } of records) {
            const row = (target instanceof Element ? target : target.parentElement)?.closest(".timeline-row")
            if (row && row !== streamed) redrawnSiblings++
          }
        })
        redraws.observe(document.querySelector('[data-testid="message-list"]')!, { subtree: true, childList: true, characterData: true, attributes: true })
        const deltas: number[] = []
        let last = await paint()
        for (let index = 0; index < streamFrames; index++) {
          dispatch(
            update({
              sessionUpdate: "agent_message_chunk",
              messageId: "perf-answer",
              content: { type: "text", text: chunk }
            })
          )
          const now = await paint()
          deltas.push(now - last)
          last = now
        }
        await paint()
        observer.disconnect()
        redraws.disconnect()
        deltas.sort((a, b) => a - b)
        return {
          initialMs,
          renderedRows,
          redrawnSiblings,
          frameP50Ms: deltas[Math.floor(deltas.length * 0.5)],
          frameP95Ms: deltas[Math.floor(deltas.length * 0.95)],
          frameMaxMs: deltas.at(-1),
          longTasks
        }
      },
      { calls: CALLS, bytes: TEXT_BYTES, marker: MARKER, chunk: CHUNK, streamFrames: STREAM_FRAMES }
    )
    await expect(page.getByTestId("agent-message")).toContainText(
      (MARKER + CHUNK.repeat(STREAM_FRAMES)).trim()
    )
    expect(sample.renderedRows).toBeLessThan(50)
    expect(sample.redrawnSiblings).toBe(0)
    results.push(sample)
    await page.getByTestId("message-list").hover()
    await page.mouse.wheel(0, -1000000)
    await expect(page.getByRole("button", { name: jumpToLatest })).toBeVisible()
    await page.evaluate(() => {
      const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
      ;(window as unknown as FixtureWindow).fixtureSocket.dispatchEvent(
        new MessageEvent("message", {
          data: JSON.stringify({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId,
              update: {
                sessionUpdate: "agent_message_chunk",
                messageId: "unseen",
                content: { type: "text", text: "A new message arrived while reading earlier work." }
              }
            }
          })
        })
      )
    })
    await expect(page.getByRole("button", { name: new RegExp(`${JUMP_TO_LATEST}.*1 new`) })).toBeVisible()
    await page.getByRole("button", { name: jumpToLatest }).click()
    await expect(
      page.getByText("A new message arrived while reading earlier work.", { exact: true })
    ).toBeVisible()
    await expect
      .poll(() =>
        page
          .getByTestId("message-list")
          .evaluate((element) => element.scrollHeight - element.scrollTop - element.clientHeight)
      )
      .toBeLessThan(80)
  }
  await page.screenshot({
    path: join(process.env.E2E_ARTIFACTS!, `${info.project.name}-timeline-long.png`),
    animations: "disabled"
  })
  await page.getByTestId("prompt").fill(HOLD_PROMPT)
  await page.getByTestId("send").click()
  await expect(page.getByText(HOLD_STATUS, { exact: true })).toBeVisible({ timeout: 15000 })
  const promptBox = await page.getByTestId("message-list").getByText(HOLD_PROMPT, { exact: true }).boundingBox()
  const viewportBox = await page.getByTestId("message-list").boundingBox()
  expect(promptBox!.y - viewportBox!.y).toBeLessThan(HELD_PROMPT_TOP_PX)
  expect(promptBox!.y - viewportBox!.y).toBeGreaterThanOrEqual(0)
  await page.getByTestId("stop").click()
  await expect(page.getByTestId("chat")).toHaveAttribute("data-busy", "false", { timeout: 15000 })
  const report = {
    viewport: info.project.use.viewport,
    calls: CALLS,
    textBytes: Math.ceil(TEXT_BYTES / CALLS) * CALLS,
    runs: RUNS,
    errors,
    results
  }
  await writeFile(
    join(process.env.E2E_ARTIFACTS!, `${info.project.name}-timeline-perf.json`),
    JSON.stringify(report, null, 2)
  )
  console.log(`${info.project.name} timeline perf ${JSON.stringify(report)}`)
  expect(errors).toEqual([])
})

test("a reply of thousands of paragraphs mounts one page of them however long it grows", async ({ page }) => {
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  await tapSocket(page)
  await newSession(page)
  const say = (text: string) =>
    page.evaluate((said) => {
      const sessionId = decodeURIComponent(location.pathname.split("/").at(-1)!)
      ;(window as unknown as FixtureWindow).fixtureSocket.dispatchEvent(
        new MessageEvent("message", {
          data: JSON.stringify({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId, update: { sessionUpdate: "agent_message_chunk", messageId: "long-reply", content: { type: "text", text: said } } }
          })
        })
      )
    }, text)
  const mounted = () =>
    page.getByTestId("message-list").evaluate((list) => ({ nodes: list.querySelectorAll("*").length, paragraphs: list.querySelectorAll("p").length }))
  const paragraphs = (from: number, count: number) =>
    Array.from({ length: count }, (_, index) => `Paragraph ${from + index} of the long reply.\n\n`).join("")

  await say(paragraphs(0, PARAGRAPHS))
  await expect(page.getByTestId("agent-message")).toContainText("Paragraph 0 of the long reply.")
  await expect(page.getByTestId("show-more")).toBeVisible()
  const first = await mounted()
  for (let chunk = 0; chunk < LONG_REPLY_CHUNKS; chunk++) await say(paragraphs(PARAGRAPHS + chunk, 1))
  await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))))
  const grown = await mounted()

  expect(first.paragraphs).toBeGreaterThan(0)
  expect(first.paragraphs).toBeLessThanOrEqual(PAGE_LINES)
  expect(first.nodes).toBeLessThan(PAGE_NODES)
  expect(grown).toEqual(first)
  await page.getByTestId("show-more").click()
  await expect.poll(async () => (await mounted()).paragraphs).toBeGreaterThan(first.paragraphs)
  const paged = await mounted()
  expect(paged.paragraphs).toBeLessThanOrEqual(2 * PAGE_LINES)
  expect(paged.nodes).toBeLessThan(2 * PAGE_NODES)
  expect(errors).toEqual([])
})
